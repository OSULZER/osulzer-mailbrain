//! Minimal client for OpenAI-compatible endpoints (`/chat/completions`, `/models`).
//!
//! The API key only travels in the `Authorization` header, and only over https or to a
//! local/private host; it is never part of an error.

use std::net::IpAddr;
use std::time::Duration;

use reqwest::{Client, StatusCode, Url};
use serde_json::{json, Value};

use crate::i18n::message::{Code, UiMessage};

/// Longest response body kept in [`LlmError::Http`], in characters.
const BODY_CAP: usize = 300;
/// A larger response body is not read to the end.
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const LIST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct Endpoint {
    pub base_url: String,
    pub model: String,
    pub api_key: Option<String>,
    /// Asks the model not to think first (`chat_template_kwargs.enable_thinking: false`,
    /// understood by llama.cpp, vLLM and LM Studio; OpenAI rejects it, so it is a setting).
    pub no_thinking: bool,
    /// Caps the length of the answer (`max_tokens`); `None` leaves it to the server.
    pub max_tokens: Option<u32>,
}

impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoint")
            .field("base_url", &self.base_url)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LlmError {
    #[error("invalid endpoint URL")]
    InvalidUrl,
    #[error("endpoint unreachable")]
    Unreachable,
    #[error("endpoint timed out")]
    Timeout,
    /// The connection was made, then closed or reset before the answer was complete.
    #[error("connection to the endpoint broke off")]
    ConnectionLost,
    #[error("endpoint rejected the API key")]
    Auth,
    #[error("endpoint answered HTTP {status}")]
    Http {
        status: u16,
        /// At most 300 characters.
        body: String,
    },
    #[error("response is not a valid OpenAI response")]
    BadResponse,
    #[error("response has no content")]
    Empty,
    /// The stream ended without `[DONE]` or a `finish_reason`: the server closed the
    /// connection early, often a time limit of its own.
    #[error("stream closed early after {secs} s")]
    Cut { secs: u64, thinking_chars: usize },
    /// `finish_reason: "length"`: the model hit its token limit before it was done.
    #[error("answer hit the length limit")]
    LengthLimit { thinking_chars: usize },
    /// The stream ended normally, but the model only thought and wrote no answer.
    #[error("model only thought")]
    OnlyThinking { thinking_chars: usize },
    #[error("response is too large")]
    TooLarge,
    #[error("the API key is only sent over https")]
    KeyNeedsHttps,
}

impl LlmError {
    /// What the app shows, in the language of the window.
    pub fn message(&self) -> UiMessage {
        let m = UiMessage::new;
        match self {
            LlmError::InvalidUrl => m(Code::LlmInvalidUrl),
            LlmError::Unreachable => m(Code::LlmUnreachable),
            LlmError::Timeout => m(Code::LlmTimeout),
            LlmError::ConnectionLost => m(Code::LlmConnectionLost),
            LlmError::Auth => m(Code::LlmAuth),
            LlmError::Http { status, body } if body.is_empty() => {
                m(Code::LlmHttp).with("status", *status)
            }
            LlmError::Http { status, body } => m(Code::LlmHttpBody)
                .with("status", *status)
                .with("body", body.as_str()),
            LlmError::BadResponse => m(Code::LlmBadResponse),
            LlmError::Empty => m(Code::LlmEmpty),
            LlmError::Cut {
                secs,
                thinking_chars,
            } => m(Code::LlmCut)
                .with("duration", duration_text(*secs))
                .with("thinking_chars", *thinking_chars),
            LlmError::LengthLimit { thinking_chars } => {
                m(Code::LlmLengthLimit).with("thinking_chars", *thinking_chars)
            }
            LlmError::OnlyThinking { thinking_chars } => {
                m(Code::LlmOnlyThinking).with("thinking_chars", *thinking_chars)
            }
            LlmError::TooLarge => m(Code::LlmTooLarge).with("mb", MAX_BODY_BYTES / (1024 * 1024)),
            LlmError::KeyNeedsHttps => m(Code::LlmKeyNeedsHttps),
        }
    }
}

/// `95` → "1 min 35 s", `40` → "40 s".
fn duration_text(secs: u64) -> String {
    match (secs / 60, secs % 60) {
        (0, s) => format!("{s} s"),
        (m, s) => format!("{m} min {s} s"),
    }
}

/// Trims the URL, drops a trailing `/` and a trailing `/chat/completions`; only `http` and
/// `https` with a host are accepted. A URL without a path gets `/v1`, the path of LM Studio,
/// Ollama, vLLM and OpenAI; any other path is kept as typed.
pub fn normalize_base_url(s: &str) -> Result<String, LlmError> {
    let mut s = s.trim().trim_end_matches('/');
    if let Some(rest) = s.strip_suffix("/chat/completions") {
        s = rest.trim_end_matches('/');
    }
    let url = Url::parse(s).map_err(|_| LlmError::InvalidUrl)?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err(LlmError::InvalidUrl);
    }
    if url.path() == "/" && url.query().is_none() && url.fragment().is_none() {
        return Ok(format!("{s}/v1"));
    }
    Ok(s.to_owned())
}

/// Whether the host is `localhost` or a loopback/private address (so the mails stay local).
pub fn is_private_host(base_url: &str) -> bool {
    let Ok(url) = Url::parse(base_url.trim()) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    // IPv6 hosts come in brackets.
    match host.trim_start_matches('[').trim_end_matches(']').parse() {
        Ok(IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private(),
        Ok(IpAddr::V6(ip)) => ip.is_loopback() || ip.segments()[0] & 0xfe00 == 0xfc00,
        Err(_) => false,
    }
}

fn client(timeout: Duration) -> Result<Client, LlmError> {
    crate::tls::install_ring_provider();
    Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(timeout)
        // The key must not follow a redirect to another host.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| LlmError::Unreachable)
}

/// No connection made (refused, DNS, no route, connect timeout): `Unreachable`. Once connected,
/// an expired time limit is `Timeout` and anything else (closed, reset) is `ConnectionLost`.
fn map_send_error(e: reqwest::Error) -> LlmError {
    if e.is_builder() {
        LlmError::InvalidUrl
    } else if e.is_connect() {
        LlmError::Unreachable
    } else if e.is_timeout() {
        LlmError::Timeout
    } else {
        LlmError::ConnectionLost
    }
}

/// Reads the body; `None` once it grows past `MAX_BODY_BYTES`.
async fn read_body(mut resp: reqwest::Response) -> Result<Option<String>, LlmError> {
    if resp
        .content_length()
        .is_some_and(|n| n > MAX_BODY_BYTES as u64)
    {
        return Ok(None);
    }
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(map_send_error)? {
        if buf.len() + chunk.len() > MAX_BODY_BYTES {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

/// Sends the request and returns the body of a successful response (at most 4 MB).
async fn send(req: reqwest::RequestBuilder) -> Result<String, LlmError> {
    checked_body(req.send().await.map_err(map_send_error)?).await
}

/// The body of a successful response (at most 4 MB); other statuses become errors.
async fn checked_body(resp: reqwest::Response) -> Result<String, LlmError> {
    let status = resp.status();
    if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
        return Err(LlmError::Auth);
    }
    let body = read_body(resp).await?;
    if !status.is_success() {
        return Err(LlmError::Http {
            status: status.as_u16(),
            body: body.unwrap_or_default().chars().take(BODY_CAP).collect(),
        });
    }
    body.ok_or(LlmError::TooLarge)
}

/// Adds the key. Over plain http it only goes to a local or private host.
fn authorize(
    req: reqwest::RequestBuilder,
    ep: &Endpoint,
) -> Result<reqwest::RequestBuilder, LlmError> {
    match ep.api_key.as_deref().filter(|k| !k.is_empty()) {
        Some(key) => {
            let https = Url::parse(ep.base_url.trim()).is_ok_and(|u| u.scheme() == "https");
            if !https && !is_private_host(&ep.base_url) {
                return Err(LlmError::KeyNeedsHttps);
            }
            Ok(req.bearer_auth(key))
        }
        None => Ok(req),
    }
}

fn chat_request(
    http: Client,
    ep: &Endpoint,
    system: &str,
    user: &str,
    stream: bool,
) -> Result<reqwest::RequestBuilder, LlmError> {
    let base = normalize_base_url(&ep.base_url)?;
    // No temperature: the server's own setting fits its model; thinking models loop
    // at low temperatures.
    let mut body = json!({
        "model": ep.model,
        "messages": [
            {"role": "system", "content": system},
            {"role": "user", "content": user},
        ],
        "stream": stream,
    });
    if ep.no_thinking {
        body["chat_template_kwargs"] = json!({"enable_thinking": false});
    }
    if let Some(n) = ep.max_tokens {
        body["max_tokens"] = json!(n);
    }
    let req = http.post(format!("{base}/chat/completions")).json(&body);
    authorize(req, ep)
}

/// One chat completion; returns `choices[0].message.content`, trimmed.
pub async fn chat(
    ep: &Endpoint,
    system: &str,
    user: &str,
    timeout: Duration,
) -> Result<String, LlmError> {
    let text = send(chat_request(client(timeout)?, ep, system, user, false)?).await?;
    parse_chat(&text)
}

/// Like [`chat`], but a request carrying the answer cap that the server refuses with HTTP 400
/// is repeated once without it (some servers do not know `max_tokens`). Any other failure, or
/// a second one, is returned as it is.
pub async fn chat_capped(
    ep: &Endpoint,
    system: &str,
    user: &str,
    timeout: Duration,
) -> Result<String, LlmError> {
    match chat(ep, system, user, timeout).await {
        Err(LlmError::Http { status: 400, .. }) if ep.max_tokens.is_some() => {
            let uncapped = Endpoint {
                max_tokens: None,
                ..ep.clone()
            };
            chat(&uncapped, system, user, timeout).await
        }
        other => other,
    }
}

/// How far a streamed answer has come: characters of the model's thinking (reasoning models
/// that send it) and of the answer itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StreamProgress {
    pub thinking_chars: usize,
    pub answer_chars: usize,
}

/// Time limits of a streamed answer: `idle` is the longest silence (a local model reading a
/// long prompt sends nothing for minutes), `total` the whole answer including the thinking.
#[derive(Debug, Clone, Copy)]
pub struct StreamLimits {
    pub idle: Duration,
    pub total: Duration,
}

/// Like [`chat`], but asks for a streamed answer and reports its progress after every piece.
/// A server that ignores `stream` and answers in one piece works too. Only the answer counts
/// against the 4 MB limit; the thinking is counted, not kept.
pub async fn chat_streaming(
    ep: &Endpoint,
    system: &str,
    user: &str,
    limits: StreamLimits,
    on_progress: &(dyn Fn(StreamProgress) + Send + Sync),
) -> Result<String, LlmError> {
    crate::tls::install_ring_provider();
    let started = std::time::Instant::now();
    let http = Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(limits.idle)
        .timeout(limits.total)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| LlmError::Unreachable)?;
    let resp = chat_request(http, ep, system, user, true)?
        .send()
        .await
        .map_err(map_send_error)?;
    let is_sse = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim_start().starts_with("text/event-stream"));
    if !resp.status().is_success() || !is_sse {
        return parse_chat(&checked_body(resp).await?);
    }
    read_stream(resp, started, on_progress).await
}

/// Collects the `delta` pieces of a server-sent event stream. Lines that are not JSON
/// (keep-alives, comments) are skipped. A stream must end with `[DONE]` or a
/// `finish_reason`; one that just stops was cut off and its answer is not used.
async fn read_stream(
    mut resp: reqwest::Response,
    started: std::time::Instant,
    on_progress: &(dyn Fn(StreamProgress) + Send + Sync),
) -> Result<String, LlmError> {
    let mut pending: Vec<u8> = Vec::new();
    let mut answer = String::new();
    let mut progress = StreamProgress::default();
    let mut finish: Option<String> = None;
    let conclude =
        |answer: String, finish: Option<String>, progress: StreamProgress, done: bool| {
            let thinking_chars = progress.thinking_chars;
            match finish.as_deref() {
                Some("length") => Err(LlmError::LengthLimit { thinking_chars }),
                None if !done => Err(LlmError::Cut {
                    secs: started.elapsed().as_secs(),
                    thinking_chars,
                }),
                _ if answer.trim().is_empty() && thinking_chars > 0 => {
                    Err(LlmError::OnlyThinking { thinking_chars })
                }
                _ => finish_answer(answer),
            }
        };
    while let Some(chunk) = resp.chunk().await.map_err(map_send_error)? {
        pending.extend_from_slice(&chunk);
        // One event line never comes near this; a server that never ends its line does.
        if pending.len() > MAX_BODY_BYTES {
            return Err(LlmError::TooLarge);
        }
        while let Some(end) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let Some(data) = line.trim().strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data == "[DONE]" {
                return conclude(answer, finish, progress, true);
            }
            let Ok(v) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if let Some(err) = v.get("error") {
                let msg = err
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| err.as_str())
                    .map(str::to_owned)
                    .unwrap_or_else(|| err.to_string());
                return Err(LlmError::Http {
                    status: 200,
                    body: msg.chars().take(BODY_CAP).collect(),
                });
            }
            if let Some(r) = v
                .pointer("/choices/0/finish_reason")
                .and_then(Value::as_str)
            {
                finish = Some(r.to_owned());
            }
            let delta = v.pointer("/choices/0/delta");
            let piece = |key: &str| {
                delta
                    .and_then(|d| d.get(key))
                    .and_then(Value::as_str)
                    .filter(|t| !t.is_empty())
            };
            let before = progress;
            for key in ["reasoning_content", "reasoning"] {
                if let Some(t) = piece(key) {
                    progress.thinking_chars += t.chars().count();
                }
            }
            if let Some(t) = piece("content") {
                if answer.len() + t.len() > MAX_BODY_BYTES {
                    return Err(LlmError::TooLarge);
                }
                progress.answer_chars += t.chars().count();
                answer.push_str(t);
            }
            if progress != before {
                on_progress(progress);
            }
        }
    }
    conclude(answer, finish, progress, false)
}

fn finish_answer(answer: String) -> Result<String, LlmError> {
    let t = answer.trim();
    if t.is_empty() {
        Err(LlmError::Empty)
    } else {
        Ok(t.to_owned())
    }
}

/// `choices[0].message.content` of a complete chat response, trimmed.
fn parse_chat(text: &str) -> Result<String, LlmError> {
    let v: Value = serde_json::from_str(text).map_err(|_| LlmError::BadResponse)?;
    let choices = v
        .get("choices")
        .and_then(Value::as_array)
        .ok_or(LlmError::BadResponse)?;
    let content = choices
        .first()
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or(LlmError::Empty)?;
    Ok(content.to_owned())
}

/// The sorted model ids of `GET /models`.
pub async fn list_models(ep: &Endpoint) -> Result<Vec<String>, LlmError> {
    let base = normalize_base_url(&ep.base_url)?;
    let req = client(LIST_TIMEOUT)?.get(format!("{base}/models"));
    let text = send(authorize(req, ep)?).await?;
    let v: Value = serde_json::from_str(&text).map_err(|_| LlmError::BadResponse)?;
    let data = v
        .get("data")
        .and_then(Value::as_array)
        .ok_or(LlmError::BadResponse)?;
    let mut ids: Vec<String> = data
        .iter()
        .filter_map(|m| m.get("id").and_then(Value::as_str))
        .map(str::to_owned)
        .collect();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

/// Shared test double: a tiny HTTP/1.1 server on a loopback port (also for other crates'
/// tests through the `testing` feature).
#[cfg(any(test, feature = "testing"))]
pub mod mock {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    /// What the server does with every request.
    #[derive(Clone)]
    pub enum Reply {
        /// Answers with this status, content type and body.
        Canned {
            status: u16,
            content_type: &'static str,
            body: String,
        },
        /// Reads the request and never answers.
        Never,
        /// Reads the request and closes the connection without an answer (the client sees
        /// an unreachable endpoint).
        Hangup,
        /// Answers with a chat completion after a pause.
        ChatAfter { content: String, pause: Duration },
        /// Answers HTTP 400 to a request that carries `max_tokens` and with a chat completion
        /// to one that does not (a server that refuses the cap).
        RefusesCap { content: String },
    }

    impl Reply {
        pub fn json(body: &str) -> Reply {
            Reply::Canned {
                status: 200,
                content_type: "application/json",
                body: body.into(),
            }
        }

        /// A streamed chat completion: one `data:` event per piece, then `[DONE]`.
        pub fn stream(pieces: &[&str]) -> Reply {
            let mut body = String::new();
            for p in pieces {
                let ev = serde_json::json!({"choices": [{"delta": {"content": p}}]});
                body.push_str(&format!("data: {ev}\n\n"));
            }
            body.push_str("data: [DONE]\n\n");
            Reply::Canned {
                status: 200,
                content_type: "text/event-stream",
                body,
            }
        }

        /// A chat completion with this content.
        pub fn chat(content: &str) -> Reply {
            Reply::json(
                &serde_json::json!({"choices": [{"message": {"content": content}}]}).to_string(),
            )
        }
    }

    pub struct Mock {
        /// `http://127.0.0.1:<port>/v1`
        pub base_url: String,
        requests: Arc<Mutex<Vec<String>>>,
        connections: Arc<AtomicUsize>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Mock {
        pub async fn start(reply: Reply) -> Mock {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let connections = Arc::new(AtomicUsize::new(0));
            let (reqs, conns) = (requests.clone(), connections.clone());
            let task = tokio::spawn(async move {
                loop {
                    let Ok((stream, _)) = listener.accept().await else {
                        return;
                    };
                    conns.fetch_add(1, Ordering::SeqCst);
                    tokio::spawn(handle(stream, reply.clone(), reqs.clone()));
                }
            });
            Mock {
                base_url: format!("http://127.0.0.1:{port}/v1"),
                requests,
                connections,
                task,
            }
        }

        /// Number of accepted connections.
        pub fn connections(&self) -> usize {
            self.connections.load(Ordering::SeqCst)
        }

        /// The raw requests (head and body) received so far.
        pub fn requests(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl Drop for Mock {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn read_request(stream: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
                let len = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if buf.len() >= end + 4 + len {
                    break;
                }
            }
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    async fn handle(mut stream: TcpStream, reply: Reply, requests: Arc<Mutex<Vec<String>>>) {
        let req = read_request(&mut stream).await;
        let capped = req.contains("max_tokens");
        requests.lock().unwrap().push(req);
        let reply = match reply {
            Reply::ChatAfter { content, pause } => {
                tokio::time::sleep(pause).await;
                Reply::chat(&content)
            }
            Reply::RefusesCap { content } if !capped => Reply::chat(&content),
            Reply::RefusesCap { .. } => Reply::Canned {
                status: 400,
                content_type: "application/json",
                body: r#"{"error":{"message":"max_tokens is not supported"}}"#.into(),
            },
            other => other,
        };
        match reply {
            Reply::ChatAfter { .. } | Reply::RefusesCap { .. } => unreachable!(),
            Reply::Never => tokio::time::sleep(Duration::from_secs(3600)).await,
            Reply::Hangup => drop(stream),
            Reply::Canned {
                status,
                content_type,
                body,
            } => {
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(body.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock::{Mock, Reply};
    use super::*;

    fn ep(base_url: &str) -> Endpoint {
        Endpoint {
            base_url: base_url.into(),
            model: "m1".into(),
            api_key: Some("k".into()),
            no_thinking: false,
            max_tokens: None,
        }
    }

    async fn chat_once(reply: Reply) -> Result<String, LlmError> {
        let mock = Mock::start(reply).await;
        chat(&ep(&mock.base_url), "sys", "usr", Duration::from_secs(5)).await
    }

    fn status(status: u16, body: &str) -> Reply {
        Reply::Canned {
            status,
            content_type: "text/plain",
            body: body.into(),
        }
    }

    #[tokio::test]
    async fn chat_returns_content() {
        let mock = Mock::start(Reply::chat("  Anleitung \n")).await;
        let out = chat(&ep(&mock.base_url), "sys", "usr", Duration::from_secs(5)).await;
        assert_eq!(out, Ok("Anleitung".to_string()));
        let req = mock.requests().remove(0);
        assert!(req.starts_with("POST /v1/chat/completions "));
        assert!(req.to_lowercase().contains("authorization: bearer k"));
        assert!(!req.contains("temperature"));
        assert!(!req.contains("chat_template_kwargs"));
        assert!(req.contains("\"stream\":false"));
        assert!(req.contains("\"model\":\"m1\""));
    }

    #[tokio::test]
    async fn no_thinking_asks_the_template_to_skip_it() {
        let mock = Mock::start(Reply::chat("OK")).await;
        let e = Endpoint {
            no_thinking: true,
            ..ep(&mock.base_url)
        };
        assert_eq!(
            chat(&e, "s", "u", Duration::from_secs(5)).await.unwrap(),
            "OK"
        );
        let req = mock.requests().remove(0);
        assert!(req.contains("\"chat_template_kwargs\":{\"enable_thinking\":false}"));
    }

    #[tokio::test]
    async fn max_tokens_is_sent_only_when_set() {
        let mock = Mock::start(Reply::chat("OK")).await;
        let capped = Endpoint {
            max_tokens: Some(400),
            ..ep(&mock.base_url)
        };
        chat(&capped, "s", "u", Duration::from_secs(5))
            .await
            .unwrap();
        chat(&ep(&mock.base_url), "s", "u", Duration::from_secs(5))
            .await
            .unwrap();
        let reqs = mock.requests();
        assert!(reqs[0].contains("\"max_tokens\":400"), "{}", reqs[0]);
        assert!(!reqs[1].contains("max_tokens"), "{}", reqs[1]);
        // The streamed request carries it too.
        let mock = Mock::start(Reply::chat("OK")).await;
        let capped = Endpoint {
            max_tokens: Some(400),
            ..ep(&mock.base_url)
        };
        chat_streaming(&capped, "s", "u", LIMITS, &|_| {})
            .await
            .unwrap();
        assert!(mock.requests()[0].contains("\"max_tokens\":400"));
    }

    #[tokio::test]
    async fn chat_capped_repeats_once_without_the_cap_after_an_http_400() {
        let mock = Mock::start(Reply::RefusesCap {
            content: "OK".into(),
        })
        .await;
        let capped = Endpoint {
            max_tokens: Some(2000),
            ..ep(&mock.base_url)
        };
        let t = Duration::from_secs(5);
        assert_eq!(chat_capped(&capped, "s", "u", t).await, Ok("OK".into()));
        let reqs = mock.requests();
        assert_eq!(reqs.len(), 2);
        assert!(reqs[0].contains("\"max_tokens\":2000"), "{}", reqs[0]);
        assert!(!reqs[1].contains("max_tokens"), "{}", reqs[1]);
        // Without a cap there is nothing to retry; other statuses are not retried.
        let plain = ep(&mock.base_url);
        assert!(matches!(chat_capped(&plain, "s", "u", t).await, Ok(_)));
        let mock = Mock::start(status(500, "down")).await;
        let capped = Endpoint {
            max_tokens: Some(2000),
            ..ep(&mock.base_url)
        };
        assert!(chat_capped(&capped, "s", "u", t).await.is_err());
        assert_eq!(mock.requests().len(), 1);
    }

    #[tokio::test]
    async fn chat_401_is_auth() {
        assert_eq!(chat_once(status(401, "nope")).await, Err(LlmError::Auth));
    }

    #[tokio::test]
    async fn chat_html_body_is_bad_response() {
        let reply = Reply::Canned {
            status: 200,
            content_type: "text/html",
            body: "<html>login</html>".into(),
        };
        assert_eq!(chat_once(reply).await, Err(LlmError::BadResponse));
    }

    #[tokio::test]
    async fn chat_empty_choices_is_empty() {
        assert_eq!(
            chat_once(Reply::json(r#"{"choices":[]}"#)).await,
            Err(LlmError::Empty)
        );
    }

    #[tokio::test]
    async fn chat_500_keeps_capped_body() {
        let body = "x".repeat(1000);
        match chat_once(status(500, &body)).await {
            Err(LlmError::Http { status, body }) => {
                assert_eq!(status, 500);
                assert_eq!(body.chars().count(), 300);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn chat_times_out() {
        let mock = Mock::start(Reply::Never).await;
        let out = chat(&ep(&mock.base_url), "s", "u", Duration::from_millis(200)).await;
        assert_eq!(out, Err(LlmError::Timeout));
    }

    #[tokio::test]
    async fn chat_unreachable() {
        // Nothing listens on a port that was just freed: the connection is refused.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let url = format!("http://127.0.0.1:{port}/v1");
        let out = chat(&ep(&url), "s", "u", Duration::from_secs(30)).await;
        assert_eq!(out, Err(LlmError::Unreachable));
    }

    #[tokio::test]
    async fn a_connect_timeout_is_unreachable() {
        // A blackhole address and a connect limit that expires at once: whatever the network
        // does (time out or refuse), no connection was made, so the endpoint is unreachable.
        crate::tls::install_ring_provider();
        let http = Client::builder()
            .connect_timeout(Duration::from_millis(1))
            .build()
            .unwrap();
        let e = http
            .post("http://10.255.255.1:9/v1/chat/completions")
            .send()
            .await
            .unwrap_err();
        assert!(e.is_connect(), "{e:?}");
        assert_eq!(map_send_error(e), LlmError::Unreachable);
    }

    #[tokio::test]
    async fn a_hang_up_after_the_request_is_a_lost_connection() {
        let mock = Mock::start(Reply::Hangup).await;
        let out = chat(&ep(&mock.base_url), "s", "u", Duration::from_secs(5)).await;
        assert_eq!(out, Err(LlmError::ConnectionLost));
        assert_eq!(mock.connections(), 1);
    }

    #[test]
    fn a_lost_connection_has_its_own_message() {
        assert_eq!(
            LlmError::ConnectionLost.message(),
            UiMessage::new(Code::LlmConnectionLost)
        );
    }

    #[tokio::test]
    async fn base_url_without_path_reaches_v1() {
        let mock = Mock::start(Reply::chat("OK")).await;
        let bare = mock.base_url.trim_end_matches("/v1");
        let got = chat(&ep(bare), "s", "u", Duration::from_secs(5)).await;
        assert_eq!(got.unwrap(), "OK");
        assert!(mock.requests()[0].starts_with("POST /v1/chat/completions "));
    }

    const LIMITS: StreamLimits = StreamLimits {
        idle: Duration::from_secs(5),
        total: Duration::from_secs(5),
    };

    #[tokio::test]
    async fn streamed_chat_thinking_does_not_count_against_the_limit() {
        // About 6 MB of stream, nearly all of it thinking: the answer is what is kept.
        let piece = "x".repeat(1000);
        let mut body = String::new();
        for _ in 0..6000 {
            let ev = serde_json::json!({"choices": [{"delta": {"reasoning_content": piece}}]});
            body.push_str(&format!(
                "data: {ev}

"
            ));
        }
        body.push_str(
            ": keep-alive

data: 

",
        );
        body.push_str(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Fertig\"}}]}

data: [DONE]

",
        );
        let mock = Mock::start(Reply::Canned {
            status: 200,
            content_type: "text/event-stream",
            body,
        })
        .await;
        let got = chat_streaming(&ep(&mock.base_url), "s", "u", LIMITS, &|_| {}).await;
        assert_eq!(got.unwrap(), "Fertig");
    }

    #[tokio::test]
    async fn streamed_chat_answer_over_4_mb_is_too_large() {
        let piece = "x".repeat(MAX_BODY_BYTES / 2 + 1);
        let mock = Mock::start(Reply::stream(&[&piece, &piece])).await;
        let got = chat_streaming(&ep(&mock.base_url), "s", "u", LIMITS, &|_| {}).await;
        assert_eq!(got, Err(LlmError::TooLarge));
    }

    #[tokio::test]
    async fn streamed_chat_reports_progress_and_joins_pieces() {
        let mock = Mock::start(Reply::stream(&["Hallo", " Wält", "!"])).await;
        let seen = std::sync::Mutex::new(Vec::new());
        let got = chat_streaming(&ep(&mock.base_url), "s", "u", LIMITS, &|p| {
            seen.lock().unwrap().push(p.answer_chars)
        })
        .await;
        assert_eq!(got.unwrap(), "Hallo Wält!");
        assert_eq!(*seen.lock().unwrap(), vec![5, 10, 11]);
        assert!(mock.requests()[0].contains("\"stream\":true"));
    }

    #[tokio::test]
    async fn streamed_chat_counts_thinking_apart() {
        let body = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hmm\"}}]}\n\n\
                    data: {\"choices\":[{\"delta\":{\"content\":\"Ja\"}}]}\n\ndata: [DONE]\n\n";
        let mock = Mock::start(Reply::Canned {
            status: 200,
            content_type: "text/event-stream",
            body: body.into(),
        })
        .await;
        let seen = std::sync::Mutex::new(Vec::new());
        let got = chat_streaming(&ep(&mock.base_url), "s", "u", LIMITS, &|p| {
            seen.lock().unwrap().push(p)
        })
        .await;
        assert_eq!(got.unwrap(), "Ja");
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen[0],
            StreamProgress {
                thinking_chars: 3,
                answer_chars: 0
            }
        );
        assert_eq!(
            seen[1],
            StreamProgress {
                thinking_chars: 3,
                answer_chars: 2
            }
        );
    }

    #[tokio::test]
    async fn streamed_chat_accepts_a_plain_answer_and_errors() {
        let mock = Mock::start(Reply::chat("ganz")).await;
        let got = chat_streaming(&ep(&mock.base_url), "s", "u", LIMITS, &|_| {}).await;
        assert_eq!(got.unwrap(), "ganz");
        let err = Mock::start(Reply::Canned {
            status: 200,
            content_type: "text/event-stream",
            body: "data: {\"error\":{\"message\":\"Model unloaded\"}}\n\n".into(),
        })
        .await;
        let got = chat_streaming(&ep(&err.base_url), "s", "u", LIMITS, &|_| {}).await;
        assert!(matches!(got, Err(LlmError::Http { body, .. }) if body == "Model unloaded"));
        let empty = Mock::start(Reply::stream(&[])).await;
        let got = chat_streaming(&ep(&empty.base_url), "s", "u", LIMITS, &|_| {}).await;
        assert_eq!(got, Err(LlmError::Empty));
    }

    async fn stream_of(body: &str) -> Result<String, LlmError> {
        let mock = Mock::start(Reply::Canned {
            status: 200,
            content_type: "text/event-stream",
            body: body.into(),
        })
        .await;
        chat_streaming(&ep(&mock.base_url), "s", "u", LIMITS, &|_| {}).await
    }

    const THINK: &str = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"hmm\"}}]}\n\n";
    const ANSWER: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"Ja\"}}]}\n\n";

    #[tokio::test]
    async fn streamed_chat_without_an_end_was_cut_off() {
        let got = stream_of(THINK).await;
        assert!(
            matches!(got, Err(LlmError::Cut { thinking_chars: 3, secs }) if secs < 5),
            "{got:?}"
        );
        // A half answer without an end is not used either.
        let got = stream_of(&format!("{THINK}{ANSWER}")).await;
        assert!(matches!(got, Err(LlmError::Cut { .. })), "{got:?}");
    }

    #[tokio::test]
    async fn streamed_chat_finish_reason_ends_the_stream() {
        let stop = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
        assert_eq!(stream_of(&format!("{ANSWER}{stop}")).await.unwrap(), "Ja");
        let length = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n";
        assert_eq!(
            stream_of(&format!("{THINK}{ANSWER}{length}data: [DONE]\n\n")).await,
            Err(LlmError::LengthLimit { thinking_chars: 3 })
        );
    }

    #[tokio::test]
    async fn streamed_chat_with_only_thinking_says_so() {
        let stop = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n";
        assert_eq!(
            stream_of(&format!("{THINK}{stop}data: [DONE]\n\n")).await,
            Err(LlmError::OnlyThinking { thinking_chars: 3 })
        );
    }

    #[test]
    fn stream_end_errors_read_well() {
        assert_eq!(duration_text(40), "40 s");
        assert_eq!(duration_text(1395), "23 min 15 s");
    }

    #[test]
    fn errors_become_messages_with_numbers_as_params() {
        let cut = LlmError::Cut {
            secs: 1395,
            thinking_chars: 180_000,
        };
        assert_eq!(
            cut.message(),
            UiMessage::new(Code::LlmCut)
                .with("duration", "23 min 15 s")
                .with("thinking_chars", 180_000)
        );
        assert_eq!(
            LlmError::OnlyThinking { thinking_chars: 12 }.message(),
            UiMessage::new(Code::LlmOnlyThinking).with("thinking_chars", 12)
        );
        assert_eq!(
            LlmError::LengthLimit { thinking_chars: 5 }.message(),
            UiMessage::new(Code::LlmLengthLimit).with("thinking_chars", 5)
        );
        assert_eq!(
            LlmError::Http {
                status: 503,
                body: String::new()
            }
            .message(),
            UiMessage::new(Code::LlmHttp).with("status", 503)
        );
        assert_eq!(
            LlmError::Http {
                status: 400,
                body: "bad".into()
            }
            .message(),
            UiMessage::new(Code::LlmHttpBody)
                .with("status", 400)
                .with("body", "bad")
        );
        assert_eq!(
            LlmError::KeyNeedsHttps.message(),
            UiMessage::new(Code::LlmKeyNeedsHttps)
        );
        assert_eq!(
            LlmError::TooLarge.message(),
            UiMessage::new(Code::LlmTooLarge).with("mb", 4)
        );
    }

    #[tokio::test]
    async fn list_models_is_sorted() {
        let mock = Mock::start(Reply::json(
            r#"{"data":[{"id":"b"},{"id":"a"},{"object":"x"}]}"#,
        ))
        .await;
        let out = list_models(&ep(&mock.base_url)).await;
        assert_eq!(out, Ok(vec!["a".to_string(), "b".to_string()]));
        assert!(mock.requests()[0].starts_with("GET /v1/models "));
    }

    #[test]
    fn normalize_base_url_variants() {
        for input in [
            "http://h:1234/v1/",
            "  http://h:1234/v1/chat/completions ",
            "http://h:1234/v1/chat/completions/",
            "http://h:1234",
            " http://h:1234/ ",
            "http://h:1234/chat/completions",
        ] {
            assert_eq!(normalize_base_url(input).unwrap(), "http://h:1234/v1");
        }
        // Another path stays as typed.
        assert_eq!(
            normalize_base_url("https://openrouter.ai/api/v1").unwrap(),
            "https://openrouter.ai/api/v1"
        );
        assert_eq!(normalize_base_url("ftp://h"), Err(LlmError::InvalidUrl));
        assert_eq!(normalize_base_url(""), Err(LlmError::InvalidUrl));
        assert_eq!(normalize_base_url("nonsense"), Err(LlmError::InvalidUrl));
    }

    #[test]
    fn is_private_host_cases() {
        for h in [
            "http://192.168.0.10:1234/v1",
            "http://localhost:1234/v1",
            "http://10.1.2.3/v1",
            "http://172.20.0.1/v1",
            "http://127.0.0.1/v1",
            "http://[::1]:8080/v1",
            "http://[fd00::1]/v1",
        ] {
            assert!(is_private_host(h), "{h}");
        }
        for h in [
            "https://api.openai.com/v1",
            "http://172.32.0.1/v1",
            "http://8.8.8.8/v1",
            "http://[2001:db8::1]/v1",
            "garbage",
        ] {
            assert!(!is_private_host(h), "{h}");
        }
    }

    #[tokio::test]
    async fn key_is_not_sent_over_http_to_a_public_host() {
        // Nothing is sent: the call fails before any connection.
        let public = ep("http://8.8.8.8:1/v1");
        let out = chat(&public, "s", "u", Duration::from_secs(5)).await;
        assert_eq!(out, Err(LlmError::KeyNeedsHttps));
        assert_eq!(list_models(&public).await, Err(LlmError::KeyNeedsHttps));
        // Without a key, or over https, or to a private host the request goes out.
        let c = client(Duration::from_secs(1)).unwrap();
        let no_key = Endpoint {
            api_key: None,
            ..public.clone()
        };
        for e in [
            no_key,
            ep("https://8.8.8.8/v1"),
            ep("http://192.168.1.10/v1"),
        ] {
            assert!(authorize(c.get(&e.base_url), &e).is_ok(), "{e:?}");
        }
    }

    #[tokio::test]
    async fn chat_body_over_4_mb_is_too_large() {
        let content = "x".repeat(MAX_BODY_BYTES);
        assert_eq!(
            chat_once(Reply::chat(&content)).await,
            Err(LlmError::TooLarge)
        );
    }

    #[test]
    fn endpoint_debug_hides_key() {
        let s = format!("{:?}", ep("http://h/v1"));
        assert!(!s.contains("\"k\""));
    }
}
