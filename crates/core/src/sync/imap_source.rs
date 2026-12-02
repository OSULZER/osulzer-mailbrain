//! The real `MailSource`: IMAP over async-imap, read-only (EXAMINE, LIST, UID FETCH BODY.PEEK).

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use async_imap::error::Error as ImapError;
use async_imap::imap_proto::{MailboxDatum, Outcome, Response, Status, StatusAttribute};
use async_imap::{Client, Session};
use rustls::pki_types::ServerName;
use rustls::ClientConfig;
use rustls_platform_verifier::BuilderVerifierExt;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;

use super::imap_map::{
    bare_header, gmail_folder_rules, map_flags, map_header, map_header_block, map_list,
    map_part_data,
};
use super::source::{MailSource, SyncError};
use crate::db::accounts::ImapSecurity;
use crate::mail::model::{FolderState, PartInfo, RemoteFolder, RemoteHeader};
use crate::mail::parts::MAX_TEXT_BYTES;

/// Connect and read timeout.
pub(crate) const TIMEOUT: Duration = Duration::from_secs(60);
/// Upper bound of a part transfer's read timeout (`part_timeout`).
const MAX_PART_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// `Protocol` text of `fetch_part_full` when the part transfer timed out (the session was
/// replaced, so the caller charges the attachment and goes on).
pub(crate) const PART_TIMED_OUT: &str = "timed out while loading an attachment";
/// `Protocol` text of `fetch_part_full` when the mail answered without the part.
pub(crate) const PART_NOT_SENT: &str = "server did not provide the attachment";

/// Read timeout of one part transfer: the base plus 1 s per 256 KiB of the expected
/// (transfer-encoded) size, at most 30 minutes. The per-response timeout bounds the whole
/// literal, so a large part on a slow link needs more than the base.
pub(crate) fn part_timeout(base: Duration, encoded_size: u64) -> Duration {
    (base + Duration::from_secs(encoded_size / (256 * 1024))).min(MAX_PART_TIMEOUT)
}
/// Fixed text for a response imap-proto cannot parse; never carries server data.
pub(crate) const UNREADABLE: &str = "server response not readable";
/// Reconnects one `fetch_headers` call may spend isolating unreadable mails (each is a LOGIN;
/// servers lock accounts after too many). One unreadable mail in a batch of 200 costs about 8.
const MAX_HEADER_RECONNECTS: u32 = 60;
/// Upper bound for any text that goes into a `SyncError`.
const MAX_ERROR_CHARS: usize = 200;
/// Items of the header range fetch. `References` is not in ENVELOPE; PEEK sets no `\Seen`.
const HEADER_ITEMS: &str =
    "UID FLAGS INTERNALDATE RFC822.SIZE ENVELOPE BODYSTRUCTURE BODY.PEEK[HEADER.FIELDS (REFERENCES)]";
/// `HEADER_ITEMS` without `References`, for a server that refuses that item.
const HEADER_ITEMS_BASIC: &str = "UID FLAGS INTERNALDATE RFC822.SIZE ENVELOPE BODYSTRUCTURE";

#[derive(Clone)]
pub struct ImapConfig {
    pub host: String,
    pub port: u16,
    pub security: ImapSecurity,
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for ImapConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImapConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("security", &self.security)
            .field("username", &self.username)
            .field("password", &"***")
            .finish()
    }
}

/// Plain TCP or TLS from the first byte.
#[derive(Debug)]
pub(crate) enum Transport {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for Transport {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Transport::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Transport::Tls(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Transport {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Transport::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Transport::Tls(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Transport::Plain(s) => Pin::new(s).poll_flush(cx),
            Transport::Tls(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Transport::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Transport::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

/// What a connection test reports about an account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImapOverview {
    pub folders: u32,
    pub inbox_messages: u32,
}

pub struct ImapSource {
    cfg: ImapConfig,
    session: Session<Transport>,
    /// Decoded folder name -> name as sent by the server (modified UTF-7).
    raw_names: HashMap<String, String>,
    /// The server is Gmail (host or capability): its virtual folders are not synced.
    gmail: bool,
    /// Server-side name of the examined folder, re-selected after a reconnect.
    current: Option<String>,
    /// Reconnects left for the running `fetch_headers` call.
    header_reconnects_left: u32,
    /// The server refused a range fetch with `HEADER_ITEMS` and answered the same range with
    /// `HEADER_ITEMS_BASIC`: header fetches use the basic list from then on (reconnects
    /// included, they reach the same server).
    references_refused: bool,
    /// Read timeout per response (`TIMEOUT`; shorter in tests); part transfers scale it.
    pub(crate) base_timeout: Duration,
}

/// Failure of one command: a response imap-proto cannot parse (the session is dead afterwards),
/// a response that did not arrive in time (the session state is unknown), a tagged NO or BAD
/// without a back-off code (the command was refused, the session is fine) or another error.
#[derive(Debug)]
enum Fail {
    Unreadable,
    TimedOut,
    Refused(SyncError),
    Err(SyncError),
}

impl From<SyncError> for Fail {
    fn from(e: SyncError) -> Self {
        Fail::Err(e)
    }
}

impl From<Fail> for SyncError {
    fn from(f: Fail) -> Self {
        match f {
            Fail::Unreadable => SyncError::Protocol(UNREADABLE.into()),
            Fail::TimedOut => timed_out(),
            Fail::Refused(e) | Fail::Err(e) => e,
        }
    }
}

/// Truncates to `MAX_ERROR_CHARS` characters (on a char boundary).
pub(crate) fn cap(s: impl Into<String>) -> String {
    let s: String = s.into();
    match s.char_indices().nth(MAX_ERROR_CHARS) {
        Some((i, _)) => s[..i].to_string(),
        None => s,
    }
}

fn conn(msg: impl Into<String>) -> SyncError {
    SyncError::Connection(cap(msg))
}

fn proto(msg: impl Into<String>) -> SyncError {
    SyncError::Protocol(cap(msg))
}

pub fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn timed_out() -> SyncError {
    conn("timed out")
}

/// async-imap reports a response imap-proto rejects as `io::Error::other("<nom error> during
/// parsing of <buffer>")` (imap_stream.rs). Socket and TLS errors carry an OS error code or
/// another kind; the check looks only at the start and the fixed infix of that message.
pub(crate) fn is_parse_error(e: &io::Error) -> bool {
    if e.kind() != io::ErrorKind::Other || e.raw_os_error().is_some() {
        return false;
    }
    let m = e.to_string();
    (m.starts_with("Error(") || m.starts_with("Failure(")) && m.contains(" during parsing of ")
}

fn read_error(e: io::Error) -> Fail {
    if is_parse_error(&e) {
        Fail::Unreadable
    } else {
        Fail::Err(conn(e.to_string()))
    }
}

/// Runs one server interaction under the read timeout.
async fn timed<T>(f: impl Future<Output = Result<T, ImapError>>) -> Result<T, Fail> {
    tokio::time::timeout(TIMEOUT, f)
        .await
        .map_err(|_| Fail::Err(timed_out()))?
        .map_err(map_error)
}

/// True if the server text carries one of the response codes that mean "back off".
fn is_throttle(text: &str) -> bool {
    let t = text.to_ascii_uppercase();
    ["[THROTTLED]", "[UNAVAILABLE]", "[OVERQUOTA]", "[LIMIT]"]
        .iter()
        .any(|c| t.contains(c))
}

/// Maps a client error; never includes command text, only (capped) server responses.
fn map_error(e: ImapError) -> Fail {
    Fail::Err(match e {
        ImapError::Io(e) => return read_error(e),
        ImapError::Parse(_) => return Fail::Unreadable,
        ImapError::No(t) | ImapError::Bad(t) if is_throttle(&t) => SyncError::Throttled,
        ImapError::No(t) => proto(format!("server refused: {t}")),
        ImapError::Bad(t) => proto(format!("server reported BAD: {t}")),
        ImapError::ConnectionLost => conn("connection lost"),
        ImapError::Validate(_) => proto("invalid character in command"),
        other => proto(format!("IMAP error: {other}")),
    })
}

/// Status of a tagged completion: NO/BAD with a back-off code is `Throttled`, else `Protocol`.
fn check_done(status: &Status, outcome: &Outcome<'_>) -> Result<(), SyncError> {
    let info = outcome.information.as_deref().unwrap_or("");
    match status {
        Status::Ok => Ok(()),
        Status::No | Status::Bad if is_throttle(&format!("{:?} {info}", outcome.code)) => {
            Err(SyncError::Throttled)
        }
        Status::No => Err(proto(format!("server refused: {info}"))),
        Status::Bad => Err(proto(format!("server reported BAD: {info}"))),
        _ => Err(conn("unexpected server status")),
    }
}

/// A rejected LOGIN is an authentication failure, unless the server is throttling.
fn map_login_error(e: ImapError) -> SyncError {
    match e {
        ImapError::No(t) | ImapError::Bad(t) if is_throttle(&t) => SyncError::Throttled,
        ImapError::No(_) => SyncError::Auth,
        ImapError::Validate(_) => proto("invalid character in credentials"),
        ImapError::Bad(_) => proto("server refused LOGIN"),
        other => SyncError::from(map_error(other)),
    }
}

async fn open_transport(cfg: &ImapConfig) -> Result<Transport, SyncError> {
    let tcp = tokio::time::timeout(TIMEOUT, TcpStream::connect((cfg.host.as_str(), cfg.port)))
        .await
        .map_err(|_| timed_out())?
        .map_err(|e| conn(format!("{}:{}: {e}", cfg.host, cfg.port)))?;
    if cfg.security == ImapSecurity::Plain {
        return Ok(Transport::Plain(tcp));
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls_config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(|b| b.with_platform_verifier())
        .map_err(|e| conn(format!("TLS configuration: {e}")))?
        .with_no_client_auth();
    let name = ServerName::try_from(cfg.host.clone())
        .map_err(|e| conn(format!("invalid host name: {e}")))?;
    let tls = tokio::time::timeout(
        TIMEOUT,
        TlsConnector::from(Arc::new(tls_config)).connect(name, tcp),
    )
    .await
    .map_err(|_| timed_out())?
    .map_err(|e| conn(format!("TLS connection: {e}")))?;
    Ok(Transport::Tls(Box::new(tls)))
}

/// Connects, reads the greeting and logs in.
pub(crate) async fn open_session(cfg: &ImapConfig) -> Result<Session<Transport>, SyncError> {
    if cfg.security == ImapSecurity::Plain && !is_loopback(&cfg.host) {
        return Err(conn(
            "unencrypted connections are only allowed to a local server",
        ));
    }
    let mut client = Client::new(open_transport(cfg).await?);
    let greeting = tokio::time::timeout(TIMEOUT, client.read_response())
        .await
        .map_err(|_| timed_out())?
        .map_err(|e| SyncError::from(read_error(e)))?
        .ok_or_else(|| conn("server closes the connection"))?;
    if matches!(greeting.parsed(), Response::Data { status, .. } if *status == Status::Bye) {
        return Err(conn("server refuses the connection"));
    }
    tokio::time::timeout(TIMEOUT, client.login(&cfg.username, &cfg.password))
        .await
        .map_err(|_| timed_out())?
        .map_err(|(e, _)| map_login_error(e))
}

/// Gmail's IMAP host.
pub(crate) fn is_gmail_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("imap.gmail.com")
}

impl ImapSource {
    pub async fn connect(cfg: &ImapConfig) -> Result<ImapSource, SyncError> {
        let mut session = open_session(cfg).await?;
        // A failing CAPABILITY only means "not detected" (the host check may still apply).
        let gmail = is_gmail_host(&cfg.host)
            || timed(session.capabilities())
                .await
                .is_ok_and(|c| c.has_str("X-GM-EXT-1"));
        Ok(ImapSource {
            cfg: cfg.clone(),
            session,
            raw_names: HashMap::new(),
            gmail,
            current: None,
            header_reconnects_left: MAX_HEADER_RECONNECTS,
            references_refused: false,
            base_timeout: TIMEOUT,
        })
    }

    pub async fn logout(mut self) {
        let _ = tokio::time::timeout(TIMEOUT, self.session.logout()).await;
    }

    /// Connection test: the number of selectable folders and the message count of INBOX
    /// (one `STATUS`, no per-folder counts: fast even on large Gmail accounts).
    pub async fn overview(&mut self) -> Result<ImapOverview, SyncError> {
        let folders = self.list_folders().await?;
        let rows = self
            .run_or_reconnect("STATUS INBOX (MESSAGES)", |r| match r {
                Response::MailboxData(MailboxDatum::Status { status, .. }) => {
                    status.iter().find_map(|a| match a {
                        StatusAttribute::Messages(n) => Some(*n),
                        _ => None,
                    })
                }
                _ => None,
            })
            .await?;
        Ok(ImapOverview {
            folders: u32::try_from(folders.iter().filter(|f| f.selectable).count())
                .unwrap_or(u32::MAX),
            inbox_messages: rows.first().copied().unwrap_or(0),
        })
    }

    /// Replaces a dead session by a new one and re-examines the current folder.
    async fn reconnect(&mut self) -> Result<(), SyncError> {
        self.session = open_session(&self.cfg).await?;
        if let Some(raw) = self.current.clone() {
            timed(self.session.examine(&raw)).await?;
        }
        Ok(())
    }

    /// Reconnect within `fetch_headers`, limited to `MAX_HEADER_RECONNECTS` per call. When the
    /// limit is reached the session is still replaced once (so it stays usable) and the call
    /// fails with `Protocol`: the engine skips this folder for the cycle instead of aborting.
    async fn header_reconnect(&mut self) -> Result<(), SyncError> {
        self.reconnect().await?;
        if self.header_reconnects_left == 0 {
            return Err(SyncError::from(Fail::Unreadable));
        }
        self.header_reconnects_left -= 1;
        Ok(())
    }

    /// Sends one command and maps every untagged response through `f` until the tagged
    /// completion, whose status is checked (async-imap's own fetch/list streams drop it).
    async fn run<T: Send>(
        &mut self,
        cmd: &str,
        f: impl FnMut(&Response<'_>) -> Option<T> + Send,
    ) -> Result<Vec<T>, Fail> {
        self.run_timed(cmd, self.base_timeout, f).await
    }

    /// `run` with its own timeout per response.
    async fn run_timed<T: Send>(
        &mut self,
        cmd: &str,
        read_timeout: Duration,
        mut f: impl FnMut(&Response<'_>) -> Option<T> + Send,
    ) -> Result<Vec<T>, Fail> {
        let id = tokio::time::timeout(self.base_timeout, self.session.run_command(cmd))
            .await
            .map_err(|_| Fail::TimedOut)?
            .map_err(map_error)?;
        let mut out = Vec::new();
        loop {
            let resp = tokio::time::timeout(read_timeout, self.session.read_response())
                .await
                .map_err(|_| Fail::TimedOut)?
                .map_err(read_error)?
                .ok_or_else(|| Fail::Err(conn("connection lost")))?;
            match resp.parsed() {
                Response::Done {
                    tag,
                    status,
                    outcome,
                } if *tag == id => {
                    return match check_done(status, outcome) {
                        Ok(()) => Ok(out),
                        Err(e @ SyncError::Protocol(_))
                            if matches!(status, Status::No | Status::Bad) =>
                        {
                            Err(Fail::Refused(e))
                        }
                        Err(e) => Err(Fail::Err(e)),
                    };
                }
                other => out.extend(f(other)),
            }
        }
    }

    /// Runs a command the engine can only handle as a whole: an unreadable response becomes
    /// `Protocol` and the dead session is replaced.
    async fn run_or_reconnect<T: Send>(
        &mut self,
        cmd: &str,
        f: impl FnMut(&Response<'_>) -> Option<T> + Send,
    ) -> Result<Vec<T>, SyncError> {
        match self.run(cmd, f).await {
            Ok(v) => Ok(v),
            Err(Fail::Unreadable) => {
                self.reconnect().await?;
                Err(SyncError::from(Fail::Unreadable))
            }
            Err(f) => Err(f.into()),
        }
    }

    /// Headers of the UID range; unreadable mails are isolated by bisection and, as a last
    /// resort, read from their raw header block. No mail is dropped and none aborts the range.
    /// A range fetch with `HEADER_ITEMS` that the server refuses (tagged NO/BAD without a
    /// back-off code) is asked once more with `HEADER_ITEMS_BASIC`; when that answer comes, the
    /// basic list is kept for this connection.
    fn headers_range(
        &mut self,
        lo: u32,
        hi: u32,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<RemoteHeader>, SyncError>> + Send + '_>> {
        Box::pin(async move {
            let items = if self.references_refused {
                HEADER_ITEMS_BASIC
            } else {
                HEADER_ITEMS
            };
            let cmd = format!("UID FETCH {lo}:{hi} ({items})");
            match self.run(&cmd, map_header).await {
                Ok(v) => Ok(dedup_in_range(v, lo, hi)),
                Err(Fail::Refused(_)) if !self.references_refused => {
                    // Perhaps the References item is unknown to the server. If the basic list
                    // is refused too, the refusal was about something else: keep asking for
                    // References next time.
                    self.references_refused = true;
                    let retry = self.headers_range(lo, hi).await;
                    if retry.is_err() {
                        self.references_refused = false;
                    }
                    retry
                }
                Err(Fail::Unreadable) => {
                    self.header_reconnect().await?;
                    if lo >= hi {
                        return self.header_fallback(lo).await;
                    }
                    let mid = lo + (hi - lo) / 2;
                    let mut v = self.headers_range(lo, mid).await?;
                    v.extend(self.headers_range(mid + 1, hi).await?);
                    Ok(v)
                }
                Err(f) => Err(f.into()),
            }
        })
    }

    async fn header_fallback(&mut self, uid: u32) -> Result<Vec<RemoteHeader>, SyncError> {
        let cmd = format!("UID FETCH {uid} (UID FLAGS RFC822.SIZE BODY.PEEK[HEADER])");
        match self.run(&cmd, map_header_block).await {
            Ok(v) => Ok(v.into_iter().filter(|h| h.uid == uid).collect()),
            Err(Fail::Unreadable) => {
                self.header_reconnect().await?;
                Ok(vec![bare_header(uid)])
            }
            Err(f) => Err(f.into()),
        }
    }
}

/// How much of a header arrived; a server may split one message over several FETCH responses.
fn completeness(h: &RemoteHeader) -> u8 {
    let has_envelope = h.message_id.is_some()
        || h.subject.is_some()
        || h.date.is_some()
        || h.from.is_some()
        || !h.to.is_empty()
        || !h.cc.is_empty();
    u8::from(has_envelope) + u8::from(!h.parts.is_empty())
}

/// Drops headers for UIDs outside `lo..=hi` (unsolicited FETCH responses) and keeps one header
/// per UID: the first, unless a later one is more complete.
fn dedup_in_range(headers: Vec<RemoteHeader>, lo: u32, hi: u32) -> Vec<RemoteHeader> {
    let mut out: Vec<RemoteHeader> = Vec::with_capacity(headers.len());
    let mut index: HashMap<u32, usize> = HashMap::new();
    for h in headers.into_iter().filter(|h| (lo..=hi).contains(&h.uid)) {
        match index.get(&h.uid) {
            Some(&i) if completeness(&h) > completeness(&out[i]) => out[i] = h,
            Some(_) => {}
            None => {
                index.insert(h.uid, out.len());
                out.push(h);
            }
        }
    }
    out
}

pub(crate) fn part_path(part: &str) -> Option<Vec<u32>> {
    part.split('.').map(|n| n.parse().ok()).collect()
}

#[async_trait::async_trait]
impl MailSource for ImapSource {
    async fn list_folders(&mut self) -> Result<Vec<RemoteFolder>, SyncError> {
        let rows = self.run_or_reconnect("LIST \"\" *", map_list).await?;
        self.raw_names.clear();
        let mut folders: Vec<RemoteFolder> = rows
            .into_iter()
            .map(|(raw, folder)| {
                self.raw_names.insert(folder.path.clone(), raw);
                folder
            })
            .collect();
        if self.gmail {
            gmail_folder_rules(&mut folders);
        }
        Ok(folders)
    }

    async fn examine(&mut self, path: &str) -> Result<FolderState, SyncError> {
        let raw = self
            .raw_names
            .get(path)
            .map_or(path, String::as_str)
            .to_string();
        // A failed EXAMINE leaves no folder selected.
        self.current = None;
        let mbox = match timed(self.session.examine(&raw)).await {
            Ok(mbox) => mbox,
            Err(Fail::Unreadable) => {
                // The session is dead: replace it, so only this folder is skipped.
                self.reconnect().await?;
                return Err(SyncError::from(Fail::Unreadable));
            }
            Err(f) => return Err(f.into()),
        };
        let missing = |what: &str| proto(format!("EXAMINE without {what}"));
        let state = FolderState {
            uidvalidity: mbox.uid_validity.ok_or_else(|| missing("UIDVALIDITY"))?,
            uidnext: mbox.uid_next.ok_or_else(|| missing("UIDNEXT"))?,
            exists: mbox.exists,
            highestmodseq: mbox.highest_modseq,
        };
        self.current = Some(raw);
        Ok(state)
    }

    async fn fetch_flags(
        &mut self,
        lo: u32,
        hi: u32,
    ) -> Result<Vec<(u32, Vec<String>)>, SyncError> {
        self.run_or_reconnect(&format!("UID FETCH {lo}:{hi} (UID FLAGS)"), |r| {
            map_flags(r).filter(|(uid, _)| (lo..=hi).contains(uid))
        })
        .await
    }

    async fn fetch_headers(&mut self, lo: u32, hi: u32) -> Result<Vec<RemoteHeader>, SyncError> {
        self.header_reconnects_left = MAX_HEADER_RECONNECTS;
        self.headers_range(lo, hi).await
    }

    async fn fetch_parts(
        &mut self,
        uid: u32,
        parts: &[PartInfo],
    ) -> Result<Vec<(String, Vec<u8>)>, SyncError> {
        let wanted: Vec<(&PartInfo, Vec<u32>)> = parts
            .iter()
            .filter_map(|p| Some((p, part_path(&p.part)?)))
            .collect();
        if wanted.is_empty() {
            return Ok(vec![]);
        }
        let items: Vec<String> = wanted
            .iter()
            .map(|(p, _)| {
                if p.size > MAX_TEXT_BYTES {
                    format!("BODY.PEEK[{}]<0.{MAX_TEXT_BYTES}>", p.part)
                } else {
                    format!("BODY.PEEK[{}]", p.part)
                }
            })
            .collect();
        let cmd = format!("UID FETCH {uid} ({})", items.join(" "));
        let sections: Vec<_> = self
            .run_or_reconnect(&cmd, |r| map_part_data(r, uid))
            .await?
            .into_iter()
            .flatten()
            .collect();
        let mut out = Vec::new();
        for (info, path) in wanted {
            if let Some((_, data)) = sections.iter().find(|(p, _)| *p == path) {
                let end = data.len().min(MAX_TEXT_BYTES as usize);
                out.push((info.part.clone(), data[..end].to_vec()));
            }
        }
        Ok(out)
    }

    async fn fetch_part_full(
        &mut self,
        uid: u32,
        part: &str,
        size: u32,
    ) -> Result<Option<Vec<u8>>, SyncError> {
        // Only plain part numbers ever reach the command line.
        let Some(path) = part_path(part) else {
            return Ok(None);
        };
        let cmd = format!("UID FETCH {uid} (BODY.PEEK[{part}])");
        let timeout = part_timeout(self.base_timeout, u64::from(size));
        let answers = match self
            .run_timed(&cmd, timeout, |r| map_part_data(r, uid))
            .await
        {
            Ok(v) => v,
            // The session state is unknown after either: replace it, so the caller can charge
            // this attachment and go on with the next one.
            Err(Fail::TimedOut) => {
                self.reconnect().await?;
                return Err(proto(PART_TIMED_OUT));
            }
            Err(Fail::Unreadable) => {
                self.reconnect().await?;
                return Err(SyncError::from(Fail::Unreadable));
            }
            Err(Fail::Refused(e) | Fail::Err(e)) => return Err(e),
        };
        // No answer for the UID: the mail vanished. An answer without the part: the server
        // does not deliver it (charged like any unreadable attachment).
        if answers.is_empty() {
            return Ok(None);
        }
        answers
            .into_iter()
            .flatten()
            .find(|(p, _)| *p == path)
            .map(|(_, data)| Some(data))
            .ok_or_else(|| proto(PART_NOT_SENT))
    }
}

#[cfg(test)]
#[path = "imap_tests.rs"]
pub(crate) mod tests;
