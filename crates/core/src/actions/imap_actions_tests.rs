//! Unit tests of the IMAP write client against the fake server of `sync/imap_tests.rs`.

use std::sync::atomic::AtomicBool;

use super::*;
use crate::sync::imap_map::decode_mutf7;
use crate::sync::imap_source::tests::{
    cfg, fake_server_logged, reply, slow_reply, CommandLog, Reply,
};

const CAPS_ALL: &str = "* CAPABILITY IMAP4rev1 MOVE UIDPLUS\r\n";
const CAPS_UIDPLUS: &str = "* CAPABILITY IMAP4rev1 UIDPLUS\r\n";
const CAPS_NONE: &str = "* CAPABILITY IMAP4rev1\r\n";
/// UIDVALIDITY the fake server reports for every folder.
const V: u32 = 1;

/// Answers CAPABILITY with `caps`, `UID FETCH <uid> (UID)` with a hit for the UIDs in
/// `present`, and everything else through `rest`.
fn server(
    caps: &'static str,
    present: &'static [u32],
    rest: impl Fn(&str) -> Reply + Send + Sync + 'static,
) -> impl Fn(&str, &AtomicBool) -> Reply + Send + Sync + 'static {
    move |cmd, _| {
        if cmd == "CAPABILITY" {
            reply(caps, "OK done")
        } else if let Some(uid) = cmd
            .strip_prefix("UID FETCH ")
            .and_then(|r| r.strip_suffix(" (UID)"))
        {
            let uid: u32 = uid.parse().unwrap();
            if present.contains(&uid) {
                reply(format!("* 1 FETCH (UID {uid})\r\n"), "OK done")
            } else {
                reply("", "OK done")
            }
        } else {
            rest(cmd)
        }
    }
}

async fn client(
    handler: impl Fn(&str, &AtomicBool) -> Reply + Send + Sync + 'static,
) -> (ImapActionClient, CommandLog) {
    let (port, log) = fake_server_logged(handler).await;
    (connect_actions(&cfg(port)).await.unwrap(), log)
}

/// The commands after LOGIN and CAPABILITY.
fn after_caps(log: &CommandLog) -> Vec<String> {
    let log = log.lock().unwrap();
    let i = log.iter().position(|c| c == "CAPABILITY").unwrap();
    log[i + 1..].to_vec()
}

// ---- capabilities --------------------------------------------------------------------------

#[tokio::test]
async fn capabilities_are_read_after_login() {
    let (mut c, _) = client(server(
        "* CAPABILITY IMAP4rev1 move UIDPLUS X-GM-EXT-1 AUTH=PLAIN\r\n",
        &[],
        |_| reply("", "BAD unknown"),
    ))
    .await;
    let caps = c.capabilities().await.unwrap();
    assert_eq!(
        caps,
        Caps {
            moves: true,
            uidplus: true,
            gmail: true
        }
    );
    let (mut c, _) = client(server(CAPS_NONE, &[], |_| reply("", "BAD unknown"))).await;
    assert_eq!(c.capabilities().await.unwrap(), Caps::default());
}

// ---- move ----------------------------------------------------------------------------------

#[tokio::test]
async fn move_uses_uid_move_and_parses_untagged_copyuid() {
    let (mut c, log) = client(server(CAPS_ALL, &[7], |cmd| {
        if cmd == "UID MOVE 7 \"Archive\"" {
            reply("* OK [COPYUID 5 7 42] moved\r\n* 1 EXPUNGE\r\n", "OK done")
        } else {
            reply("", "BAD unknown")
        }
    }))
    .await;
    assert_eq!(
        c.move_uid("INBOX", V, 7, "Archive").await.unwrap(),
        Some((5, 42))
    );
    assert_eq!(
        after_caps(&log),
        [
            "SELECT \"INBOX\"",
            "UID FETCH 7 (UID)",
            "UID MOVE 7 \"Archive\""
        ]
    );
}

#[tokio::test]
async fn move_reads_copyuid_from_the_tagged_ok_and_maps_ranges() {
    let (mut c, _) = client(server(CAPS_ALL, &[7], |cmd| {
        if cmd.starts_with("UID MOVE") {
            reply("* 1 EXPUNGE\r\n", "OK [COPYUID 5 3:4,7 40:42] moved")
        } else {
            reply("", "BAD unknown")
        }
    }))
    .await;
    assert_eq!(
        c.move_uid("INBOX", V, 7, "Archive").await.unwrap(),
        Some((5, 42))
    );
}

#[tokio::test]
async fn move_without_copyuid_gives_no_new_uid() {
    let (mut c, _) = client(server(CAPS_ALL, &[7], |cmd| {
        if cmd.starts_with("UID MOVE") {
            reply("* 1 EXPUNGE\r\n", "OK moved")
        } else {
            reply("", "BAD unknown")
        }
    }))
    .await;
    assert_eq!(c.move_uid("INBOX", V, 7, "Archive").await.unwrap(), None);
}

#[tokio::test]
async fn move_falls_back_to_copy_store_uid_expunge_with_uidplus() {
    let (mut c, log) = client(server(CAPS_UIDPLUS, &[7], |cmd| match cmd {
        "UID COPY 7 \"Archive\"" => reply("", "OK [COPYUID 5 7 42] copied"),
        "UID STORE 7 +FLAGS.SILENT (\\Deleted)" => reply("", "OK stored"),
        "UID EXPUNGE 7" => reply("* 1 EXPUNGE\r\n", "OK expunged"),
        _ => reply("", "BAD unknown"),
    }))
    .await;
    assert_eq!(
        c.move_uid("INBOX", V, 7, "Archive").await.unwrap(),
        Some((5, 42))
    );
    assert_eq!(
        after_caps(&log),
        [
            "SELECT \"INBOX\"",
            "UID FETCH 7 (UID)",
            "UID COPY 7 \"Archive\"",
            "UID STORE 7 +FLAGS.SILENT (\\Deleted)",
            "UID EXPUNGE 7"
        ]
    );
}

#[tokio::test]
async fn without_move_and_uidplus_nothing_is_sent_after_capability() {
    let (mut c, log) = client(server(CAPS_NONE, &[7], |_| reply("", "OK done"))).await;
    assert!(matches!(
        c.move_uid("INBOX", V, 7, "Archive").await,
        Err(ActionError::NotSupported("move"))
    ));
    assert!(matches!(
        c.remove_uid("INBOX", V, 7).await,
        Err(ActionError::NotSupported(_))
    ));
    assert!(after_caps(&log).is_empty(), "{:?}", after_caps(&log));
}

#[tokio::test]
async fn non_ascii_folder_names_are_sent_in_modified_utf7() {
    let (mut c, log) = client(server(CAPS_ALL, &[7], |_| reply("", "OK moved"))).await;
    c.move_uid("Entwürfe", V, 7, "Ä & B").await.unwrap();
    let log = after_caps(&log);
    assert_eq!(log[0], "SELECT \"Entw&APw-rfe\"");
    assert_eq!(log[2], "UID MOVE 7 \"&AMQ- &- B\"");
}

// ---- missing UID ---------------------------------------------------------------------------

#[tokio::test]
async fn missing_uid_is_gone_and_nothing_is_changed() {
    let (mut c, log) = client(server(CAPS_ALL, &[], |_| reply("", "OK done"))).await;
    assert!(!c.exists("INBOX", V, 7).await.unwrap());
    assert!(matches!(
        c.move_uid("INBOX", V, 7, "Archive").await,
        Err(ActionError::Gone)
    ));
    assert!(matches!(
        c.set_flags("INBOX", V, 7, &["\\Seen"], &[]).await,
        Err(ActionError::Gone)
    ));
    assert!(matches!(
        c.remove_uid("INBOX", V, 7).await,
        Err(ActionError::Gone)
    ));
    let changing: Vec<String> = after_caps(&log)
        .into_iter()
        .filter(|c| {
            !c.starts_with("SELECT") && !c.starts_with("EXAMINE") && !c.starts_with("UID FETCH")
        })
        .collect();
    assert!(changing.is_empty(), "{changing:?}");
}

#[tokio::test]
async fn existing_uid_exists() {
    let (mut c, _) = client(server(CAPS_ALL, &[7], |_| reply("", "OK done"))).await;
    assert!(c.exists("INBOX", V, 7).await.unwrap());
}

// ---- flags and remove ----------------------------------------------------------------------

#[tokio::test]
async fn set_flags_adds_and_removes_silently() {
    let (mut c, log) = client(server(CAPS_NONE, &[7], |cmd| {
        if cmd.starts_with("UID STORE") {
            reply("", "OK stored")
        } else {
            reply("", "BAD unknown")
        }
    }))
    .await;
    c.set_flags("INBOX", V, 7, &["\\Seen", "$Label1"], &["\\Flagged"])
        .await
        .unwrap();
    let log = after_caps(&log);
    assert!(log.contains(&"UID STORE 7 +FLAGS.SILENT (\\Seen $Label1)".to_string()));
    assert!(log.contains(&"UID STORE 7 -FLAGS.SILENT (\\Flagged)".to_string()));
}

#[tokio::test]
async fn invalid_flags_are_refused_before_anything_is_sent() {
    let (mut c, log) = client(server(CAPS_ALL, &[7], |_| reply("", "OK done"))).await;
    for bad in ["\\Seen) (x", "a b", "", "\\", "x\r\ny", "\"q\""] {
        assert!(
            matches!(
                c.set_flags("INBOX", V, 7, &[bad], &[]).await,
                Err(ActionError::Core(crate::Error::Invalid(_)))
            ),
            "{bad:?}"
        );
        assert!(matches!(
            c.append("Drafts", &[bad], b"x").await,
            Err(ActionError::Core(crate::Error::Invalid(_)))
        ));
    }
    assert!(after_caps(&log).is_empty(), "{:?}", after_caps(&log));
}

#[tokio::test]
async fn remove_uid_sets_deleted_and_expunges_only_that_uid() {
    let (mut c, log) = client(server(CAPS_UIDPLUS, &[7], |cmd| {
        if cmd.starts_with("UID STORE") || cmd.starts_with("UID EXPUNGE") {
            reply("", "OK done")
        } else {
            reply("", "BAD unknown")
        }
    }))
    .await;
    c.remove_uid("Drafts", V, 7).await.unwrap();
    assert_eq!(
        after_caps(&log),
        [
            "SELECT \"Drafts\"",
            "UID FETCH 7 (UID)",
            "UID STORE 7 +FLAGS.SILENT (\\Deleted)",
            "UID EXPUNGE 7"
        ]
    );
}

// ---- append --------------------------------------------------------------------------------

#[tokio::test]
async fn append_sends_the_literal_and_returns_appenduid() {
    let (mut c, log) = client(server(CAPS_UIDPLUS, &[], |cmd| {
        if cmd.starts_with("APPEND") {
            reply("", "OK [APPENDUID 9 13] appended")
        } else {
            reply("", "BAD unknown")
        }
    }))
    .await;
    let msg = b"Subject: x\r\n\r\nHallo\r\n";
    let uid = c
        .append("Drafts", &["\\Draft", "\\Seen"], msg)
        .await
        .unwrap();
    assert_eq!(uid, Some((9, 13)));
    let log = after_caps(&log);
    assert_eq!(log.len(), 1, "no SELECT for APPEND: {log:?}");
    assert_eq!(
        log[0],
        format!(
            "APPEND \"Drafts\" (\\Draft \\Seen) {{{}}}\r\n{}",
            msg.len(),
            String::from_utf8_lossy(msg)
        )
    );
}

#[tokio::test]
async fn append_without_appenduid_returns_none() {
    let (mut c, log) = client(server(CAPS_NONE, &[], |cmd| {
        if cmd.starts_with("APPEND") {
            reply("", "OK appended")
        } else {
            reply("", "BAD unknown")
        }
    }))
    .await;
    assert_eq!(c.append("Sent", &[], b"x").await.unwrap(), None);
    assert!(after_caps(&log)[0].starts_with("APPEND \"Sent\" {1}\r\n"));
}

// ---- rejections and errors -----------------------------------------------------------------

#[tokio::test]
async fn tagged_no_is_rejected_with_capped_server_text() {
    let long = format!("NO {}", "z".repeat(5000));
    let (mut c, _) = client(server(CAPS_ALL, &[7], move |cmd| {
        if cmd.starts_with("UID MOVE") {
            reply("", "NO [CANNOT] target is full")
        } else if cmd.starts_with("APPEND") {
            reply("", &long)
        } else {
            reply("", "BAD unknown")
        }
    }))
    .await;
    let Err(ActionError::Rejected(t)) = c.move_uid("INBOX", V, 7, "Archive").await else {
        panic!("expected Rejected")
    };
    assert!(t.contains("target is full"), "{t}");
    let Err(ActionError::Rejected(t)) = c.append("Drafts", &[], b"x").await else {
        panic!("expected Rejected")
    };
    assert!(t.chars().count() <= 200, "{}", t.chars().count());
    // A rejected SELECT, and the session stays usable.
    assert!(matches!(
        c.exists("Missing", V, 7).await,
        Err(ActionError::Rejected(_))
    ));
    assert!(c.exists("INBOX", V, 7).await.unwrap());
}

#[tokio::test]
async fn append_rejected_before_the_literal_is_rejected() {
    // The server refuses the APPEND instead of sending the continuation.
    let port = {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
            let (sock, _) = listener.accept().await.unwrap();
            let (r, mut w) = sock.into_split();
            let mut lines = BufReader::new(r).lines();
            w.write_all(b"* OK ready\r\n").await.unwrap();
            while let Ok(Some(line)) = lines.next_line().await {
                let (tag, cmd) = line.split_once(' ').unwrap();
                let out = if cmd == "CAPABILITY" {
                    format!("{CAPS_ALL}{tag} OK done\r\n")
                } else if cmd.starts_with("APPEND") {
                    format!("{tag} NO [TRYCREATE] no such mailbox\r\n")
                } else {
                    format!("{tag} OK done\r\n")
                };
                w.write_all(out.as_bytes()).await.unwrap();
            }
        });
        port
    };
    let mut c = connect_actions(&cfg(port)).await.unwrap();
    assert!(matches!(
        c.append("Nope", &[], b"x").await,
        Err(ActionError::Rejected(_))
    ));
}

#[tokio::test]
async fn failed_login_is_auth_and_no_server_is_connection() {
    let (port, _) = fake_server_logged(server(CAPS_ALL, &[], |_| reply("", "OK"))).await;
    let mut bad = cfg(port);
    bad.username = "bad".into();
    let err = connect_actions(&bad).await.err().unwrap();
    assert!(matches!(err, ActionError::Auth), "{err:?}");
    assert!(!format!("{err}{err:?}").contains("pw"));

    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let free_port = free.local_addr().unwrap().port();
    drop(free);
    let err = connect_actions(&cfg(free_port)).await.err().unwrap();
    assert!(matches!(err, ActionError::Connection(_)), "{err:?}");
}

#[test]
fn sync_errors_map_to_action_errors() {
    use crate::sync::SyncError;
    assert!(matches!(
        ActionError::from(SyncError::Auth),
        ActionError::Auth
    ));
    assert!(matches!(
        ActionError::from(SyncError::Throttled),
        ActionError::Connection(_)
    ));
    assert!(matches!(
        ActionError::from(SyncError::Protocol("x".into())),
        ActionError::Rejected(_)
    ));
}

// ---- search by Message-ID ------------------------------------------------------------------

#[tokio::test]
async fn search_message_id_returns_every_matching_uid_sorted() {
    let (mut c, log) = client(server(CAPS_ALL, &[], |cmd| {
        if cmd.contains("<hit@x>") {
            reply("* SEARCH 4 9 2\r\n* SEARCH 9 11\r\n", "OK done")
        } else if cmd.starts_with("UID SEARCH") {
            reply("* SEARCH\r\n", "OK done")
        } else {
            reply("", "BAD unknown")
        }
    }))
    .await;
    assert_eq!(
        c.search_message_id("INBOX", V, "<hit@x>").await.unwrap(),
        vec![2, 4, 9, 11]
    );
    assert_eq!(
        c.search_message_id("INBOX", V, "<a\"b\\c@x>")
            .await
            .unwrap(),
        Vec::<u32>::new()
    );
    let log = after_caps(&log);
    assert!(log.contains(&"UID SEARCH HEADER Message-ID \"<hit@x>\"".to_string()));
    assert!(log.contains(&"UID SEARCH HEADER Message-ID \"<a\\\"b\\\\c@x>\"".to_string()));
}

#[tokio::test]
async fn search_message_id_refuses_line_breaks_and_non_ascii() {
    let (mut c, log) = client(server(CAPS_ALL, &[], |_| reply("", "OK done"))).await;
    for bad in ["<a@x>\r\nA1 DELETE INBOX", "<ä@x>", ""] {
        assert!(
            matches!(
                c.search_message_id("INBOX", V, bad).await,
                Err(ActionError::Core(crate::Error::Invalid(_)))
            ),
            "{bad:?}"
        );
    }
    assert!(after_caps(&log).is_empty(), "{:?}", after_caps(&log));
}

// ---- fix round 1: uidvalidity, partial move, examine, poisoning, logout --------------------

#[tokio::test]
async fn uidvalidity_mismatch_stops_after_select_or_examine() {
    let (mut c, log) = client(server(CAPS_UIDPLUS, &[7], |_| reply("", "OK done"))).await;
    let other = V + 1;
    assert!(matches!(
        c.move_uid("INBOX", other, 7, "Archive").await,
        Err(ActionError::UidValidityChanged)
    ));
    assert!(matches!(
        c.set_flags("INBOX", other, 7, &["\\Seen"], &[]).await,
        Err(ActionError::UidValidityChanged)
    ));
    assert!(matches!(
        c.remove_uid("INBOX", other, 7).await,
        Err(ActionError::UidValidityChanged)
    ));
    assert!(matches!(
        c.exists("INBOX", other, 7).await,
        Err(ActionError::UidValidityChanged)
    ));
    assert!(matches!(
        c.search_message_id("INBOX", other, "<a@x>").await,
        Err(ActionError::UidValidityChanged)
    ));
    assert_eq!(
        after_caps(&log),
        [
            "SELECT \"INBOX\"",
            "SELECT \"INBOX\"",
            "SELECT \"INBOX\"",
            "EXAMINE \"INBOX\"",
            "EXAMINE \"INBOX\""
        ]
    );
}

#[tokio::test]
async fn exists_and_search_only_examine() {
    let (mut c, log) = client(server(CAPS_ALL, &[7], |cmd| {
        if cmd.starts_with("UID SEARCH") {
            reply("* SEARCH 7\r\n", "OK done")
        } else {
            reply("", "BAD unknown")
        }
    }))
    .await;
    assert!(c.exists("INBOX", V, 7).await.unwrap());
    assert_eq!(
        c.search_message_id("INBOX", V, "<a@x>").await.unwrap(),
        vec![7]
    );
    assert!(after_caps(&log).iter().all(|c| !c.starts_with("SELECT")));
    assert!(after_caps(&log)[0].starts_with("EXAMINE"));
}

#[tokio::test]
async fn fallback_move_with_failed_store_is_partial() {
    let (mut c, log) = client(server(CAPS_UIDPLUS, &[7], |cmd| {
        if cmd.starts_with("UID COPY") {
            reply("", "OK [COPYUID 5 7 42] copied")
        } else if cmd.starts_with("UID STORE") {
            reply("", "NO cannot store")
        } else {
            reply("", "OK done")
        }
    }))
    .await;
    assert!(matches!(
        c.move_uid("INBOX", V, 7, "Archive").await,
        Err(ActionError::Partial(_))
    ));
    assert!(!after_caps(&log)
        .iter()
        .any(|c| c.starts_with("UID EXPUNGE")));
}

#[tokio::test]
async fn fallback_move_with_failed_expunge_is_partial() {
    let (mut c, _) = client(server(CAPS_UIDPLUS, &[7], |cmd| {
        if cmd.starts_with("UID EXPUNGE") {
            reply("", "NO cannot expunge")
        } else {
            reply("", "OK done")
        }
    }))
    .await;
    assert!(matches!(
        c.move_uid("INBOX", V, 7, "Archive").await,
        Err(ActionError::Partial(_))
    ));
}

#[tokio::test]
async fn connection_error_poisons_the_client() {
    let (mut c, log) = client(|cmd: &str, _: &AtomicBool| {
        if cmd == "CAPABILITY" {
            reply(CAPS_ALL, "OK done")
        } else if cmd.starts_with("UID FETCH 9 ") {
            // imap-proto cannot parse this answer.
            reply(
                "* 3 FETCH (UID 9 FLAGS () BODY[1]<0>{4}\r\nabcd)\r\n",
                "OK done",
            )
        } else {
            reply("", "OK done")
        }
    })
    .await;
    assert!(matches!(
        c.exists("INBOX", V, 9).await,
        Err(ActionError::Connection(_))
    ));
    let sent = after_caps(&log).len();
    for r in [
        c.exists("INBOX", V, 7).await.map(|_| ()),
        c.move_uid("INBOX", V, 7, "Archive").await.map(|_| ()),
        c.append("Drafts", &[], b"x").await.map(|_| ()),
        c.capabilities().await.map(|_| ()),
    ] {
        let Err(ActionError::Connection(t)) = r else {
            panic!("expected Connection: {r:?}")
        };
        assert_eq!(t, "session closed");
    }
    c.logout().await;
    assert_eq!(after_caps(&log).len(), sent, "{:?}", after_caps(&log));
}

#[tokio::test]
async fn logout_sends_logout() {
    let (mut c, log) = client(server(CAPS_ALL, &[], |_| reply("", "OK done"))).await;
    c.logout().await;
    assert_eq!(after_caps(&log), ["LOGOUT"]);
}

// ---- fetch_part ----------------------------------------------------------------------------

#[tokio::test]
async fn fetch_part_examines_and_peeks_the_part() {
    let (mut c, log) = client(server(CAPS_ALL, &[7], |cmd| {
        if cmd.starts_with("UID FETCH 7 (BODY.PEEK[2]") {
            reply("* 1 FETCH (UID 7 BODY[2]<0> {5}\r\nhello)\r\n", "OK done")
        } else {
            reply("", "BAD unknown")
        }
    }))
    .await;
    assert_eq!(
        c.fetch_part("INBOX", V, 7, "2", 5, 100).await.unwrap(),
        b"hello"
    );
    assert_eq!(
        after_caps(&log),
        [
            "EXAMINE \"INBOX\"",
            "UID FETCH 7 (UID)",
            "UID FETCH 7 (BODY.PEEK[2])"
        ]
    );
    assert!(after_caps(&log).iter().all(|c| !c.starts_with("SELECT")));
}

fn slow_part_server() -> impl Fn(&str, &AtomicBool) -> Reply + Send + Sync + 'static {
    server(CAPS_ALL, &[7], |cmd| {
        if cmd.starts_with("UID FETCH 7 (BODY.PEEK[2]") {
            let mut data = b"* 1 FETCH (UID 7 BODY[2] {1000}\r\n".to_vec();
            data.extend(vec![b'a'; 1000]);
            data.extend(b")\r\n");
            // 1.2 s in ten pieces
            slow_reply(data, "OK done", Duration::from_millis(120))
        } else {
            reply("", "OK done")
        }
    })
}

#[tokio::test]
async fn a_slow_part_within_the_scaled_timeout_arrives() {
    let (mut c, _) = client(slow_part_server()).await;
    c.base_timeout = Duration::from_millis(300);
    c.read_timeout = c.base_timeout;
    // 1 MiB announced: 300 ms + 4 s
    let got = c
        .fetch_part("INBOX", V, 7, "2", 1024 * 1024, 2000)
        .await
        .unwrap();
    assert_eq!(got.len(), 1000);
    // the next command runs with the base timeout again
    assert_eq!(c.read_timeout, c.base_timeout);
}

#[tokio::test]
async fn a_slow_part_beyond_the_scaled_timeout_is_a_connection_error() {
    let (mut c, _) = client(slow_part_server()).await;
    c.base_timeout = Duration::from_millis(300);
    c.read_timeout = c.base_timeout;
    assert!(matches!(
        c.fetch_part("INBOX", V, 7, "2", 1000, 2000).await,
        Err(ActionError::Connection(_))
    ));
}

#[tokio::test]
async fn fetch_part_maps_a_missing_uid_to_gone_without_fetching_the_part() {
    let (mut c, log) = client(server(CAPS_ALL, &[], |_| reply("", "OK done"))).await;
    assert!(matches!(
        c.fetch_part("INBOX", V, 7, "2", 5, 100).await,
        Err(ActionError::Gone)
    ));
    assert_eq!(after_caps(&log), ["EXAMINE \"INBOX\"", "UID FETCH 7 (UID)"]);
}

#[tokio::test]
async fn fetch_part_refuses_more_than_max_bytes_and_a_missing_part() {
    let (mut c, _) = client(server(CAPS_ALL, &[7], |cmd| {
        if cmd.starts_with("UID FETCH 7 (BODY.PEEK[2]") {
            reply("* 1 FETCH (UID 7 BODY[2]<0> {5}\r\nhello)\r\n", "OK done")
        } else {
            reply("", "OK done")
        }
    }))
    .await;
    let Err(ActionError::Rejected(t)) = c.fetch_part("INBOX", V, 7, "2", 5, 4).await else {
        panic!("expected Rejected")
    };
    assert_eq!(t, TOO_LARGE);
    // the server sends no data for part 3
    assert!(matches!(
        c.fetch_part("INBOX", V, 7, "3", 5, 100).await,
        Err(ActionError::Rejected(_))
    ));
}

#[tokio::test]
async fn fetch_part_refuses_a_part_that_is_not_a_part_number() {
    let (mut c, log) = client(server(CAPS_ALL, &[7], |_| reply("", "OK done"))).await;
    for bad in ["2]<0.1>) UID STORE 7 +FLAGS (\\Deleted", "", "1.a", "TEXT"] {
        assert!(
            matches!(
                c.fetch_part("INBOX", V, 7, bad, 5, 100).await,
                Err(ActionError::Core(crate::Error::Invalid(_)))
            ),
            "{bad:?}"
        );
    }
    assert!(after_caps(&log).is_empty(), "{:?}", after_caps(&log));
}

#[tokio::test]
async fn fetch_part_checks_the_uidvalidity() {
    let (mut c, log) = client(server(CAPS_ALL, &[7], |_| reply("", "OK done"))).await;
    assert!(matches!(
        c.fetch_part("INBOX", V + 1, 7, "2", 5, 100).await,
        Err(ActionError::UidValidityChanged)
    ));
    assert_eq!(after_caps(&log), ["EXAMINE \"INBOX\""]);
}

// ---- helpers -------------------------------------------------------------------------------

#[test]
fn mutf7_encoding_round_trips() {
    for s in [
        "INBOX",
        "Entwürfe",
        "A & B",
        "äöü",
        "日本語",
        "a~b",
        "&&",
        "Gesendete Objekte",
    ] {
        assert_eq!(decode_mutf7(&encode_mutf7(s)), s, "{s}");
    }
    assert_eq!(encode_mutf7("Entwürfe"), "Entw&APw-rfe");
    assert_eq!(encode_mutf7("A & B"), "A &- B");
    assert_eq!(encode_mutf7("日本語"), "&ZeVnLIqe-");
}

#[test]
// A descending range is exactly what a server sends; clippy flags the literal as empty.
#[allow(clippy::reversed_empty_ranges)]
fn copied_uid_handles_descending_ranges() {
    use async_imap::imap_proto::rfc4315::UidSetMember::{Uid, UidRange};
    // [COPYUID 7 12:10 44:42]
    let src = [UidRange(12..=10)];
    let dst = [UidRange(44..=42)];
    assert_eq!(copied_uid(&src, &dst, 12), Some(44));
    assert_eq!(copied_uid(&src, &dst, 10), Some(42));
    // [COPYUID 7 10:12 42:44]
    let src = [UidRange(10..=12)];
    let dst = [UidRange(42..=44)];
    assert_eq!(copied_uid(&src, &dst, 11), Some(43));
    // [COPYUID 7 5,9:8 20,31:30]
    let src = [Uid(5), UidRange(9..=8)];
    let dst = [Uid(20), UidRange(31..=30)];
    assert_eq!(copied_uid(&src, &dst, 8), Some(30));
    assert_eq!(copied_uid(&src, &dst, 9), Some(31));
    // [COPYUID 7 1:3 10:11]: different lengths
    let src = [UidRange(1..=3)];
    let dst = [UidRange(10..=11)];
    assert_eq!(copied_uid(&src, &dst, 2), None);
    // a source UID that does not occur
    assert_eq!(copied_uid(&src, &[UidRange(10..=12)], 4), None);
}

#[test]
fn copied_uid_caps_the_size_of_the_sets() {
    use async_imap::imap_proto::rfc4315::UidSetMember::UidRange;
    // the whole UID space is never expanded
    let all = [UidRange(1..=u32::MAX)];
    assert_eq!(copied_uid(&all, &all, 1), None);
    // exactly 10 000 UIDs are accepted
    let src = [UidRange(1..=10_000)];
    let dst = [UidRange(20_001..=30_000)];
    assert_eq!(copied_uid(&src, &dst, 10_000), Some(30_000));
    // 10 001 are not
    let src = [UidRange(1..=10_001)];
    let dst = [UidRange(20_001..=30_001)];
    assert_eq!(copied_uid(&src, &dst, 1), None);
}
