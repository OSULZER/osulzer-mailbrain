//! Unit tests of the IMAP source against an in-process fake server.

use std::sync::atomic::{AtomicBool, Ordering};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use super::*;

// ---- fake server ---------------------------------------------------------------------------

pub(crate) struct Reply {
    data: Vec<u8>,
    done: String,
    /// Sends `data` in ten pieces with this pause before each (a slow link).
    pace: Option<std::time::Duration>,
}

pub(crate) fn reply(data: impl Into<Vec<u8>>, done: &str) -> Reply {
    Reply {
        data: data.into(),
        done: done.into(),
        pace: None,
    }
}

/// `reply` sent in ten pieces with `pause` before each.
pub(crate) fn slow_reply(data: impl Into<Vec<u8>>, done: &str, pause: Duration) -> Reply {
    Reply {
        pace: Some(pause),
        ..reply(data, done)
    }
}

/// Size of a synchronising literal `{n}` at the end of a command line.
fn literal_size(line: &str) -> Option<usize> {
    line.strip_suffix('}')?.rsplit_once('{')?.1.parse().ok()
}

/// Serves any number of connections. LOGIN, EXAMINE, SELECT and LOGOUT are handled here (LOGIN
/// fails for user "bad" and once the flag given to the handler is set; EXAMINE/SELECT of a name containing
/// "Missing" fail with NO); every other command goes to `handler`, which receives the command
/// without its tag. A command ending in a literal `{n}` gets a continuation (`+`); the handler
/// then sees the line, CRLF and the literal bytes (lossy UTF-8) plus the rest of the command.
pub(crate) async fn fake_server(
    handler: impl Fn(&str, &AtomicBool) -> Reply + Send + Sync + 'static,
) -> u16 {
    fake_server_logged(handler).await.0
}

/// Every command a fake server received (without tag), in order, over all connections.
pub(crate) type CommandLog = Arc<std::sync::Mutex<Vec<String>>>;

/// `fake_server` that also records every command it receives.
pub(crate) async fn fake_server_logged(
    handler: impl Fn(&str, &AtomicBool) -> Reply + Send + Sync + 'static,
) -> (u16, CommandLog) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handler = Arc::new(handler);
    let reject_login = Arc::new(AtomicBool::new(false));
    let log: CommandLog = Arc::default();
    let log2 = log.clone();
    tokio::spawn(async move {
        loop {
            let (sock, _) = listener.accept().await.unwrap();
            let handler = handler.clone();
            let reject = reject_login.clone();
            let log = log2.clone();
            tokio::spawn(async move {
                let (r, mut w) = sock.into_split();
                let mut lines = BufReader::new(r).lines();
                let _ = w.write_all(b"* OK ready\r\n").await;
                while let Ok(Some(mut line)) = lines.next_line().await {
                    while let Some(n) = literal_size(&line) {
                        let _ = w.write_all(b"+ go ahead\r\n").await;
                        let mut buf = vec![0u8; n];
                        if lines.get_mut().read_exact(&mut buf).await.is_err() {
                            return;
                        }
                        let Ok(Some(rest)) = lines.next_line().await else {
                            return;
                        };
                        line = format!("{line}\r\n{}{rest}", String::from_utf8_lossy(&buf));
                    }
                    let (tag, cmd) = line.split_once(' ').unwrap_or((&line, ""));
                    log.lock().unwrap().push(cmd.to_string());
                    let rep = if cmd.starts_with("LOGIN") {
                        if reject.load(Ordering::SeqCst) || cmd.starts_with("LOGIN \"bad\"") {
                            reply("", "NO [AUTHENTICATIONFAILED] bad credentials")
                        } else {
                            reply("", "OK logged in")
                        }
                    } else if cmd.starts_with("EXAMINE") && cmd.contains("Broken") {
                        // imap-proto cannot parse this answer.
                        reply(BROKEN, "OK [READ-ONLY] done")
                    } else if (cmd.starts_with("EXAMINE") || cmd.starts_with("SELECT"))
                        && cmd.contains("Missing")
                    {
                        reply("", "NO no such mailbox")
                    } else if cmd.starts_with("EXAMINE") {
                        reply(
                            "* 3 EXISTS\r\n* OK [UIDVALIDITY 1] x\r\n* OK [UIDNEXT 10] x\r\n",
                            "OK [READ-ONLY] done",
                        )
                    } else if cmd.starts_with("SELECT") {
                        reply(
                            "* 3 EXISTS\r\n* OK [UIDVALIDITY 1] x\r\n* OK [UIDNEXT 10] x\r\n",
                            "OK [READ-WRITE] done",
                        )
                    } else if cmd.starts_with("LOGOUT") {
                        reply("* BYE\r\n", "OK bye")
                    } else {
                        handler(cmd, &reject)
                    };
                    match rep.pace {
                        None => {
                            let _ = w.write_all(&rep.data).await;
                        }
                        Some(pause) => {
                            for piece in rep.data.chunks(rep.data.len().div_ceil(10).max(1)) {
                                tokio::time::sleep(pause).await;
                                if w.write_all(piece).await.is_err() {
                                    return;
                                }
                            }
                        }
                    }
                    let _ = w
                        .write_all(format!("{tag} {}\r\n", rep.done).as_bytes())
                        .await;
                }
            });
        }
    });
    (port, log)
}

pub(crate) fn cfg(port: u16) -> ImapConfig {
    ImapConfig {
        host: "127.0.0.1".into(),
        port,
        security: ImapSecurity::Plain,
        username: "u".into(),
        password: "pw".into(),
    }
}

/// Connected source with INBOX examined.
async fn source(port: u16) -> ImapSource {
    let mut src = ImapSource::connect(&cfg(port)).await.unwrap();
    src.examine("INBOX").await.unwrap();
    src
}

fn part(number: &str, size: u32) -> PartInfo {
    PartInfo {
        part: number.into(),
        mime_type: "text/plain".into(),
        charset: None,
        encoding: None,
        size,
        filename: None,
        is_attachment: false,
        disposition: None,
    }
}

/// Lo and hi of `UID FETCH lo:hi (...)`.
fn range(cmd: &str) -> (u32, u32) {
    let set = cmd.split_whitespace().nth(2).unwrap();
    let (lo, hi) = set.split_once(':').unwrap_or((set, set));
    (lo.parse().unwrap(), hi.parse().unwrap())
}

/// imap-proto rejects this line: GreenMail-style partial section without the space before the
/// literal (imap-proto skips unknown fetch attributes, so a garbled ENVELOPE is not enough).
const BROKEN: &str = "* 3 FETCH (UID 3 FLAGS () BODY[1]<0>{4}\r\nabcd)\r\n";

fn good_header(n: u32) -> String {
    format!(
        "* {n} FETCH (UID {n} FLAGS (\\Seen) RFC822.SIZE 10 ENVELOPE (\"Mon, 03 Mar 2025 10:00:00 +0000\" \
         \"Subject {n}\" ((NIL NIL \"a\" \"x.org\")) ((NIL NIL \"a\" \"x.org\")) ((NIL NIL \"a\" \"x.org\")) \
         ((NIL NIL \"b\" \"y.org\")) NIL NIL NIL \"<m{n}@x>\") \
         BODYSTRUCTURE (\"text\" \"plain\" (\"charset\" \"utf-8\") NIL NIL \"7bit\" 10 1 NIL NIL NIL))\r\n"
    )
}

fn header_block(uid: u32) -> String {
    let hdr = "Message-ID: <fb@x.org>\r\nSubject: =?UTF-8?Q?Gr=C3=BC=C3=9Fe?=\r\n\
               From: =?UTF-8?Q?J=C3=BCrgen?= <j@x.org>\r\nTo: b@y.org\r\n\
               Date: Mon, 03 Mar 2025 10:00:00 +0000\r\n\r\n";
    format!(
        "* {uid} FETCH (UID {uid} FLAGS (\\Seen) RFC822.SIZE 99 BODY[HEADER] {{{}}}\r\n{hdr})\r\n",
        hdr.len()
    )
}

/// Headers 1..=4 where UID 3 cannot be parsed in the full fetch; `fallback_ok` decides
/// whether its header block can be read.
fn handler_with_broken_uid3(
    fallback_ok: bool,
) -> impl Fn(&str, &AtomicBool) -> Reply + Send + Sync + 'static {
    move |cmd, _| {
        if cmd.contains("ENVELOPE") {
            let (lo, hi) = range(cmd);
            let data: String = (lo..=hi.min(4))
                .map(|n| {
                    if n == 3 {
                        BROKEN.to_string()
                    } else {
                        good_header(n)
                    }
                })
                .collect();
            reply(data, "OK done")
        } else if cmd.contains("BODY.PEEK[HEADER]") {
            if fallback_ok {
                reply(header_block(3), "OK done")
            } else {
                reply(BROKEN, "OK done")
            }
        } else {
            reply("", "BAD unknown")
        }
    }
}

// ---- plain unit tests ----------------------------------------------------------------------

#[test]
fn debug_hides_password() {
    let cfg = ImapConfig {
        host: "imap.example.com".into(),
        port: 993,
        security: ImapSecurity::Tls,
        username: "me".into(),
        password: "secret".into(),
    };
    let shown = format!("{cfg:?}");
    assert!(!shown.contains("secret"));
    assert!(shown.contains("***"));
}

#[test]
fn loopback_detection() {
    for h in [
        "localhost",
        "LOCALHOST",
        "127.0.0.1",
        "::1",
        "[::1]",
        "127.1.2.3",
    ] {
        assert!(is_loopback(h), "{h}");
    }
    for h in ["example.com", "192.168.1.5", "localhost.example.com"] {
        assert!(!is_loopback(h), "{h}");
    }
}

#[test]
fn throttle_codes_are_recognised() {
    for c in ["THROTTLED", "UNAVAILABLE", "OVERQUOTA", "LIMIT", "limit"] {
        assert!(is_throttle(&format!(
            "code: None, info: Some(\"[{c}] slow down\")"
        )));
    }
    assert!(!is_throttle("info: Some(\"limit reached\")"));
    assert!(matches!(
        map_login_error(ImapError::No("[UNAVAILABLE] later".into())),
        SyncError::Throttled
    ));
    assert!(matches!(
        map_login_error(ImapError::No("invalid credentials".into())),
        SyncError::Auth
    ));
}

#[test]
fn errors_never_echo_credentials() {
    let e = map_login_error(ImapError::Validate(async_imap::error::ValidateError('\n')));
    assert!(!format!("{e}{e:?}").contains("LOGIN"));
}

#[test]
fn part_numbers_parse() {
    assert_eq!(part_path("1.2"), Some(vec![1, 2]));
    assert_eq!(part_path("x"), None);
}

#[test]
fn error_text_is_capped_at_200_chars() {
    assert_eq!(cap("é".repeat(500)).chars().count(), 200);
    assert_eq!(cap("short"), "short");
    let Fail::Err(SyncError::Protocol(t)) = map_error(ImapError::No("x".repeat(5000))) else {
        panic!("expected Protocol")
    };
    assert!(t.chars().count() <= 200, "{}", t.len());
    let SyncError::Connection(t) = conn("ä".repeat(5000)) else {
        panic!()
    };
    assert_eq!(t.chars().count(), 200);
}

#[test]
fn parse_error_discriminator() {
    let parse =
        io::Error::other("Error(Error { input: [1], code: TakeWhile1 }) during parsing of \"x\"");
    assert!(is_parse_error(&parse));
    assert!(!is_parse_error(&io::Error::other("tls handshake eof")));
    assert!(!is_parse_error(&io::Error::from(
        io::ErrorKind::ConnectionReset
    )));
    assert!(!is_parse_error(&io::Error::from_raw_os_error(10054)));
}

// ---- partial fetch ---------------------------------------------------------------------------

fn part_reply(body_len: usize) -> Reply {
    let mut data = format!("* 1 FETCH (UID 7 BODY[1]<0> {{{body_len}}}\r\n").into_bytes();
    data.extend(vec![b'a'; body_len]);
    data.extend(b")\r\n");
    reply(data, "OK done")
}

#[tokio::test]
async fn oversized_part_is_fetched_partially_and_capped() {
    let seen = Arc::new(std::sync::Mutex::new(String::new()));
    let s2 = seen.clone();
    let port = fake_server(move |cmd, _| {
        *s2.lock().unwrap() = cmd.to_string();
        part_reply(MAX_TEXT_BYTES as usize + 5)
    })
    .await;
    let mut src = source(port).await;
    let got = src
        .fetch_parts(7, &[part("1", MAX_TEXT_BYTES + 1)])
        .await
        .unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        "UID FETCH 7 (BODY.PEEK[1]<0.1048576>)"
    );
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].0, "1");
    assert_eq!(
        got[0].1.len(),
        MAX_TEXT_BYTES as usize,
        "server over-delivery is clamped"
    );
}

#[tokio::test]
async fn small_part_is_fetched_whole_without_range() {
    let seen = Arc::new(std::sync::Mutex::new(String::new()));
    let s2 = seen.clone();
    let port = fake_server(move |cmd, _| {
        *s2.lock().unwrap() = cmd.to_string();
        part_reply(10)
    })
    .await;
    let mut src = source(port).await;
    let got = src.fetch_parts(7, &[part("1", 10)]).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), "UID FETCH 7 (BODY.PEEK[1])");
    assert_eq!(got[0].1.len(), 10);
}

#[tokio::test]
async fn full_part_fetch_has_no_range_and_no_cap() {
    let seen = Arc::new(std::sync::Mutex::new(String::new()));
    let s2 = seen.clone();
    let big = MAX_TEXT_BYTES as usize + 5;
    let port = fake_server(move |cmd, _| {
        *s2.lock().unwrap() = cmd.to_string();
        let mut data = format!("* 1 FETCH (UID 7 BODY[2] {{{big}}}\r\n").into_bytes();
        data.extend(vec![b'a'; big]);
        data.extend(b")\r\n");
        reply(data, "OK done")
    })
    .await;
    let mut src = source(port).await;
    let got = src.fetch_part_full(7, "2", 10).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), "UID FETCH 7 (BODY.PEEK[2])");
    assert_eq!(got.map(|b| b.len()), Some(big));
}

/// A FETCH answer with part 2 of UID 7 (`n` bytes).
fn part_answer(n: usize) -> Vec<u8> {
    let mut data = format!("* 1 FETCH (UID 7 BODY[2] {{{n}}}\r\n").into_bytes();
    data.extend(vec![b'a'; n]);
    data.extend(b")\r\n");
    data
}

#[test]
fn part_timeout_scales_with_the_size_and_is_capped() {
    let base = Duration::from_secs(60);
    assert_eq!(part_timeout(base, 0), base);
    assert_eq!(part_timeout(base, 256 * 1024 - 1), base);
    // 25 MB base64 on the wire: about 33 MB, 127 s more
    assert_eq!(
        part_timeout(base, 33_500_000),
        base + Duration::from_secs(127)
    );
    assert_eq!(part_timeout(base, u64::MAX), Duration::from_secs(30 * 60));
}

#[tokio::test]
async fn a_slow_part_within_the_scaled_timeout_arrives() {
    // 1.2 s in ten pieces: longer than the 300 ms base, shorter than 300 ms + 4 s for 1 MiB
    let port =
        fake_server(|_, _| slow_reply(part_answer(1000), "OK done", Duration::from_millis(120)))
            .await;
    let mut src = source(port).await;
    src.base_timeout = Duration::from_millis(300);
    let got = src.fetch_part_full(7, "2", 1024 * 1024).await.unwrap();
    assert_eq!(got.map(|b| b.len()), Some(1000));
}

#[tokio::test]
async fn a_timed_out_part_is_protocol_and_the_source_reconnects() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c2 = calls.clone();
    let (port, log) = fake_server_logged(move |cmd, _| {
        if cmd.starts_with("CAPABILITY") {
            // asked once per connect; not part of the part fetches counted here
            reply("* CAPABILITY IMAP4rev1\r\n", "OK done")
        } else if c2.fetch_add(1, Ordering::SeqCst) == 0 {
            slow_reply(part_answer(1000), "OK done", Duration::from_millis(120))
        } else {
            reply(part_answer(5), "OK done")
        }
    })
    .await;
    let mut src = source(port).await;
    src.base_timeout = Duration::from_millis(300);
    let Err(SyncError::Protocol(t)) = src.fetch_part_full(7, "2", 1000).await else {
        panic!("not a protocol error")
    };
    assert_eq!(t, PART_TIMED_OUT);
    // a new session with the folder examined again: the next fetch works
    let logins = log
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c.starts_with("LOGIN"))
        .count();
    assert_eq!(logins, 2);
    let got = src.fetch_part_full(7, "2", 5).await.unwrap();
    assert_eq!(got.map(|b| b.len()), Some(5));
}

#[tokio::test]
async fn a_mail_answering_without_the_part_is_protocol() {
    let port = fake_server(|_, _| reply("* 1 FETCH (UID 7 FLAGS (\\Seen))\r\n", "OK done")).await;
    let mut src = source(port).await;
    let Err(SyncError::Protocol(t)) = src.fetch_part_full(7, "2", 10).await else {
        panic!("not a protocol error")
    };
    assert_eq!(t, PART_NOT_SENT);
}

#[tokio::test]
async fn full_part_fetch_of_a_vanished_mail_is_none() {
    let port = fake_server(|_, _| reply("", "OK done")).await;
    let mut src = source(port).await;
    assert_eq!(src.fetch_part_full(7, "2", 10).await.unwrap(), None);
    // an invalid part path is never sent
    assert_eq!(src.fetch_part_full(7, "2;x", 10).await.unwrap(), None);
}

// ---- tagged NO/BAD (C1) ----------------------------------------------------------------------

async fn all_commands_fail_with(done: &str) -> Vec<SyncError> {
    let done = done.to_string();
    let port = fake_server(move |_, _| reply("", &done)).await;
    let mut src = source(port).await;
    vec![
        src.list_folders().await.unwrap_err(),
        src.fetch_flags(1, 5).await.unwrap_err(),
        src.fetch_headers(1, 5).await.unwrap_err(),
        src.fetch_parts(1, &[part("1", 10)]).await.unwrap_err(),
    ]
}

#[tokio::test]
async fn tagged_no_with_backoff_code_is_throttled_on_list_and_all_fetches() {
    for done in [
        "NO [UNAVAILABLE] try later",
        "NO [THROTTLED] slow down",
        "BAD [LIMIT] too many",
        "NO [OVERQUOTA] full",
    ] {
        for e in all_commands_fail_with(done).await {
            assert!(matches!(e, SyncError::Throttled), "{done}: {e:?}");
        }
    }
}

#[tokio::test]
async fn plain_tagged_no_or_bad_is_protocol_error() {
    for done in ["NO mailbox busy", "BAD syntax"] {
        for e in all_commands_fail_with(done).await {
            assert!(matches!(e, SyncError::Protocol(_)), "{done}: {e:?}");
        }
    }
}

#[tokio::test]
async fn long_server_text_is_capped_in_the_error() {
    let long = format!("NO {}", "z".repeat(5000));
    for e in all_commands_fail_with(&long).await {
        let SyncError::Protocol(t) = e else {
            panic!("{e:?}")
        };
        assert!(t.chars().count() <= 200);
    }
}

// ---- unreadable responses (I1, I2) -----------------------------------------------------------

#[tokio::test]
async fn unreadable_header_is_isolated_and_read_from_its_header_block() {
    let port = fake_server(handler_with_broken_uid3(true)).await;
    let mut src = source(port).await;
    let mut h = src.fetch_headers(1, 4).await.unwrap();
    h.sort_by_key(|x| x.uid);
    let uids: Vec<u32> = h.iter().map(|x| x.uid).collect();
    assert_eq!(uids, [1, 2, 3, 4]);
    assert_eq!(h[0].subject.as_deref(), Some("Subject 1"));
    assert_eq!(h[3].subject.as_deref(), Some("Subject 4"));
    assert!(!h[0].parts.is_empty());
    let third = &h[2];
    assert_eq!(third.subject.as_deref(), Some("Grüße"));
    assert_eq!(third.from.as_ref().unwrap().name.as_deref(), Some("Jürgen"));
    assert_eq!(third.from.as_ref().unwrap().addr, "j@x.org");
    assert_eq!(third.message_id.as_deref(), Some("<fb@x.org>"));
    assert_eq!(third.date, Some(1740996000));
    assert_eq!(third.flags, ["\\Seen"]);
    assert!(third.parts.is_empty());
    // The session is usable afterwards.
    assert_eq!(src.fetch_headers(4, 4).await.unwrap().len(), 1);
}

#[tokio::test]
async fn unreadable_header_and_fallback_give_a_bare_header() {
    let port = fake_server(handler_with_broken_uid3(false)).await;
    let mut src = source(port).await;
    let mut h = src.fetch_headers(1, 4).await.unwrap();
    h.sort_by_key(|x| x.uid);
    assert_eq!(h.iter().map(|x| x.uid).collect::<Vec<_>>(), [1, 2, 3, 4]);
    assert_eq!(h[2], crate::sync::imap_map::bare_header(3));
    assert_eq!(h[1].subject.as_deref(), Some("Subject 2"));
    assert_eq!(h[3].subject.as_deref(), Some("Subject 4"));
}

const MARKER: &str = "SECRETMARKER";

#[tokio::test]
async fn non_rfc_partial_response_is_protocol_error_and_session_recovers() {
    let port = fake_server(|cmd, _| {
        if cmd.contains("FETCH 7 ") {
            // GreenMail style: no space between the origin and the literal.
            reply(
                format!(
                    "* 1 FETCH (UID 7 BODY[1]<0>{{{}}}\r\n{MARKER})\r\n",
                    MARKER.len()
                ),
                "OK done",
            )
        } else {
            reply("* 1 FETCH (UID 8 BODY[1] {5}\r\nhello)\r\n", "OK done")
        }
    })
    .await;
    let mut src = source(port).await;
    let err = src
        .fetch_parts(7, &[part("1", MAX_TEXT_BYTES + 1)])
        .await
        .unwrap_err();
    let SyncError::Protocol(text) = &err else {
        panic!("{err:?}")
    };
    assert_eq!(text, "server response not readable");
    assert!(!format!("{err}{err:?}").contains(MARKER));
    let ok = src.fetch_parts(8, &[part("1", 5)]).await.unwrap();
    assert_eq!(ok, vec![("1".to_string(), b"hello".to_vec())]);
}

#[tokio::test]
async fn failed_reconnect_after_unreadable_response_is_auth_error() {
    let port = fake_server(|cmd, reject| {
        if cmd.contains("ENVELOPE") {
            reject.store(true, Ordering::SeqCst);
            reply(BROKEN, "OK done")
        } else {
            reply("", "OK done")
        }
    })
    .await;
    let mut src = source(port).await;
    let err = src.fetch_headers(3, 3).await.unwrap_err();
    assert!(matches!(err, SyncError::Auth), "{err:?}");
}

// ---- unsolicited FETCH responses (final review C2) -------------------------------------------

#[tokio::test]
async fn interleaved_flag_update_during_header_fetch_is_ignored() {
    let port = fake_server(|cmd, _| {
        if cmd.contains("ENVELOPE") {
            let mut data = good_header(1);
            // Unsolicited flag updates, one for a UID in the range, one outside it.
            data.push_str("* 2 FETCH (UID 2 FLAGS (\\Seen))\r\n");
            data.push_str("* 40 FETCH (UID 40 FLAGS ())\r\n");
            data.push_str(&good_header(2));
            data.push_str("* 2 FETCH (UID 2 FLAGS (\\Seen \\Flagged))\r\n");
            // An envelope for a UID that was not asked for.
            data.push_str(&good_header(9));
            reply(data, "OK done")
        } else {
            reply("", "BAD unknown")
        }
    })
    .await;
    let mut src = source(port).await;
    let mut h = src.fetch_headers(1, 2).await.unwrap();
    h.sort_by_key(|x| x.uid);
    assert_eq!(h.iter().map(|x| x.uid).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(h[1].subject.as_deref(), Some("Subject 2"));
    assert_eq!(h[1].message_id.as_deref(), Some("<m2@x>"));
    assert!(!h[1].parts.is_empty());
}

#[tokio::test]
async fn header_without_structure_is_replaced_by_a_complete_one() {
    let port = fake_server(|cmd, _| {
        if cmd.contains("ENVELOPE") {
            // A split response: first only the envelope, then everything.
            let partial = "* 1 FETCH (UID 1 ENVELOPE (NIL \"Subject 1\" NIL NIL NIL NIL NIL NIL NIL \"<m1@x>\"))\r\n";
            reply(format!("{partial}{}", good_header(1)), "OK done")
        } else {
            reply("", "BAD unknown")
        }
    })
    .await;
    let mut src = source(port).await;
    let h = src.fetch_headers(1, 1).await.unwrap();
    assert_eq!(h.len(), 1);
    assert!(!h[0].parts.is_empty());
}

#[tokio::test]
async fn interleaved_fetch_responses_during_part_fetch_are_ignored() {
    let port = fake_server(|cmd, _| {
        if cmd.starts_with("UID FETCH 7 ") {
            let data = "* 3 FETCH (UID 3 FLAGS (\\Seen))\r\n\
                        * 4 FETCH (UID 8 BODY[1] {5}\r\nwrong)\r\n\
                        * 2 FETCH (UID 7 BODY[1] {5}\r\nright)\r\n";
            reply(data, "OK done")
        } else {
            reply("", "BAD unknown")
        }
    })
    .await;
    let mut src = source(port).await;
    let got = src.fetch_parts(7, &[part("1", 5)]).await.unwrap();
    assert_eq!(got, vec![("1".to_string(), b"right".to_vec())]);
}

#[tokio::test]
async fn part_fetch_with_only_foreign_responses_returns_nothing() {
    let port =
        fake_server(|_, _| reply("* 4 FETCH (UID 8 BODY[1] {5}\r\nwrong)\r\n", "OK done")).await;
    let mut src = source(port).await;
    assert!(src
        .fetch_parts(7, &[part("1", 5)])
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn flag_fetch_ignores_uids_outside_the_range() {
    let port = fake_server(|_, _| {
        reply(
            "* 1 FETCH (UID 2 FLAGS (\\Seen))\r\n* 9 FETCH (UID 90 FLAGS ())\r\n",
            "OK done",
        )
    })
    .await;
    let mut src = source(port).await;
    let flags = src.fetch_flags(1, 5).await.unwrap();
    assert_eq!(flags, vec![(2, vec!["\\Seen".to_string()])]);
}

// ---- examine failures (final review I3) ------------------------------------------------------

#[tokio::test]
async fn unreadable_examine_is_protocol_error_and_session_recovers() {
    let port = fake_server(|cmd, _| {
        if cmd.contains("ENVELOPE") {
            reply(good_header(1), "OK done")
        } else {
            reply("", "BAD unknown")
        }
    })
    .await;
    let mut src = ImapSource::connect(&cfg(port)).await.unwrap();
    let err = src.examine("Broken").await.unwrap_err();
    let SyncError::Protocol(text) = &err else {
        panic!("{err:?}")
    };
    assert_eq!(text, "server response not readable");
    src.examine("INBOX").await.unwrap();
    assert_eq!(src.fetch_headers(1, 1).await.unwrap().len(), 1);
}

#[tokio::test]
async fn rejected_examine_is_protocol_error_and_session_stays_usable() {
    let port = fake_server(|cmd, _| {
        if cmd.contains("ENVELOPE") {
            reply(good_header(1), "OK done")
        } else {
            reply("", "BAD unknown")
        }
    })
    .await;
    let mut src = source(port).await;
    let err = src.examine("Missing").await.unwrap_err();
    assert!(matches!(err, SyncError::Protocol(_)), "{err:?}");
    src.examine("INBOX").await.unwrap();
    assert_eq!(src.fetch_headers(1, 1).await.unwrap().len(), 1);
}

// ---- reconnect cap (final review minor) ------------------------------------------------------

#[tokio::test]
async fn reconnects_per_header_fetch_are_capped() {
    let commands = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c2 = commands.clone();
    // Every mail of the range is unreadable, its header block too; flag fetches work.
    let port = fake_server(move |cmd, _| {
        if cmd.contains("ENVELOPE") || cmd.contains("BODY.PEEK[HEADER]") {
            c2.fetch_add(1, Ordering::SeqCst);
            reply(BROKEN, "OK done")
        } else {
            reply("* 1 FETCH (UID 1 FLAGS (\\Seen))\r\n", "OK done")
        }
    })
    .await;
    let mut src = source(port).await;
    let err = src.fetch_headers(1, 64).await.unwrap_err();
    let SyncError::Protocol(text) = &err else {
        panic!("{err:?}")
    };
    assert_eq!(text, "server response not readable");
    // 60 reconnects allow 61 failed commands; without the cap it would be far more.
    assert_eq!(commands.load(Ordering::SeqCst), 61);
    // The session was replaced once more and is usable.
    assert_eq!(
        src.fetch_flags(1, 1).await.unwrap(),
        vec![(1, vec!["\\Seen".to_string()])]
    );
}

#[tokio::test]
async fn three_unreadable_mails_in_one_batch_are_all_isolated() {
    let broken = [50u32, 120, 180];
    let port = fake_server(move |cmd, _| {
        if cmd.contains("ENVELOPE") {
            let (lo, hi) = range(cmd);
            let data: String = (lo..=hi)
                .map(|n| {
                    if broken.contains(&n) {
                        BROKEN.to_string()
                    } else {
                        good_header(n)
                    }
                })
                .collect();
            reply(data, "OK done")
        } else if cmd.contains("BODY.PEEK[HEADER]") {
            let (uid, _) = range(cmd);
            if uid == 120 {
                reply(BROKEN, "OK done")
            } else {
                reply(header_block(uid), "OK done")
            }
        } else {
            reply("", "BAD unknown")
        }
    })
    .await;
    let mut src = source(port).await;
    let mut h = src.fetch_headers(1, 200).await.unwrap();
    h.sort_by_key(|x| x.uid);
    assert_eq!(
        h.iter().map(|x| x.uid).collect::<Vec<_>>(),
        (1..=200).collect::<Vec<_>>()
    );
    assert_eq!(h[49].message_id.as_deref(), Some("<fb@x.org>"));
    assert_eq!(h[119], crate::sync::imap_map::bare_header(120));
    assert_eq!(h[179].message_id.as_deref(), Some("<fb@x.org>"));
    assert_eq!(h[0].subject.as_deref(), Some("Subject 1"));
}

// ---- the References item (C11) -----------------------------------------------------------------

/// The range fetches (`UID FETCH lo:hi ...`) a fake server received.
fn range_fetches(log: &CommandLog) -> Vec<String> {
    log.lock()
        .unwrap()
        .iter()
        .filter(|c| c.starts_with("UID FETCH") && c.contains(':'))
        .cloned()
        .collect()
}

/// Headers `lo..=hi` as `good_header`, each with a References section when `with_refs`.
fn headers_reply(cmd: &str, with_refs: bool) -> Reply {
    let (lo, hi) = range(cmd);
    let block = "References: <r@x>\r\n\r\n";
    let data: String = (lo..=hi)
        .map(|n| {
            let h = good_header(n);
            if with_refs {
                let open = h.strip_suffix(")\r\n").unwrap();
                format!(
                    "{open} BODY[HEADER.FIELDS (REFERENCES)] {{{}}}\r\n{block})\r\n",
                    block.len()
                )
            } else {
                h
            }
        })
        .collect();
    reply(data, "OK done")
}

#[tokio::test]
async fn header_fetch_asks_for_references_and_keeps_them() {
    let (port, log) = fake_server_logged(|cmd, _| {
        if cmd.contains("ENVELOPE") {
            headers_reply(cmd, true)
        } else {
            reply("", "BAD unknown")
        }
    })
    .await;
    let mut src = source(port).await;
    let h = src.fetch_headers(1, 2).await.unwrap();
    assert_eq!(h.len(), 2);
    assert_eq!(h[0].references.as_deref(), Some("<r@x>"));
    assert_eq!(h[0].subject.as_deref(), Some("Subject 1"));
    assert!(!h[0].parts.is_empty());
    assert_eq!(
        range_fetches(&log),
        [format!("UID FETCH 1:2 ({HEADER_ITEMS})")]
    );
}

#[tokio::test]
async fn a_server_that_refuses_the_references_item_still_delivers_headers() {
    let (port, log) = fake_server_logged(|cmd, _| {
        if cmd.contains("HEADER.FIELDS") {
            reply("", "BAD unknown fetch attribute")
        } else if cmd.contains("ENVELOPE") {
            headers_reply(cmd, false)
        } else {
            reply("", "BAD unknown")
        }
    })
    .await;
    let mut src = source(port).await;
    let mut h = src.fetch_headers(1, 2).await.unwrap();
    h.sort_by_key(|x| x.uid);
    assert_eq!(h.iter().map(|x| x.uid).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(h[1].subject.as_deref(), Some("Subject 2"));
    assert!(h.iter().all(|x| x.references.is_none()));
    assert_eq!(
        range_fetches(&log),
        [
            format!("UID FETCH 1:2 ({HEADER_ITEMS})"),
            format!("UID FETCH 1:2 ({HEADER_ITEMS_BASIC})"),
        ]
    );
    // the rest of the connection asks for the old item list at once
    log.lock().unwrap().clear();
    assert_eq!(src.fetch_headers(3, 3).await.unwrap().len(), 1);
    assert_eq!(
        range_fetches(&log),
        [format!("UID FETCH 3:3 ({HEADER_ITEMS_BASIC})")]
    );
}

#[tokio::test]
async fn a_refusal_of_both_item_lists_fails_and_keeps_the_references_item() {
    let (port, log) = fake_server_logged(|_, _| reply("", "NO mailbox busy")).await;
    let mut src = source(port).await;
    let err = src.fetch_headers(1, 2).await.unwrap_err();
    assert!(matches!(err, SyncError::Protocol(_)), "{err:?}");
    assert_eq!(range_fetches(&log).len(), 2);
    // the refusal was not about the item: the next call asks for it again
    log.lock().unwrap().clear();
    src.fetch_headers(1, 2).await.unwrap_err();
    assert_eq!(
        range_fetches(&log)[0],
        format!("UID FETCH 1:2 ({HEADER_ITEMS})")
    );
}

#[tokio::test]
async fn a_throttled_header_fetch_is_not_retried_without_references() {
    let (port, log) = fake_server_logged(|_, _| reply("", "NO [THROTTLED] slow down")).await;
    let mut src = source(port).await;
    let err = src.fetch_headers(1, 2).await.unwrap_err();
    assert!(matches!(err, SyncError::Throttled), "{err:?}");
    assert_eq!(
        range_fetches(&log),
        [format!("UID FETCH 1:2 ({HEADER_ITEMS})")]
    );
}

// ---- Gmail detection -------------------------------------------------------------------------

/// A server answering CAPABILITY with `caps` and LIST with Gmail's folders.
async fn gmail_like_server(caps: &'static str) -> u16 {
    fake_server(move |cmd, _| {
        if cmd.starts_with("CAPABILITY") {
            reply(format!("* CAPABILITY IMAP4rev1 {caps}\r\n"), "OK done")
        } else if cmd.starts_with("LIST") {
            reply(
                concat!(
                    "* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n",
                    "* LIST (\\HasNoChildren \\Important) \"/\" \"[Gmail]/Wichtig\"\r\n",
                    "* LIST (\\HasNoChildren \\Flagged) \"/\" \"[Gmail]/Markiert\"\r\n",
                    "* LIST (\\All \\HasNoChildren) \"/\" \"[Gmail]/Alle Nachrichten\"\r\n",
                ),
                "OK done",
            )
        } else {
            reply("", "OK done")
        }
    })
    .await
}

#[tokio::test]
async fn the_gm_ext_capability_marks_the_server_as_gmail() {
    let port = gmail_like_server("X-GM-EXT-1 UIDPLUS").await;
    let mut src = ImapSource::connect(&cfg(port)).await.unwrap();
    let folders = src.list_folders().await.unwrap();
    let skipped: Vec<_> = folders
        .iter()
        .filter(|f| f.skip_sync)
        .map(|f| f.path.as_str())
        .collect();
    assert_eq!(skipped, ["[Gmail]/Wichtig", "[Gmail]/Markiert"]);
    let all = folders.iter().find(|f| f.sync_last).unwrap();
    assert_eq!(
        (all.path.as_str(), all.role),
        (
            "[Gmail]/Alle Nachrichten",
            Some(crate::db::folders::FolderRole::Archive)
        )
    );
}

#[tokio::test]
async fn without_the_capability_or_gmail_host_nothing_is_skipped() {
    let port = gmail_like_server("UIDPLUS").await;
    let mut src = ImapSource::connect(&cfg(port)).await.unwrap();
    let folders = src.list_folders().await.unwrap();
    assert!(folders.iter().all(|f| !f.skip_sync && !f.sync_last));
    assert!(folders
        .iter()
        .all(|f| f.role.is_none() == (f.path != "INBOX")));
}

// ---- connection test overview ------------------------------------------------------------------

#[tokio::test]
async fn overview_counts_selectable_folders_and_inbox_messages_with_one_status() {
    let (port, log) = fake_server_logged(|cmd, _| {
        if cmd.starts_with("LIST") {
            reply(
                concat!(
                    "* LIST (\\HasNoChildren) \"/\" \"INBOX\"\r\n",
                    "* LIST (\\HasNoChildren) \"/\" \"Sent\"\r\n",
                    "* LIST (\\Noselect \\HasChildren) \"/\" \"[Archive]\"\r\n",
                ),
                "OK done",
            )
        } else if cmd.starts_with("STATUS") {
            reply("* STATUS INBOX (MESSAGES 1840)\r\n", "OK done")
        } else {
            reply("", "OK done")
        }
    })
    .await;
    let mut src = ImapSource::connect(&cfg(port)).await.unwrap();
    let o = src.overview().await.unwrap();
    assert_eq!(
        o,
        ImapOverview {
            folders: 2,
            inbox_messages: 1840
        }
    );
    let statuses = log
        .lock()
        .unwrap()
        .iter()
        .filter(|c| c.starts_with("STATUS"))
        .count();
    assert_eq!(statuses, 1);
}

#[tokio::test]
async fn overview_fails_when_the_status_is_refused() {
    let port = fake_server(|cmd, _| {
        if cmd.starts_with("STATUS") {
            reply("", "NO no such mailbox")
        } else {
            reply("", "OK done")
        }
    })
    .await;
    let mut src = ImapSource::connect(&cfg(port)).await.unwrap();
    assert!(matches!(src.overview().await, Err(SyncError::Protocol(_))));
}
