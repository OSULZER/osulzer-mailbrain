//! The stdio bridge as a child process in front of the HTTP server.

mod common;

use std::net::SocketAddr;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::{call_err, call_json, fx};
use mailbrain_mcp::{McpServer, PATH};
use rmcp::model::{CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation};
use rmcp::service::{RunningService, ServiceError};
use rmcp::transport::TokioChildProcess;
use rmcp::{RoleClient, ServiceExt};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{ChildStderr, Command};

const BRIDGE: &str = env!("CARGO_BIN_EXE_mailbrain-mcp-stdio");
const MAY_HAVE_RUN: &str = "The connection to Mailbrain was lost while this action was running. It may or may not have been carried out. Check the result before trying again.";
const NOT_RUNNING: &str = "Mailbrain is not running. Start the Mailbrain app and try again.";
const REJECTED: &str =
    "Mailbrain rejected the access key. Create a new one in the app under \"Agents\".";
const WAIT: Duration = Duration::from_secs(20);

fn bridge_command(url: &str, token: Option<&str>) -> Command {
    let mut cmd = Command::new(BRIDGE);
    cmd.env("MAILBRAIN_URL", url).env_remove("MAILBRAIN_TOKEN");
    if let Some(token) = token {
        cmd.env("MAILBRAIN_TOKEN", token);
    }
    cmd
}

/// Spawns the bridge and connects to it over its stdin/stdout.
async fn bridge(url: &str, token: &str) -> (RunningService<RoleClient, ClientConfig>, ChildStderr) {
    let (child, stderr) = TokioChildProcess::builder(bridge_command(url, Some(token)))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let client = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("stdio-test-client", "0.1.0"),
    )
    .serve(child)
    .await
    .unwrap();
    (client, stderr.unwrap())
}

/// Ends the session and returns everything the bridge wrote to stderr.
async fn finish(
    client: RunningService<RoleClient, ClientConfig>,
    mut stderr: ChildStderr,
) -> String {
    client.cancel().await.unwrap();
    let mut out = String::new();
    tokio::time::timeout(WAIT, stderr.read_to_string(&mut out))
        .await
        .expect("the bridge exits when stdin closes")
        .unwrap();
    out
}

/// A loopback port nobody listens on.
fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

#[tokio::test(flavor = "multi_thread")]
async fn lists_the_same_tools_as_the_http_server() {
    let fx = fx().await;
    let direct = fx.connect().await.list_all_tools().await.unwrap();
    let (client, stderr) = bridge(&fx.url(), &fx.token).await;
    let info = client.peer_info().unwrap();
    assert_eq!(info.server_info.as_ref().unwrap().name, "mailbrain");
    assert!(info.capabilities.tools.is_some());
    assert!(info.capabilities.resources.is_none());
    assert!(info.capabilities.prompts.is_none());
    let bridged = client.list_all_tools().await.unwrap();
    assert_eq!(bridged.len(), 22);
    assert_eq!(
        serde_json::to_value(&bridged).unwrap(),
        serde_json::to_value(&direct).unwrap()
    );
    finish(client, stderr).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn call_is_forwarded_and_logged_under_the_token_s_client() {
    let fx = fx().await;
    let (client, stderr) = bridge(&fx.url(), &fx.token).await;
    let e = call_json(&client, "get_email", json!({"message_id": fx.mail_a})).await;
    assert_eq!(e["message_id"], json!(fx.mail_a));
    assert_eq!(e["mail_content"]["subject"], json!("Rechnung März"));
    // a tool error comes back unchanged
    assert_eq!(
        call_err(&client, "get_email", json!({"message_id": 99})).await,
        "No email with id 99."
    );
    // an unknown tool stays a protocol error
    let unknown = client
        .call_tool(CallToolRequestParams::new("delete_everything"))
        .await;
    assert!(
        matches!(unknown, Err(ServiceError::McpError(_))),
        "{unknown:?}"
    );
    let log = fx.log();
    assert_eq!(log.len(), 3, "one row per forwarded call");
    for row in &log {
        assert_eq!(row.client_name, "Claude Desktop");
    }
    let client_ids: Vec<Option<i64>> = fx
        .db
        .read(|c| {
            let mut s = c.prepare("SELECT client_id FROM activity_log")?;
            let rows = s.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<Result<Vec<Option<i64>>, _>>()?)
        })
        .unwrap();
    assert_eq!(client_ids, vec![Some(fx.client_id); 3]);
    assert_eq!(log[2].tool, "get_email");
    assert!(log[2].ok);
    assert_eq!(log[2].message_id, Some(fx.mail_a));
    assert!(!log[1].ok);
    assert_eq!(log[0].tool, "delete_everything");
    let err = finish(client, stderr).await;
    assert!(!err.contains(&fx.token));
}

#[tokio::test(flavor = "multi_thread")]
async fn reconnects_once_when_the_app_restarted() {
    let fx = fx().await;
    let url = fx.url();
    let port = fx.server.local_addr().port();
    let (client, stderr) = bridge(&url, &fx.token).await;
    call_json(&client, "list_accounts", json!({})).await;
    fx.server.shutdown().await;
    let server = McpServer::start(fx.deps.clone(), port).await.unwrap();
    let accounts = call_json(&client, "list_accounts", json!({})).await;
    assert_eq!(accounts["accounts"][0]["id"], json!(fx.acc));
    server.shutdown().await;
    assert_eq!(
        call_err(&client, "list_accounts", json!({})).await,
        NOT_RUNNING
    );
    let err = finish(client, stderr).await;
    assert!(!err.contains(&fx.token));
}

/// What the proxy does to the first `tools/call` of its tool.
#[derive(Clone, Copy)]
enum Fault {
    /// Forwards the call, lets it finish and closes the client connection without the answer.
    DropAnswer,
    /// Forwards the call with a session id the server does not know.
    UnknownSession,
}

/// The session ids (as sent by the bridge) of the forwarded calls of the proxy's tool.
type Seen = Arc<Mutex<Vec<String>>>;

/// An HTTP proxy in front of `upstream` that applies `fault` once; returns its MCP URL.
/// Every forwarded request is sent with `connection: close`, so each request of the
/// bridge comes on a connection of its own.
async fn proxy(upstream: SocketAddr, tool: &'static str, fault: Fault) -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}{PATH}", listener.local_addr().unwrap());
    let armed = Arc::new(AtomicBool::new(true));
    let seen: Seen = Arc::default();
    let calls = seen.clone();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            let (armed, calls) = (armed.clone(), calls.clone());
            tokio::spawn(relay(client, upstream, tool, fault, armed, calls));
        }
    });
    (url, seen)
}

async fn relay(
    mut client: TcpStream,
    upstream: SocketAddr,
    tool: &str,
    fault: Fault,
    armed: Arc<AtomicBool>,
    seen: Seen,
) {
    let Some((head, body)) = read_request(&mut client).await else {
        return;
    };
    let session = |line: &str| {
        line.to_ascii_lowercase()
            .starts_with("mcp-session-id:")
            .then(|| line.split_once(':').unwrap().1.trim().to_string())
    };
    let call: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let is_call = call["method"] == json!("tools/call") && call["params"]["name"] == json!(tool);
    let faulty = is_call && armed.swap(false, Ordering::SeqCst);
    if is_call {
        let id = head.lines().find_map(session).unwrap_or_default();
        seen.lock().unwrap().push(id);
    }
    let mut lines: Vec<String> = Vec::new();
    for line in head.lines() {
        if line.to_ascii_lowercase().starts_with("connection:") {
            continue;
        }
        if faulty && matches!(fault, Fault::UnknownSession) && session(line).is_some() {
            lines.push("mcp-session-id: no-such-session".into());
        } else {
            lines.push(line.to_string());
        }
    }
    lines.push("connection: close".into());
    let mut up = TcpStream::connect(upstream).await.unwrap();
    up.write_all(format!("{}\r\n\r\n", lines.join("\r\n")).as_bytes())
        .await
        .unwrap();
    up.write_all(&body).await.unwrap();
    if faulty && matches!(fault, Fault::DropAnswer) {
        // the call runs to its end; its answer never reaches the bridge
        let mut answer = Vec::new();
        let _ = tokio::time::timeout(WAIT, up.read_to_end(&mut answer)).await;
        return;
    }
    let _ = tokio::io::copy_bidirectional(&mut client, &mut up).await;
}

/// The request head (without the blank line) and its `content-length` body.
async fn read_request(client: &mut TcpStream) -> Option<(String, Vec<u8>)> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        let n = client.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8(buf[..end].to_vec()).unwrap();
    assert!(
        !head.to_ascii_lowercase().contains("transfer-encoding:"),
        "{head}"
    );
    let len = head
        .lines()
        .find_map(|l| {
            let (name, value) = l.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| value.trim().parse::<usize>().unwrap())
        })
        .unwrap_or(0);
    let mut body = buf[end + 4..].to_vec();
    while body.len() < len {
        let n = client.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Some((head, body))
}

/// How often the server logged a call of `tool`.
fn logged(fx: &common::Fx, tool: &str) -> usize {
    fx.log().iter().filter(|r| r.tool == tool).count()
}

fn send_args(fx: &common::Fx) -> Value {
    json!({"account_id": fx.acc, "to": ["eva@x.de"], "subject": "Angebot", "text": "Hallo"})
}

/// Makes the account send to `eva@x.de`.
fn may_send(fx: &common::Fx) {
    fx.writable(3);
    fx.db
        .write(|c| mailbrain_core::db::recipients::add(c, fx.acc, "eva@x.de", 1))
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_call_is_not_repeated_after_a_lost_answer() {
    let fx = fx().await;
    may_send(&fx);
    let (url, seen) = proxy(fx.server.local_addr(), "send_email", Fault::DropAnswer).await;
    let (client, stderr) = bridge(&url, &fx.token).await;
    // the session is open before the write call
    call_json(&client, "list_accounts", json!({})).await;
    let mut params = CallToolRequestParams::new("send_email");
    if let Value::Object(map) = send_args(&fx) {
        params = params.with_arguments(map);
    }
    match client.call_tool(params).await {
        Err(ServiceError::McpError(e)) => {
            assert_eq!(e.code.0, -32000);
            assert_eq!(e.message, MAY_HAVE_RUN);
        }
        other => panic!("expected an MCP error, got {other:?}"),
    }
    assert_eq!(seen.lock().unwrap().len(), 1, "the call was not repeated");
    assert_eq!(logged(&fx, "send_email"), 1);
    assert_eq!(fx.smtp.sent.lock().unwrap().len(), 1, "one mail sent");
    let err = finish(client, stderr).await;
    assert!(!err.contains(&fx.token));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_call_is_repeated_after_a_lost_answer() {
    let fx = fx().await;
    let (url, seen) = proxy(fx.server.local_addr(), "search_emails", Fault::DropAnswer).await;
    let (client, stderr) = bridge(&url, &fx.token).await;
    call_json(&client, "list_accounts", json!({})).await;
    let found = call_json(&client, "search_emails", json!({"query": "Rechnung"})).await;
    assert!(found.is_object(), "{found}");
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(logged(&fx, "search_emails"), 2);
    finish(client, stderr).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_write_call_is_repeated_when_the_session_is_unknown() {
    let fx = fx().await;
    may_send(&fx);
    let (url, seen) = proxy(fx.server.local_addr(), "send_email", Fault::UnknownSession).await;
    let (client, stderr) = bridge(&url, &fx.token).await;
    call_json(&client, "list_accounts", json!({})).await;
    let sent = call_json(&client, "send_email", send_args(&fx)).await;
    assert_eq!(sent["sent"], json!(true));
    let sessions = seen.lock().unwrap().clone();
    assert_eq!(
        sessions.len(),
        2,
        "rejected once, then forwarded: {sessions:?}"
    );
    assert_ne!(
        sessions[0], sessions[1],
        "the second one runs on a new session"
    );
    assert_eq!(logged(&fx, "send_email"), 1, "the call arrived once");
    assert_eq!(fx.smtp.sent.lock().unwrap().len(), 1);
    finish(client, stderr).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_token_gives_the_access_key_error() {
    let fx = fx().await;
    let (client, stderr) = bridge(&fx.url(), "mb_wrong_token_secret").await;
    match client.list_all_tools().await {
        Err(ServiceError::McpError(e)) => assert_eq!(e.message, REJECTED),
        other => panic!("expected an MCP error, got {other:?}"),
    }
    assert_eq!(
        call_err(&client, "list_accounts", json!({})).await,
        REJECTED
    );
    assert!(fx.log().is_empty(), "nothing reached the tools");
    let err = finish(client, stderr).await;
    assert!(!err.contains("mb_wrong_token_secret"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn unreachable_app_gives_the_not_running_error() {
    let url = format!("http://127.0.0.1:{}/mcp", free_port());
    let (client, stderr) = bridge(&url, "mb_some_token_secret").await;
    match client.list_all_tools().await {
        Err(ServiceError::McpError(e)) => assert_eq!(e.message, NOT_RUNNING),
        other => panic!("expected an MCP error, got {other:?}"),
    }
    assert_eq!(
        call_err(&client, "list_accounts", json!({})).await,
        NOT_RUNNING
    );
    let err = finish(client, stderr).await;
    assert!(!err.contains("mb_some_token_secret"), "{err}");
}

/// Runs the bridge with stdin closed; returns exit code, stdout and stderr.
fn run_to_exit(url: Option<&str>, token: Option<&str>) -> (Option<i32>, String, String) {
    let mut cmd = std::process::Command::new(BRIDGE);
    cmd.env_remove("MAILBRAIN_URL")
        .env_remove("MAILBRAIN_TOKEN");
    if let Some(url) = url {
        cmd.env("MAILBRAIN_URL", url);
    }
    if let Some(token) = token {
        cmd.env("MAILBRAIN_TOKEN", token);
    }
    let out = cmd.stdin(Stdio::null()).output().unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn missing_token_exits_with_code_2() {
    for token in [None, Some(""), Some("   ")] {
        let (code, stdout, stderr) = run_to_exit(None, token);
        assert_eq!(code, Some(2), "{token:?}");
        assert_eq!(stderr.trim(), "MAILBRAIN_TOKEN is not set.");
        assert!(stdout.is_empty());
    }
}

#[test]
fn non_loopback_url_exits_with_code_2() {
    let token = "mb_url_test_secret";
    for url in [
        "https://127.0.0.1:47600/mcp",
        "https://localhost/mcp",
        "http://example.com/mcp",
        "http://192.168.1.10:47600/mcp",
        "http://127.0.0.1.evil.com/mcp",
        "http://localhost.evil.com/mcp",
        "http://127.0.0.1@evil.com/",
        "http://user:pass@127.0.0.1:47600/mcp",
        "http://[::1]:47600/mcp",
        "ftp://127.0.0.1/mcp",
        "127.0.0.1:47600/mcp",
        "not a url",
    ] {
        let (code, stdout, stderr) = run_to_exit(Some(url), Some(token));
        assert_eq!(code, Some(2), "{url}");
        assert_eq!(
            stderr.trim(),
            "MAILBRAIN_URL must point to this computer.",
            "{url}"
        );
        assert!(stdout.is_empty(), "{url}");
        assert!(!stderr.contains(token));
    }
    // accepted addresses start the bridge, which ends when stdin is closed
    for url in [
        "http://127.0.0.1:47600/mcp",
        "http://localhost:1/other/path",
        "http://LOCALHOST/mcp",
    ] {
        let (code, _, stderr) = run_to_exit(Some(url), Some(token));
        assert_ne!(code, Some(2), "{url}: {stderr}");
        assert!(!stderr.contains("MAILBRAIN_URL"), "{url}: {stderr}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn stdout_carries_only_json_rpc() {
    let fx = fx().await;
    let mut child = bridge_command(&fx.url(), Some(&fx.token))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let send = |v: Value| format!("{v}\n");
    let requests = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "raw", "version": "0.1"}}}),
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {"name": "list_accounts", "arguments": {}}}),
        json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {"name": "get_email", "arguments": {"message_id": 99}}}),
    ];
    let mut seen = Vec::new();
    for (i, req) in requests.iter().enumerate() {
        stdin.write_all(send(req.clone()).as_bytes()).await.unwrap();
        stdin.flush().await.unwrap();
        if i == 0 {
            // wait for the initialize answer before the rest
            let line = tokio::time::timeout(WAIT, lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            seen.push(line);
        }
    }
    while !seen.iter().any(|l| l.contains("\"id\":4")) || seen.len() < 4 {
        let line = tokio::time::timeout(WAIT, lines.next_line())
            .await
            .expect("an answer for every request")
            .unwrap()
            .expect("stdout open");
        seen.push(line);
    }
    drop(stdin);
    while let Some(line) = tokio::time::timeout(WAIT, lines.next_line())
        .await
        .expect("stdout ends when stdin closes")
        .unwrap()
    {
        seen.push(line);
    }
    let status = tokio::time::timeout(WAIT, child.wait())
        .await
        .unwrap()
        .unwrap();
    assert!(status.success(), "{status:?}");
    let mut ids = Vec::new();
    for line in &seen {
        let v: Value = serde_json::from_str(line).unwrap_or_else(|e| panic!("{e}: {line}"));
        assert_eq!(v["jsonrpc"], json!("2.0"), "{line}");
        ids.push(v["id"].clone());
        assert!(!line.contains(&fx.token));
    }
    for id in 1..=4 {
        assert!(ids.contains(&json!(id)), "answer {id} in {seen:?}");
    }
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .await
        .unwrap();
    assert!(!stderr.contains(&fx.token));
}
