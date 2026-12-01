//! IMAP client for write actions: one connection per action, folders opened read-write
//! (SELECT), APPEND / UID MOVE / UID COPY / UID STORE / UID EXPUNGE / UID SEARCH.
//!
//! Every command goes through the raw command path with a check of the tagged status
//! (async-imap drops NO/BAD for some commands and hides the APPENDUID/COPYUID codes).
//! Error texts carry at most 200 characters of server text, never command text, mail content
//! or the password.

use std::io;
use std::time::Duration;

use async_imap::error::Error as ImapError;
use async_imap::imap_proto::rfc4315::UidSetMember;
use async_imap::imap_proto::{
    AttributeValue, Capability, MailboxDatum, Outcome, RequestId, Response, ResponseCode, Status,
};
use async_imap::Session;
use tokio::io::AsyncWriteExt;

use crate::sync::imap_map::map_part_data;
use crate::sync::imap_source::{
    cap, is_parse_error, open_session, part_path, part_timeout, ImapConfig, Transport, TIMEOUT,
    UNREADABLE,
};
use crate::sync::SyncError;

/// What the server supports, read from the CAPABILITY response after login.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Caps {
    /// `MOVE` (RFC 6851)
    pub moves: bool,
    /// `UIDPLUS` (RFC 4315): UID EXPUNGE, APPENDUID, COPYUID
    pub uidplus: bool,
    /// `X-GM-EXT-1`: Gmail, which files sent mail itself
    pub gmail: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ActionError {
    #[error("sign-in failed")]
    Auth,
    #[error("connection failed: {0}")]
    Connection(String),
    #[error("not supported by the server: {0}")]
    NotSupported(&'static str),
    #[error("the email is no longer there")]
    Gone,
    #[error("server refused: {0}")]
    Rejected(String),
    /// The SMTP server refused the message for its size (552, or enhanced status 5.3.4).
    #[error("server refused, email too large: {0}")]
    TooLarge(String),
    /// The folder's UIDVALIDITY differs from the expected one: stored UIDs are void.
    #[error("the folder was rebuilt on the server (UIDVALIDITY)")]
    UidValidityChanged,
    /// Only part of a non-atomic server change happened (the copy of a fallback move exists).
    #[error("only partly carried out: {0}")]
    Partial(&'static str),
    #[error(transparent)]
    Core(#[from] crate::Error),
}

impl From<SyncError> for ActionError {
    fn from(e: SyncError) -> Self {
        match e {
            SyncError::Auth => ActionError::Auth,
            SyncError::Connection(t) => ActionError::Connection(t),
            SyncError::Throttled => ActionError::Connection("server is throttling".into()),
            SyncError::Protocol(t) => ActionError::Rejected(t),
            SyncError::Core(e) => ActionError::Core(e),
        }
    }
}

/// Server-side actions on one account. One value = one connection; dropping it closes it.
#[async_trait::async_trait]
pub trait ImapActions: Send {
    async fn capabilities(&mut self) -> Result<Caps, ActionError>;
    /// Appends a message; `(uidvalidity, uid)` in the folder when the server reports it
    /// (APPENDUID).
    async fn append(
        &mut self,
        folder: &str,
        flags: &[&str],
        bytes: &[u8],
    ) -> Result<Option<(u32, u32)>, ActionError>;

    // Every UID-based call opens the folder first and compares its UIDVALIDITY with
    // `expected_uidvalidity`; on a mismatch it returns `UidValidityChanged` and sends nothing
    // more for that folder.

    /// Moves one mail; `(uidvalidity, uid)` in the target folder when the server reports it
    /// (COPYUID).
    async fn move_uid(
        &mut self,
        from: &str,
        expected_uidvalidity: u32,
        uid: u32,
        to: &str,
    ) -> Result<Option<(u32, u32)>, ActionError>;
    async fn set_flags(
        &mut self,
        folder: &str,
        expected_uidvalidity: u32,
        uid: u32,
        add: &[&str],
        remove: &[&str],
    ) -> Result<(), ActionError>;
    /// `\Deleted` + `UID EXPUNGE` of exactly this UID (UIDPLUS only).
    async fn remove_uid(
        &mut self,
        folder: &str,
        expected_uidvalidity: u32,
        uid: u32,
    ) -> Result<(), ActionError>;
    /// Read-only check (EXAMINE).
    async fn exists(
        &mut self,
        folder: &str,
        expected_uidvalidity: u32,
        uid: u32,
    ) -> Result<bool, ActionError>;
    /// UIDs (ascending) of the mails whose `Message-ID` header contains this text (`<…>`).
    /// `HEADER` is a substring search, so several mails can match; the caller decides.
    /// Read-only (EXAMINE).
    async fn search_message_id(
        &mut self,
        folder: &str,
        expected_uidvalidity: u32,
        message_id_header: &str,
    ) -> Result<Vec<u32>, ActionError>;
    /// The raw (transfer-encoded) bytes of one body part (`BODY.PEEK[part]`), read-only
    /// (EXAMINE). `Gone` if the UID is missing; `Rejected(TOO_LARGE)` when the part has more
    /// than `max_bytes` bytes. The whole part is read before that check; the memory bound
    /// comes from the callers' BODYSTRUCTURE size precheck. `size` is that encoded size; it
    /// scales the read timeout of the transfer.
    async fn fetch_part(
        &mut self,
        folder: &str,
        expected_uidvalidity: u32,
        uid: u32,
        part: &str,
        size: u32,
        max_bytes: u64,
    ) -> Result<Vec<u8>, ActionError>;
    /// Best effort LOGOUT; errors are ignored.
    async fn logout(&mut self);
}

/// `Rejected` text of `fetch_part` for a part larger than allowed.
pub const TOO_LARGE: &str = "attachment larger than allowed";
/// `Rejected` text of `fetch_part` when the mail exists but the server sends no such part.
pub const PART_MISSING: &str = "part does not exist";

/// The real implementation over async-imap.
pub struct ImapActionClient {
    session: Session<Transport>,
    caps: Caps,
    /// Set after a connection error (or LOGOUT): the session state is unknown, so every later
    /// call fails at once without touching the socket.
    poisoned: bool,
    /// Read timeout per response (`TIMEOUT`; shorter in tests).
    pub(crate) base_timeout: Duration,
    /// Read timeout of the running command: the base, scaled up for a part transfer.
    read_timeout: Duration,
}

/// Text of the error every call of a poisoned client returns.
const SESSION_CLOSED: &str = "session closed";

/// Connects, logs in and reads the capabilities.
pub async fn connect_actions(cfg: &ImapConfig) -> Result<ImapActionClient, ActionError> {
    let mut client = ImapActionClient {
        session: open_session(cfg).await?,
        caps: Caps::default(),
        poisoned: false,
        base_timeout: TIMEOUT,
        read_timeout: TIMEOUT,
    };
    let atoms = client
        .run("CAPABILITY", |r| match r {
            Response::Capabilities(list) => Some(
                list.iter()
                    .filter_map(|c| match c {
                        Capability::Atom(a) => Some(a.to_ascii_uppercase()),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            ),
            _ => None,
        })
        .await?
        .0
        .concat();
    let has = |name: &str| atoms.iter().any(|a| a == name);
    client.caps = Caps {
        moves: has("MOVE"),
        uidplus: has("UIDPLUS"),
        gmail: has("X-GM-EXT-1"),
    };
    Ok(client)
}

fn conn(msg: impl Into<String>) -> ActionError {
    ActionError::Connection(cap(msg))
}

fn timed_out() -> ActionError {
    conn("timed out")
}

fn invalid(msg: &str) -> ActionError {
    ActionError::Core(crate::Error::Invalid(msg.into()))
}

fn read_error(e: io::Error) -> ActionError {
    if is_parse_error(&e) {
        conn(UNREADABLE)
    } else {
        conn(e.to_string())
    }
}

fn map_error(e: ImapError) -> ActionError {
    match e {
        ImapError::Io(e) => read_error(e),
        ImapError::ConnectionLost => conn("connection lost"),
        ImapError::No(t) | ImapError::Bad(t) => ActionError::Rejected(cap(t)),
        other => conn(format!("IMAP error: {other}")),
    }
}

/// Status of a tagged completion: NO/BAD → `Rejected` with the (capped) server text.
fn check_done(status: &Status, outcome: &Outcome<'_>) -> Result<(), ActionError> {
    let info = outcome.information.as_deref().unwrap_or("");
    match status {
        Status::Ok => Ok(()),
        Status::No | Status::Bad => Err(ActionError::Rejected(cap(info))),
        _ => Err(conn("unexpected server status")),
    }
}

/// The UIDPLUS response codes this client cares about.
#[derive(Debug, PartialEq)]
enum UidCode {
    /// UIDVALIDITY and first UID of an APPENDUID set.
    Append(u32, u32),
    /// UIDVALIDITY of the target, source and destination sets of a COPYUID.
    Copy(u32, Vec<UidSetMember>, Vec<UidSetMember>),
}

fn uid_code(code: Option<&ResponseCode<'_>>) -> Option<UidCode> {
    match code? {
        ResponseCode::AppendUid(v, set) => set.first().map(|m| UidCode::Append(*v, bounds(m).0)),
        ResponseCode::CopyUid(v, src, dst) => Some(UidCode::Copy(*v, src.clone(), dst.clone())),
        _ => None,
    }
}

fn bounds(m: &UidSetMember) -> (u32, u32) {
    match m {
        UidSetMember::Uid(u) => (*u, *u),
        UidSetMember::UidRange(r) => (*r.start(), *r.end()),
    }
}

/// At most this many UIDs of a COPYUID set are expanded.
const MAX_COPYUID_UIDS: usize = 10_000;

/// The UIDs of a set in the order written (`12:10` is 12, 11, 10); `None` beyond the cap.
fn expand_uid_set(set: &[UidSetMember]) -> Option<Vec<u32>> {
    let mut out = Vec::new();
    for m in set {
        let (first, last) = bounds(m);
        let len = u64::from(first.abs_diff(last)) + 1;
        if out.len() as u64 + len > MAX_COPYUID_UIDS as u64 {
            return None;
        }
        if first <= last {
            out.extend(first..=last);
        } else {
            out.extend((last..=first).rev());
        }
    }
    Some(out)
}

/// The destination UID that COPYUID assigns to `uid` (the sets correspond by position,
/// RFC 4315).
fn copied_uid(src: &[UidSetMember], dst: &[UidSetMember], uid: u32) -> Option<u32> {
    let src = expand_uid_set(src)?;
    let dst = expand_uid_set(dst)?;
    if src.len() != dst.len() {
        return None;
    }
    let i = src.iter().position(|u| *u == uid)?;
    dst.get(i).copied()
}

/// `(uidvalidity, uid)` of `uid` in the target folder, from a COPYUID.
fn new_uid(code: Option<UidCode>, uid: u32) -> Option<(u32, u32)> {
    match code? {
        UidCode::Copy(v, src, dst) => copied_uid(&src, &dst, uid).map(|u| (v, u)),
        UidCode::Append(..) => None,
    }
}

/// IMAP quoted string of printable ASCII.
fn quoted(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Mailbox name as sent to the server: modified UTF-7, quoted.
fn mailbox(name: &str) -> String {
    quoted(&encode_mutf7(name))
}

/// A flag must be an atom, optionally behind one backslash (system flags).
fn valid_flag(f: &str) -> bool {
    let atom = f.strip_prefix('\\').unwrap_or(f);
    !atom.is_empty()
        && atom
            .bytes()
            .all(|b| (0x21..=0x7e).contains(&b) && !b"(){%*\"\\]".contains(&b))
}

fn flag_list(flags: &[&str]) -> Result<String, ActionError> {
    if flags.iter().all(|f| valid_flag(f)) {
        Ok(format!("({})", flags.join(" ")))
    } else {
        Err(invalid("invalid flag"))
    }
}

/// Modified base64 of RFC 3501 (`,` instead of `/`, no padding).
fn mutf7_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(ALPHABET[((n >> (18 - 6 * i)) & 0x3f) as usize] as char);
        }
    }
    out
}

/// Encodes a folder name to modified UTF-7 (RFC 3501 5.1.3); the inverse of `decode_mutf7`.
pub(crate) fn encode_mutf7(s: &str) -> String {
    fn flush(out: &mut String, pending: &mut Vec<u16>) {
        if pending.is_empty() {
            return;
        }
        let bytes: Vec<u8> = pending.iter().flat_map(|u| u.to_be_bytes()).collect();
        out.push('&');
        out.push_str(&mutf7_base64(&bytes));
        out.push('-');
        pending.clear();
    }
    let mut out = String::new();
    let mut pending: Vec<u16> = Vec::new();
    for ch in s.chars() {
        if (' '..='~').contains(&ch) {
            flush(&mut out, &mut pending);
            if ch == '&' {
                out.push_str("&-");
            } else {
                out.push(ch);
            }
        } else {
            let mut buf = [0u16; 2];
            pending.extend_from_slice(ch.encode_utf16(&mut buf));
        }
    }
    flush(&mut out, &mut pending);
    out
}

impl ImapActionClient {
    fn alive(&self) -> Result<(), ActionError> {
        if self.poisoned {
            Err(ActionError::Connection(SESSION_CLOSED.into()))
        } else {
            Ok(())
        }
    }

    /// Poisons the client when `r` is a connection error.
    fn watch<T>(&mut self, r: Result<T, ActionError>) -> Result<T, ActionError> {
        if matches!(r, Err(ActionError::Connection(_))) {
            self.poisoned = true;
        }
        r
    }

    /// Reads the next response and hands it to `g`.
    async fn next<R>(&mut self, g: impl FnOnce(&Response<'_>) -> R) -> Result<R, ActionError> {
        self.alive()?;
        let read = tokio::time::timeout(self.read_timeout, self.session.read_response()).await;
        let resp = self.watch(
            read.map_err(|_| timed_out())
                .and_then(|r| r.map_err(read_error))
                .and_then(|r| r.ok_or_else(|| conn("connection lost"))),
        )?;
        Ok(g(resp.parsed()))
    }

    async fn send(&mut self, cmd: &str) -> Result<RequestId, ActionError> {
        self.alive()?;
        let sent = tokio::time::timeout(TIMEOUT, self.session.run_command(cmd)).await;
        self.watch(
            sent.map_err(|_| timed_out())
                .and_then(|r| r.map_err(map_error)),
        )
    }

    /// Maps every untagged response through `f` until the tagged completion of `id`, whose
    /// status is checked; returns the mapped values and the completion's UIDPLUS code.
    async fn finish<T: Send>(
        &mut self,
        id: &RequestId,
        mut f: impl FnMut(&Response<'_>) -> Option<T> + Send,
    ) -> Result<(Vec<T>, Option<UidCode>), ActionError> {
        let mut out = Vec::new();
        loop {
            let done = self
                .next(|r| match r {
                    Response::Done {
                        tag,
                        status,
                        outcome,
                    } if tag == id => {
                        Some(check_done(status, outcome).map(|()| uid_code(outcome.code.as_ref())))
                    }
                    other => {
                        out.extend(f(other));
                        None
                    }
                })
                .await?;
            if let Some(result) = done {
                return Ok((out, result?));
            }
        }
    }

    async fn run<T: Send>(
        &mut self,
        cmd: &str,
        f: impl FnMut(&Response<'_>) -> Option<T> + Send,
    ) -> Result<(Vec<T>, Option<UidCode>), ActionError> {
        let id = self.send(cmd).await?;
        self.finish(&id, f).await
    }

    /// Runs a command whose untagged responses do not matter.
    async fn run_ok(&mut self, cmd: &str) -> Result<Option<UidCode>, ActionError> {
        Ok(self.run(cmd, |_| None::<()>).await?.1)
    }

    /// Opens the folder (SELECT = read-write, else EXAMINE) and checks its UIDVALIDITY.
    async fn open(&mut self, folder: &str, write: bool, expected: u32) -> Result<(), ActionError> {
        let verb = if write { "SELECT" } else { "EXAMINE" };
        let seen = self
            .run(&format!("{verb} {}", mailbox(folder)), |r| match r {
                Response::Data {
                    outcome:
                        Outcome {
                            code: Some(ResponseCode::UidValidity(v)),
                            ..
                        },
                    ..
                } => Some(*v),
                _ => None,
            })
            .await?
            .0;
        match seen.last() {
            Some(v) if *v == expected => Ok(()),
            Some(_) => Err(ActionError::UidValidityChanged),
            None => Err(ActionError::Rejected(format!("{verb} without UIDVALIDITY"))),
        }
    }

    /// True if the selected folder holds `uid`.
    async fn has_uid(&mut self, uid: u32) -> Result<bool, ActionError> {
        let hits = self
            .run(&format!("UID FETCH {uid} (UID)"), |r| match r {
                Response::Fetch(_, attrs) => attrs
                    .iter()
                    .any(|a| matches!(a, AttributeValue::Uid(u) if *u == uid))
                    .then_some(()),
                _ => None,
            })
            .await?
            .0;
        Ok(!hits.is_empty())
    }

    /// Selects the folder (read-write) and makes sure `uid` is there, else `Gone`.
    async fn select_existing(
        &mut self,
        folder: &str,
        expected: u32,
        uid: u32,
    ) -> Result<(), ActionError> {
        self.open(folder, true, expected).await?;
        if self.has_uid(uid).await? {
            Ok(())
        } else {
            Err(ActionError::Gone)
        }
    }

    async fn mark_deleted(&mut self, uid: u32) -> Result<(), ActionError> {
        self.run_ok(&format!("UID STORE {uid} +FLAGS.SILENT (\\Deleted)"))
            .await?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl ImapActions for ImapActionClient {
    async fn capabilities(&mut self) -> Result<Caps, ActionError> {
        self.alive()?;
        Ok(self.caps)
    }

    async fn append(
        &mut self,
        folder: &str,
        flags: &[&str],
        bytes: &[u8],
    ) -> Result<Option<(u32, u32)>, ActionError> {
        self.alive()?;
        let flags = if flags.is_empty() {
            String::new()
        } else {
            format!(" {}", flag_list(flags)?)
        };
        let cmd = format!("APPEND {}{flags} {{{}}}", mailbox(folder), bytes.len());
        let id = self.send(&cmd).await?;
        // Wait for the continuation; the server may refuse right away.
        loop {
            let step = self
                .next(|r| match r {
                    Response::Continue(_) => Some(Ok(())),
                    Response::Done {
                        tag,
                        status,
                        outcome,
                    } if *tag == id => Some(
                        check_done(status, outcome)
                            .and(Err(conn("APPEND without continuation request"))),
                    ),
                    _ => None,
                })
                .await?;
            if let Some(result) = step {
                result?;
                break;
            }
        }
        let stream = self.session.get_mut();
        let written = tokio::time::timeout(TIMEOUT, async {
            stream.write_all(bytes).await?;
            stream.write_all(b"\r\n").await?;
            stream.flush().await
        })
        .await;
        self.watch(
            written
                .map_err(|_| timed_out())
                .and_then(|r| r.map_err(|e| conn(e.to_string()))),
        )?;
        Ok(match self.finish(&id, |_| None::<()>).await?.1 {
            Some(UidCode::Append(v, uid)) => Some((v, uid)),
            _ => None,
        })
    }

    async fn move_uid(
        &mut self,
        from: &str,
        expected_uidvalidity: u32,
        uid: u32,
        to: &str,
    ) -> Result<Option<(u32, u32)>, ActionError> {
        self.alive()?;
        let caps = self.caps;
        if !caps.moves && !caps.uidplus {
            // A plain EXPUNGE could remove other mails marked \Deleted.
            return Err(ActionError::NotSupported("move"));
        }
        self.select_existing(from, expected_uidvalidity, uid)
            .await?;
        let target = mailbox(to);
        if caps.moves {
            // RFC 6851: the COPYUID comes in an untagged OK; some servers put it on the tagged one.
            let (untagged, tagged) = self
                .run(&format!("UID MOVE {uid} {target}"), |r| match r {
                    Response::Data {
                        status: Status::Ok,
                        outcome,
                    } => uid_code(outcome.code.as_ref()),
                    _ => None,
                })
                .await?;
            Ok(new_uid(untagged.into_iter().last().or(tagged), uid))
        } else {
            let code = self.run_ok(&format!("UID COPY {uid} {target}")).await?;
            // The copy exists now; a failure from here on leaves the mail in both folders.
            let partial =
                |_| ActionError::Partial("copied to the target, not removed from the source");
            self.mark_deleted(uid).await.map_err(partial)?;
            self.run_ok(&format!("UID EXPUNGE {uid}"))
                .await
                .map_err(partial)?;
            Ok(new_uid(code, uid))
        }
    }

    async fn set_flags(
        &mut self,
        folder: &str,
        expected_uidvalidity: u32,
        uid: u32,
        add: &[&str],
        remove: &[&str],
    ) -> Result<(), ActionError> {
        self.alive()?;
        let add = flag_list(add).map(|l| (!add.is_empty()).then_some(l))?;
        let remove = flag_list(remove).map(|l| (!remove.is_empty()).then_some(l))?;
        self.select_existing(folder, expected_uidvalidity, uid)
            .await?;
        if let Some(list) = add {
            self.run_ok(&format!("UID STORE {uid} +FLAGS.SILENT {list}"))
                .await?;
        }
        if let Some(list) = remove {
            self.run_ok(&format!("UID STORE {uid} -FLAGS.SILENT {list}"))
                .await?;
        }
        Ok(())
    }

    async fn remove_uid(
        &mut self,
        folder: &str,
        expected_uidvalidity: u32,
        uid: u32,
    ) -> Result<(), ActionError> {
        self.alive()?;
        if !self.caps.uidplus {
            return Err(ActionError::NotSupported("uid expunge"));
        }
        self.select_existing(folder, expected_uidvalidity, uid)
            .await?;
        self.mark_deleted(uid).await?;
        self.run_ok(&format!("UID EXPUNGE {uid}")).await?;
        Ok(())
    }

    async fn exists(
        &mut self,
        folder: &str,
        expected_uidvalidity: u32,
        uid: u32,
    ) -> Result<bool, ActionError> {
        self.alive()?;
        self.open(folder, false, expected_uidvalidity).await?;
        self.has_uid(uid).await
    }

    async fn search_message_id(
        &mut self,
        folder: &str,
        expected_uidvalidity: u32,
        message_id_header: &str,
    ) -> Result<Vec<u32>, ActionError> {
        self.alive()?;
        if message_id_header.is_empty()
            || !message_id_header
                .bytes()
                .all(|b| (0x20..=0x7e).contains(&b))
        {
            return Err(invalid("invalid Message-ID"));
        }
        self.open(folder, false, expected_uidvalidity).await?;
        let cmd = format!("UID SEARCH HEADER Message-ID {}", quoted(message_id_header));
        let found = self
            .run(&cmd, |r| match r {
                Response::MailboxData(MailboxDatum::Search(uids)) => Some(uids.clone()),
                _ => None,
            })
            .await?
            .0;
        let mut uids: Vec<u32> = found.concat();
        uids.sort_unstable();
        uids.dedup();
        Ok(uids)
    }

    async fn fetch_part(
        &mut self,
        folder: &str,
        expected_uidvalidity: u32,
        uid: u32,
        part: &str,
        size: u32,
        max_bytes: u64,
    ) -> Result<Vec<u8>, ActionError> {
        self.alive()?;
        // Only plain part numbers ever reach the command line.
        let path = part_path(part).ok_or_else(|| invalid("invalid part number"))?;
        self.open(folder, false, expected_uidvalidity).await?;
        if !self.has_uid(uid).await? {
            return Err(ActionError::Gone);
        }
        // No `<0.n>` range: GreenMail answers a ranged fetch with `BODY[2]<0>{n}` (no space
        // before the literal), which the response parser rejects. Callers check the size
        // announced in BODYSTRUCTURE first; `max_bytes` is enforced on the received part.
        let cmd = format!("UID FETCH {uid} (BODY.PEEK[{part}])");
        // The per-response timeout bounds the whole literal: scale it with the part's size.
        self.read_timeout = part_timeout(self.base_timeout, u64::from(size));
        let answers = self.run(&cmd, |r| map_part_data(r, uid)).await;
        self.read_timeout = self.base_timeout;
        let data = answers?
            .0
            .into_iter()
            .flatten()
            .find(|(p, _)| *p == path)
            .map(|(_, data)| data);
        match data {
            None => Err(ActionError::Rejected(PART_MISSING.into())),
            Some(d) if d.len() as u64 > max_bytes => Err(ActionError::Rejected(TOO_LARGE.into())),
            Some(d) => Ok(d),
        }
    }

    async fn logout(&mut self) {
        if !self.poisoned {
            let _ = self.run_ok("LOGOUT").await;
            self.poisoned = true;
        }
    }
}

#[cfg(test)]
#[path = "imap_actions_tests.rs"]
mod tests;
