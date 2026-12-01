//! stdio bridge for MCP clients that can only spawn a process: an MCP server on
//! stdin/stdout that forwards `tools/list` and `tools/call` unchanged to the running app
//! over HTTP with the user's access key. It opens no database and does no work itself, so
//! every call is authenticated and logged in the app under the key's client.
//!
//! stdout is the protocol channel: nothing else may be written there. Diagnostics go to
//! stderr and never contain the access key.

use std::future::Future;
use std::net::Ipv4Addr;
use std::process::ExitCode;
use std::time::Duration;

use mailbrain_mcp::{is_write_tool, DEFAULT_PORT, INSTRUCTIONS, PATH};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities, ClientConfig,
    ContentBlock, ErrorCode, Implementation, ListToolsResult, PaginatedRequestParams,
    ServerCapabilities, ServerConfig,
};
use rmcp::service::{Peer, RequestContext, RunningService, ServiceError};
use rmcp::transport::streamable_http_client::{
    StreamableHttpClientTransportConfig, StreamableHttpError,
};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::{ErrorData, RoleClient, RoleServer, ServerHandler, ServiceExt};
use tokio::sync::Mutex;
use url::{Host, Url};

#[path = "stdio/launch.rs"]
mod launch;

use launch::Starter;

const NOT_RUNNING: &str = "Mailbrain is not running. Start the Mailbrain app and try again.";
const BRIDGE_FAILED: &str = "Mailbrain bridge could not start.";
const REJECTED: &str =
    "Mailbrain rejected the access key. Create a new one in the app under \"Agents\".";
const TOKEN_MISSING: &str = "MAILBRAIN_TOKEN is not set.";
const URL_NOT_LOCAL: &str = "MAILBRAIN_URL must point to this computer.";
const MAY_HAVE_RUN: &str = "The connection to Mailbrain was lost while this action was running. It may or may not have been carried out. Check the result before trying again.";
/// JSON-RPC error code of `MAY_HAVE_RUN` (implementation-defined server error range).
const MAY_HAVE_RUN_CODE: i32 = -32000;
/// Exit code for a configuration error found before the bridge starts.
const EXIT_CONFIG: u8 = 2;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

fn main() -> ExitCode {
    let token = match std::env::var("MAILBRAIN_TOKEN") {
        Ok(t) if !t.trim().is_empty() => t.trim().to_string(),
        _ => {
            eprintln!("{TOKEN_MISSING}");
            return ExitCode::from(EXIT_CONFIG);
        }
    };
    let url = match std::env::var("MAILBRAIN_URL") {
        Ok(u) if !u.trim().is_empty() => u.trim().to_string(),
        _ => format!("http://127.0.0.1:{DEFAULT_PORT}{PATH}"),
    };
    let Some(url) = loopback_url(&url) else {
        eprintln!("{URL_NOT_LOCAL}");
        return ExitCode::from(EXIT_CONFIG);
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("mailbrain-mcp-stdio: cannot start: {e}");
            return ExitCode::FAILURE;
        }
    };
    let bridge = match Bridge::with_client(url, token, http_client()) {
        Ok(b) => b,
        Err(sentence) => {
            eprintln!("{sentence}");
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(serve(bridge))
}

/// No proxy and no redirects: the key goes to the checked loopback address only.
fn http_client() -> reqwest::Result<reqwest::Client> {
    mailbrain_core::tls::install_ring_provider();
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
}

/// `url` if it is plain HTTP to `127.0.0.1` or `localhost` without user info.
fn loopback_url(raw: &str) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    let local = match url.host()? {
        Host::Ipv4(ip) => ip == Ipv4Addr::LOCALHOST,
        Host::Domain(name) => name == "localhost",
        Host::Ipv6(_) => false,
    };
    (url.scheme() == "http" && local && url.username().is_empty() && url.password().is_none())
        .then_some(url)
}

async fn serve(bridge: Bridge) -> ExitCode {
    let service = match bridge.serve(rmcp::transport::stdio()).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("mailbrain-mcp-stdio: no MCP session on stdin: {e}");
            return ExitCode::FAILURE;
        }
    };
    match service.waiting().await {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mailbrain-mcp-stdio: stopped: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Why a forwarded request got no answer from the app.
enum Failure {
    NotRunning,
    Rejected,
    /// A write call was sent but its answer was lost: it may have run.
    MayHaveRun,
    /// A JSON-RPC error of the app, passed on unchanged.
    Upstream(ErrorData),
}

impl Failure {
    fn sentence(&self) -> &str {
        match self {
            Failure::NotRunning => NOT_RUNNING,
            Failure::Rejected => REJECTED,
            Failure::MayHaveRun => MAY_HAVE_RUN,
            Failure::Upstream(e) => &e.message,
        }
    }
}

type Upstream = RunningService<RoleClient, ClientConfig>;

struct Bridge {
    url: Url,
    token: String,
    http: reqwest::Client,
    /// The session with the app; opened on the first request, replaced after it broke.
    upstream: Mutex<Option<Upstream>>,
    /// Starts the app when no connection to it can be made.
    starter: Starter,
}

impl Bridge {
    /// A client that cannot be built is never replaced by a default one (that one would
    /// follow proxies and redirects): the bridge does not start, with `BRIDGE_FAILED`.
    fn with_client(
        url: Url,
        token: String,
        http: reqwest::Result<reqwest::Client>,
    ) -> Result<Bridge, &'static str> {
        let http = http.map_err(|_| BRIDGE_FAILED)?;
        Ok(Bridge {
            url,
            token,
            http,
            upstream: Mutex::new(None),
            starter: Starter::app(),
        })
    }

    /// A peer of the open session (`true`) or of a new one (`false`). `fresh` drops the
    /// current session first.
    async fn peer(&self, fresh: bool) -> Result<(Peer<RoleClient>, bool), Failure> {
        let mut slot = self.upstream.lock().await;
        if fresh {
            *slot = None;
        }
        if let Some(open) = slot.as_ref().filter(|s| !s.is_closed()) {
            return Ok((open.peer().clone(), true));
        }
        self.probe().await?;
        let config = StreamableHttpClientTransportConfig::with_uri(self.url.as_str())
            .auth_header(self.token.clone());
        let transport = StreamableHttpClientTransport::with_client(self.http.clone(), config);
        let client = ClientConfig::new(
            ClientCapabilities::default(),
            Implementation::new("mailbrain-mcp-stdio", env!("CARGO_PKG_VERSION")),
        );
        match client.serve(transport).await {
            Ok(session) => {
                let peer = session.peer().clone();
                *slot = Some(session);
                Ok((peer, false))
            }
            Err(e) => {
                let failure = if e.is_authorization_required() {
                    Failure::Rejected
                } else {
                    Failure::NotRunning
                };
                Err(report(failure, &e.to_string()))
            }
        }
    }

    /// Runs `request` against the app. A broken session is reopened once before the
    /// request fails. A request that is not `repeatable` is sent again only if it provably
    /// did not reach the app; otherwise it fails with `Failure::MayHaveRun`.
    async fn forward<T, F, Fut>(&self, repeatable: bool, request: F) -> Result<T, Failure>
    where
        F: Fn(Peer<RoleClient>) -> Fut,
        Fut: Future<Output = Result<T, ServiceError>>,
    {
        let (peer, reused) = self.peer(false).await?;
        let answer = match request(peer).await {
            Err(e) if reused && !is_answer(&e) && (repeatable || never_arrived(&e)) => {
                // the app may have restarted: one new session, then give up
                let (peer, _) = self.peer(true).await?;
                request(peer).await
            }
            other => other,
        };
        match answer {
            Ok(v) => Ok(v),
            Err(ServiceError::McpError(e)) => Err(Failure::Upstream(e)),
            Err(e) if e.is_authorization_required() => {
                Err(report(Failure::Rejected, &e.to_string()))
            }
            Err(e) if !repeatable && !never_arrived(&e) => {
                Err(report(Failure::MayHaveRun, &e.to_string()))
            }
            Err(e) => Err(match self.probe().await {
                Err(failure) => failure,
                Ok(()) => report(Failure::NotRunning, &e.to_string()),
            }),
        }
    }

    /// One plain request before a session is opened: tells an app that is not there from
    /// one that rejects the key (the app's `401` carries no challenge rmcp would classify).
    /// When no connection can be made, the app is started (see [`Starter`]) and asked again
    /// every `interval` until it answers or `wait` has passed.
    async fn probe(&self) -> Result<(), Failure> {
        let first = match self.ask().await {
            Err(Probe::Unreachable(cause)) => cause,
            other => return Probe::outcome(other),
        };
        if !self.starter.start() {
            return Err(report(Failure::NotRunning, &first));
        }
        let deadline = tokio::time::Instant::now() + self.starter.wait;
        loop {
            tokio::time::sleep(self.starter.interval).await;
            match self.ask().await {
                Err(Probe::Unreachable(cause)) if tokio::time::Instant::now() >= deadline => {
                    return Err(report(Failure::NotRunning, &cause));
                }
                Err(Probe::Unreachable(_)) => {}
                other => return Probe::outcome(other),
            }
        }
    }

    /// The plain request of `probe`, once.
    async fn ask(&self) -> Result<(), Probe> {
        let sent = self
            .http
            .post(self.url.clone())
            .bearer_auth(&self.token)
            .header(
                reqwest::header::ACCEPT,
                "application/json, text/event-stream",
            )
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body("{}")
            .send()
            .await;
        match sent {
            Err(e) if e.is_connect() || e.is_timeout() => Err(Probe::Unreachable(e.to_string())),
            Err(e) => Err(Probe::Failed(e.to_string())),
            Ok(r) if r.status() == reqwest::StatusCode::UNAUTHORIZED => Err(Probe::Rejected),
            Ok(_) => Ok(()),
        }
    }
}

/// Why the plain request of `probe` failed.
enum Probe {
    /// No connection could be made (refused or timed out): the app may not be running.
    Unreachable(String),
    /// Another error of the request; the app is not started for it.
    Failed(String),
    /// The app answered `401`.
    Rejected,
}

impl Probe {
    fn outcome(answer: Result<(), Probe>) -> Result<(), Failure> {
        match answer {
            Ok(()) => Ok(()),
            Err(Probe::Unreachable(cause) | Probe::Failed(cause)) => {
                Err(report(Failure::NotRunning, &cause))
            }
            Err(Probe::Rejected) => Err(report(Failure::Rejected, "HTTP 401")),
        }
    }
}

/// Writes the failure and its cause to stderr. The causes name the URL and the HTTP
/// status, never the request headers, so the key does not appear.
fn report(failure: Failure, cause: &str) -> Failure {
    eprintln!("mailbrain-mcp-stdio: {} ({cause})", failure.sentence());
    failure
}

/// The app answered: a JSON-RPC error or a rejected key, nothing a new session would change.
fn is_answer(e: &ServiceError) -> bool {
    matches!(e, ServiceError::McpError(_)) || e.is_authorization_required()
}

/// The request provably did not reach a tool: the app did not know the session, or no
/// connection to it could be established. Any other error, including one of an unknown
/// client error type, answers false: the safe direction.
fn never_arrived(e: &ServiceError) -> bool {
    let ServiceError::TransportSend(e) = e else {
        return false;
    };
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(e.error.as_ref());
    while let Some(current) = source {
        if let Some(http) = current.downcast_ref::<StreamableHttpError<reqwest::Error>>() {
            return match http {
                StreamableHttpError::SessionExpired => true,
                StreamableHttpError::Client(e) => e.is_connect(),
                _ => false,
            };
        }
        source = current.source();
    }
    false
}

/// Whether a `tools/call` of `tool` may be sent again after its answer was lost.
fn is_repeatable(tool: &str) -> bool {
    !is_write_tool(tool)
}

impl ServerHandler for Bridge {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("mailbrain", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.forward(true, |peer| {
            let request = request.clone();
            async move { peer.list_tools(request).await }
        })
        .await
        .map_err(|f| match f {
            Failure::Upstream(e) => e,
            other => ErrorData::internal_error(other.sentence().to_string(), None),
        })
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let answer = self
            .forward(is_repeatable(&request.name), |peer| {
                let request = request.clone();
                async move { peer.call_tool_once(request).await }
            })
            .await;
        match answer {
            Ok(response) => Ok(response),
            Err(Failure::Upstream(e)) => Err(e),
            Err(Failure::MayHaveRun) => Err(ErrorData::new(
                ErrorCode(MAY_HAVE_RUN_CODE),
                MAY_HAVE_RUN,
                None,
            )),
            Err(other) => Ok(CallToolResult::error(vec![ContentBlock::text(
                other.sentence().to_string(),
            )])
            .into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_http_client_that_cannot_be_built_stops_the_bridge() {
        let url = loopback_url("http://127.0.0.1:47600/mcp").unwrap();
        mailbrain_core::tls::install_ring_provider();
        let broken = reqwest::Client::builder().user_agent("bad\nagent").build();
        assert!(broken.is_err());
        let err = Bridge::with_client(url.clone(), "t".into(), broken).err();
        assert_eq!(err, Some(BRIDGE_FAILED));
        assert!(Bridge::with_client(url, "t".into(), http_client()).is_ok());
    }

    #[test]
    fn only_an_unknown_session_or_a_failed_connect_proves_a_call_never_arrived() {
        let send = |e: StreamableHttpError<reqwest::Error>| {
            ServiceError::TransportSend(rmcp::transport::DynamicTransportError::from_parts(
                "test",
                std::any::TypeId::of::<()>(),
                Box::new(e),
            ))
        };
        assert!(never_arrived(&send(StreamableHttpError::SessionExpired)));
        assert!(!never_arrived(&send(
            StreamableHttpError::UnexpectedEndOfStream
        )));
        assert!(!never_arrived(&send(
            StreamableHttpError::SessionRecoveryTimeout
        )));
        assert!(!never_arrived(&ServiceError::TransportClosed));
        assert!(is_repeatable("search_emails"));
        assert!(!is_repeatable("send_email"));
    }

    #[tokio::test]
    async fn a_refused_connection_proves_a_call_never_arrived() {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let refused = http_client()
            .unwrap()
            .post(format!("http://127.0.0.1:{port}/mcp"))
            .send()
            .await
            .unwrap_err();
        let e = ServiceError::TransportSend(rmcp::transport::DynamicTransportError::from_parts(
            "test",
            std::any::TypeId::of::<()>(),
            Box::new(StreamableHttpError::Client(refused)),
        ));
        assert!(never_arrived(&e));
    }

    /// An MCP server without tools; `forward` only needs it to open sessions.
    #[derive(Clone)]
    struct Idle;

    impl ServerHandler for Idle {}

    /// Serves the idle MCP server on `listener` in the background.
    fn serve_idle(listener: tokio::net::TcpListener) {
        use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
        use rmcp::transport::streamable_http_server::{
            StreamableHttpServerConfig, StreamableHttpService,
        };
        let service: StreamableHttpService<Idle, LocalSessionManager> = StreamableHttpService::new(
            || Ok(Idle),
            Default::default(),
            StreamableHttpServerConfig::default(),
        );
        let router = axum::Router::new().nest_service(PATH, service);
        tokio::spawn(async move { axum::serve(listener, router).await });
    }

    fn bridge_to(addr: std::net::SocketAddr) -> Bridge {
        let url = loopback_url(&format!("http://{addr}{PATH}")).unwrap();
        Bridge::with_client(url, "t".into(), http_client()).unwrap()
    }

    async fn bridge_to_idle_server() -> Bridge {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bridge = bridge_to(listener.local_addr().unwrap());
        serve_idle(listener);
        bridge
    }

    /// An address nothing listens on (for now).
    fn free_address() -> std::net::SocketAddr {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    }

    type Calls = std::sync::Arc<std::sync::atomic::AtomicUsize>;

    /// A starter with test timings whose launches are counted and then run `launch`.
    fn counting_starter(
        wait: Duration,
        launch: impl Fn() -> Result<(), String> + Send + Sync + 'static,
    ) -> (Starter, Calls) {
        let calls = Calls::default();
        let counted = calls.clone();
        let mut starter = Starter::new(move || {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            launch()
        });
        starter.wait = wait;
        starter.interval = Duration::from_millis(20);
        (starter, calls)
    }

    fn count(calls: &Calls) -> usize {
        calls.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[tokio::test]
    async fn a_rejected_key_never_starts_the_app() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut bridge = bridge_to(listener.local_addr().unwrap());
        let router = axum::Router::new().route(
            PATH,
            axum::routing::post(|| async { http::StatusCode::UNAUTHORIZED }),
        );
        tokio::spawn(async move { axum::serve(listener, router).await });
        let (starter, calls) = counting_starter(Duration::from_secs(5), || Ok(()));
        bridge.starter = starter;
        let outcome = bridge.forward(true, |_| async { Ok(()) }).await;
        assert!(matches!(outcome, Err(Failure::Rejected)));
        assert_eq!(count(&calls), 0);
    }

    #[tokio::test]
    async fn the_first_request_succeeds_when_the_started_app_comes_up() {
        let addr = free_address();
        let mut bridge = bridge_to(addr);
        let (starter, calls) = counting_starter(Duration::from_secs(10), move || {
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(150)).await;
                serve_idle(tokio::net::TcpListener::bind(addr).await.unwrap());
            });
            Ok(())
        });
        bridge.starter = starter;
        assert!(bridge.forward(true, |_| async { Ok(()) }).await.is_ok());
        assert!(bridge.forward(true, |_| async { Ok(()) }).await.is_ok());
        assert_eq!(count(&calls), 1);
    }

    #[tokio::test]
    async fn an_app_that_does_not_come_up_is_not_running_after_the_wait() {
        let mut bridge = bridge_to(free_address());
        let wait = Duration::from_millis(200);
        let (starter, calls) = counting_starter(wait, || Ok(()));
        bridge.starter = starter;
        let started = std::time::Instant::now();
        let outcome = bridge.forward(true, |_| async { Ok(()) }).await;
        assert!(started.elapsed() >= wait);
        assert!(matches!(outcome, Err(Failure::NotRunning)));
        assert_eq!(Failure::NotRunning.sentence(), NOT_RUNNING);
        // The next request within the minute does not start it again. (No timing check: a
        // refused connect alone takes about 2 s on Windows.)
        let outcome = bridge.forward(true, |_| async { Ok(()) }).await;
        assert!(matches!(outcome, Err(Failure::NotRunning)));
        assert_eq!(count(&calls), 1);
    }

    #[tokio::test]
    async fn nothing_to_start_is_not_running_at_once() {
        let mut bridge = bridge_to(free_address());
        let wait = Duration::from_secs(5);
        let (starter, calls) = counting_starter(wait, || Err("no Mailbrain app found".into()));
        bridge.starter = starter;
        let started = std::time::Instant::now();
        let outcome = bridge.forward(true, |_| async { Ok(()) }).await;
        assert!(matches!(outcome, Err(Failure::NotRunning)));
        assert!(started.elapsed() < wait);
        assert_eq!(count(&calls), 1);
    }

    fn transport_error(e: StreamableHttpError<reqwest::Error>) -> ServiceError {
        ServiceError::TransportSend(rmcp::transport::DynamicTransportError::from_parts(
            "test",
            std::any::TypeId::of::<()>(),
            Box::new(e),
        ))
    }

    /// Runs one request through `forward` on an already open session: its first attempt
    /// fails with `first`, later attempts succeed. Returns the outcome and the attempt count.
    async fn forward_once_failing(
        repeatable: bool,
        first: ServiceError,
    ) -> (Result<(), Failure>, usize) {
        let bridge = bridge_to_idle_server().await;
        // opens the session, so the failing request runs on a reused one
        assert!(bridge.forward(true, |_| async { Ok(()) }).await.is_ok());
        let first = std::sync::Mutex::new(Some(first));
        let runs = std::sync::atomic::AtomicUsize::new(0);
        let outcome = bridge
            .forward(repeatable, |_| {
                runs.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let error = first.lock().unwrap().take();
                async move { error.map_or(Ok(()), Err) }
            })
            .await;
        (outcome, runs.into_inner())
    }

    #[tokio::test]
    async fn a_write_call_is_repeated_when_the_session_was_unknown() {
        let (outcome, runs) =
            forward_once_failing(false, transport_error(StreamableHttpError::SessionExpired)).await;
        assert!(outcome.is_ok());
        assert_eq!(runs, 2);
    }

    #[tokio::test]
    async fn a_write_call_is_repeated_when_no_connection_could_be_made() {
        let refused = http_client()
            .unwrap()
            .post(format!("http://127.0.0.1:{}/mcp", {
                let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
                l.local_addr().unwrap().port()
            }))
            .send()
            .await
            .unwrap_err();
        let (outcome, runs) =
            forward_once_failing(false, transport_error(StreamableHttpError::Client(refused)))
                .await;
        assert!(outcome.is_ok());
        assert_eq!(runs, 2);
    }

    #[tokio::test]
    async fn a_write_call_with_a_lost_answer_runs_once_and_may_have_run() {
        let (outcome, runs) = forward_once_failing(
            false,
            transport_error(StreamableHttpError::UnexpectedEndOfStream),
        )
        .await;
        assert!(matches!(outcome, Err(Failure::MayHaveRun)));
        assert_eq!(runs, 1);
    }

    #[tokio::test]
    async fn a_read_call_with_a_lost_answer_is_repeated() {
        let (outcome, runs) = forward_once_failing(
            true,
            transport_error(StreamableHttpError::UnexpectedEndOfStream),
        )
        .await;
        assert!(outcome.is_ok());
        assert_eq!(runs, 2);
    }

    #[test]
    fn only_plain_http_to_this_computer_passes() {
        for ok in [
            "http://127.0.0.1:47600/mcp",
            "http://localhost/mcp",
            "http://LOCALHOST:1/x/y",
            "http://127.0.0.1",
        ] {
            assert!(loopback_url(ok).is_some(), "{ok}");
        }
        for bad in [
            "https://127.0.0.1/mcp",
            "http://127.0.0.1.evil.com/mcp",
            "http://127.0.0.1@evil.com/",
            "http://user@127.0.0.1/",
            "http://:pw@localhost/",
            "http://localhost.evil.com/",
            "http://[::1]/mcp",
            "http://10.0.0.1/mcp",
            "file:///etc/passwd",
            "localhost:47600",
            "",
        ] {
            assert!(loopback_url(bad).is_none(), "{bad}");
        }
    }
}
