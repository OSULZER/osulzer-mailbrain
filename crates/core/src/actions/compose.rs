//! Composes outgoing mail (RFC 5322) from structured, untrusted input.

use std::time::{Duration, UNIX_EPOCH};

use lettre::message::header::ContentType;
use lettre::message::{Attachment, Mailbox, MultiPart, SinglePart};
use lettre::{Address as LettreAddress, Message};

use time::OffsetDateTime;

use crate::i18n::Lang;
use crate::mail::model::{name_and_address, Address};
use crate::mail::refs::references_for_reply;
use crate::util::normalize_newlines;

/// An image sent inline with the signature; the HTML refers to it as `cid:<cid>`.
#[derive(Debug, Clone)]
pub struct InlineImage {
    pub cid: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct SignatureParts {
    pub text: String,
    pub html: Option<String>,
    pub images: Vec<InlineImage>,
}

#[derive(Debug, Clone)]
pub struct ReplyContext {
    pub message_id_header: Option<String>,
    /// The parent's `References` (ids as stored, see `mail::refs`); `None` when unknown.
    pub parent_references: Option<String>,
    /// The parent's `In-Reply-To` (ids as stored, see `mail::refs`); `None` when unknown.
    pub parent_in_reply_to: Option<String>,
    pub date: Option<i64>,
    pub from: Option<Address>,
    pub quoted_text: String,
}

/// The original mail of a forward; rendered as a "Weitergeleitete Nachricht" block.
#[derive(Debug, Clone)]
pub struct ForwardContext {
    pub subject: Option<String>,
    pub date: Option<i64>,
    pub from: Option<Address>,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub text: String,
}

/// A file sent as a regular attachment (e.g. an attachment of a forwarded mail).
#[derive(Debug, Clone)]
pub struct FileAttachment {
    pub filename: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Outgoing {
    pub from: Address,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub text: String,
    pub signature: Option<SignatureParts>,
    pub reply: Option<ReplyContext>,
    pub forward: Option<ForwardContext>,
    pub attachments: Vec<FileAttachment>,
    /// The language of the texts Mailbrain adds (quote line, forward header).
    pub lang: Lang,
}

#[derive(Debug, Clone)]
pub struct Composed {
    pub message_id_header: String,
    pub bytes: Vec<u8>,
    pub envelope_recipients: Vec<String>,
}

fn invalid(msg: impl Into<String>) -> crate::Error {
    crate::Error::Invalid(msg.into())
}

/// At most 100 chars of untrusted input, control characters replaced.
fn snippet(s: &str) -> String {
    s.chars()
        .take(100)
        .map(|c| if c.is_control() { '?' } else { c })
        .collect()
}

fn has_line_break(s: &str) -> bool {
    s.contains(['\r', '\n'])
}

fn parse_addr(s: &str) -> Option<LettreAddress> {
    if s.chars().any(|c| c.is_control() || c.is_whitespace()) || s.contains(['<', '>', '"']) {
        return None;
    }
    s.parse().ok()
}

fn to_mailbox(a: &Address) -> crate::Result<Mailbox> {
    let addr = parse_addr(&a.addr)
        .ok_or_else(|| invalid(format!("invalid address: {}", snippet(&a.addr))))?;
    let name = match a.name.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(n) if n.chars().any(char::is_control) => {
            return Err(invalid(format!(
                "invalid display name for {}",
                snippet(&a.addr)
            )))
        }
        Some(n) => Some(n.to_string()),
    };
    Ok(Mailbox::new(name, addr))
}

fn uuid_v4() -> crate::Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| crate::Error::Internal(format!("random source: {e}")))?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    ))
}

const EN_MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// `20.11.2026 um 14:05 (UTC)` (de) or `20 Nov 2026 at 14:05 (UTC)` (en); `None` for a
/// timestamp `time` cannot represent.
fn format_date(ts: i64, lang: Lang) -> Option<String> {
    let d = OffsetDateTime::from_unix_timestamp(ts).ok()?;
    Some(match lang {
        Lang::De => format!(
            "{:02}.{:02}.{} um {:02}:{:02} (UTC)",
            d.day(),
            u8::from(d.month()),
            d.year(),
            d.hour(),
            d.minute()
        ),
        Lang::En => format!(
            "{} {} {} at {:02}:{:02} (UTC)",
            d.day(),
            EN_MONTHS[u8::from(d.month()) as usize - 1],
            d.year(),
            d.hour(),
            d.minute()
        ),
    })
}

pub(super) fn escape_html(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

fn html_lines(s: &str) -> String {
    escape_html(s).replace('\n', "<br>")
}

fn display_address(a: &Address) -> String {
    let name = a.name.as_deref().map(str::trim).unwrap_or("");
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    if name.is_empty() {
        format!("<{}>", a.addr)
    } else {
        name_and_address(Some(&name), Some(&a.addr)).unwrap_or(name)
    }
}

fn display_list(list: &[Address]) -> String {
    list.iter()
        .map(display_address)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Untrusted single-line text: control characters (CR/LF included) become spaces.
fn one_line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

fn forward_block(f: &ForwardContext, lang: Lang) -> String {
    let (title, subject, date, from, to) = match lang {
        Lang::De => (
            "-------- Weitergeleitete Nachricht --------",
            "Betreff",
            "Datum",
            "Von",
            "An",
        ),
        Lang::En => (
            "-------- Forwarded Message --------",
            "Subject",
            "Date",
            "From",
            "To",
        ),
    };
    let mut b = format!("{title}\n");
    b.push_str(&format!(
        "{subject}: {}\n",
        one_line(f.subject.as_deref().unwrap_or("")).trim()
    ));
    if let Some(d) = f.date.and_then(|d| format_date(d, lang)) {
        b.push_str(&format!("{date}: {d}\n"));
    }
    if let Some(a) = &f.from {
        b.push_str(&format!("{from}: {}\n", display_address(a)));
    }
    b.push_str(&format!("{to}: {}\n", display_list(&f.to)));
    if !f.cc.is_empty() {
        b.push_str(&format!("Cc: {}\n", display_list(&f.cc)));
    }
    b.push('\n');
    b.push_str(normalize_newlines(&f.text).trim_end_matches('\n'));
    b
}

fn quote_header(r: &ReplyContext, lang: Lang) -> String {
    let who = r.from.as_ref().map(display_address);
    let date = r.date.and_then(|d| format_date(d, lang));
    match lang {
        Lang::De => match (date, who) {
            (Some(d), Some(w)) => format!("Am {d} schrieb {w}:"),
            (None, Some(w)) => format!("{w} schrieb:"),
            (Some(d), None) => format!("Am {d} schrieb:"),
            (None, None) => "Ursprüngliche Nachricht:".to_string(),
        },
        Lang::En => match (date, who) {
            (Some(d), Some(w)) => format!("On {d}, {w} wrote:"),
            (None, Some(w)) => format!("{w} wrote:"),
            (Some(d), None) => format!("On {d}, someone wrote:"),
            (None, None) => "Original message:".to_string(),
        },
    }
}

fn quote_text(q: &str) -> String {
    normalize_newlines(q)
        .trim_end_matches('\n')
        .split('\n')
        .map(|l| {
            if l.is_empty() {
                ">".to_string()
            } else {
                format!("> {l}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A usable Content-ID: not empty, no whitespace, control characters or angle brackets, so
/// it cannot break out of `<cid>`.
pub(crate) fn valid_cid(cid: &str) -> bool {
    !cid.is_empty()
        && !cid
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '<' || c == '>')
}

/// A usable Content-ID and one of the allowed image types.
fn check_image(i: &InlineImage) -> crate::Result<()> {
    if !valid_cid(&i.cid) {
        return Err(invalid(format!(
            "invalid image content id: {}",
            snippet(&i.cid)
        )));
    }
    if !matches!(
        i.content_type.as_str(),
        "image/png" | "image/jpeg" | "image/gif"
    ) {
        return Err(invalid(format!(
            "unsupported image type: {}",
            snippet(&i.content_type)
        )));
    }
    Ok(())
}

pub fn compose(o: Outgoing, now: i64) -> crate::Result<Composed> {
    if has_line_break(&o.subject) {
        return Err(invalid("subject must not contain line breaks"));
    }
    if o.reply.is_some() && o.forward.is_some() {
        return Err(invalid("a message cannot be both a reply and a forward"));
    }
    let from = to_mailbox(&o.from)?;
    let domain = from.email.domain().to_string();
    let to: Vec<Mailbox> = o.to.iter().map(to_mailbox).collect::<crate::Result<_>>()?;
    let cc: Vec<Mailbox> = o.cc.iter().map(to_mailbox).collect::<crate::Result<_>>()?;
    let bcc: Vec<Mailbox> = o.bcc.iter().map(to_mailbox).collect::<crate::Result<_>>()?;
    if to.is_empty() && cc.is_empty() && bcc.is_empty() {
        return Err(invalid("at least one recipient is required"));
    }

    // Only the agent's own text may carry markup; signature, quote and forward block are literal.
    let super::markup::Rendered { mut html, mut text } =
        super::markup::render(&normalize_newlines(&o.text));
    let mut images: Vec<InlineImage> = Vec::new();
    if let Some(sig) = o.signature {
        for i in &sig.images {
            check_image(i)?;
        }
        images = sig.images;
        let st = normalize_newlines(&sig.text);
        if !st.trim().is_empty() {
            text.push_str("\n\n-- \n");
            text.push_str(st.trim_end());
        }
        match &sig.html {
            Some(h) if !h.trim().is_empty() => html.push_str(&format!("<div>{h}</div>\n")),
            _ if !st.trim().is_empty() => {
                html.push_str(&format!("<div>{}</div>\n", html_lines(st.trim_end())))
            }
            _ => {}
        }
    }
    // (In-Reply-To, References) of a reply whose parent has a usable Message-ID.
    let mut message_ids = None;
    if let Some(r) = &o.reply {
        let header = quote_header(r, o.lang);
        text.push_str("\n\n");
        text.push_str(&header);
        text.push('\n');
        let quoted = super::quote::tidy(&normalize_newlines(&r.quoted_text));
        text.push_str(&quote_text(&quoted));
        // type="cite" marks a quotation for Thunderbird and Apple Mail; the inline style draws
        // the bar in programs that only look at styles.
        html.push_str(&format!(
            "<p>{}</p>\n<blockquote type=\"cite\" style=\"margin:0 0 0 .8ex;border-left:2px solid #729fcf;padding-left:1ex\">{}</blockquote>\n",
            escape_html(&header),
            html_lines(&quoted)
        ));
        message_ids = r
            .message_id_header
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty() && !m.chars().any(|c| c.is_control() || c.is_whitespace()))
            .map(|m| {
                let id = if m.starts_with('<') {
                    m.to_string()
                } else {
                    format!("<{m}>")
                };
                let references = references_for_reply(
                    r.parent_references.as_deref(),
                    r.parent_in_reply_to.as_deref(),
                    &id,
                );
                (id, references)
            });
    }
    if let Some(f) = &o.forward {
        let block = forward_block(f, o.lang);
        text.push_str("\n\n");
        text.push_str(&block);
        html.push_str(&format!("<div>{}</div>\n", html_lines(&block)));
    }
    text.push('\n');
    let html = format!(
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"></head><body>\n{html}</body></html>\n"
    );

    let message_id = format!("<{}@{}>", uuid_v4()?, domain);
    let when = UNIX_EPOCH + Duration::from_secs(now.max(0) as u64);
    let mut b = Message::builder()
        .from(from)
        .subject(o.subject.as_str())
        .date(when)
        .message_id(Some(message_id.clone()));
    for m in to {
        b = b.to(m);
    }
    for m in cc {
        b = b.cc(m);
    }
    for m in bcc {
        b = b.bcc(m);
    }
    if let Some((id, references)) = message_ids {
        b = b.in_reply_to(id).references(references);
    }
    let body = if images.is_empty() {
        MultiPart::alternative_plain_html(text, html)
    } else {
        let mut related = MultiPart::related().singlepart(SinglePart::html(html));
        for i in images {
            let ct = ContentType::parse(&i.content_type).map_err(|_| {
                invalid(format!("invalid image type: {}", snippet(&i.content_type)))
            })?;
            related = related.singlepart(Attachment::new_inline(i.cid).body(i.data, ct));
        }
        MultiPart::alternative()
            .singlepart(SinglePart::plain(text))
            .multipart(related)
    };
    let body = if o.attachments.is_empty() {
        body
    } else {
        let mut mixed = MultiPart::mixed().multipart(body);
        for (n, f) in o.attachments.into_iter().enumerate() {
            let ct = ContentType::parse(&f.content_type).unwrap_or_else(|_| {
                ContentType::parse("application/octet-stream").expect("valid content type")
            });
            let name = attachment_file_name(&f.filename, n as i64 + 1, o.lang);
            mixed = mixed.singlepart(Attachment::new(name).body(f.data, ct));
        }
        mixed
    };
    let msg = b
        .multipart(body)
        .map_err(|e| invalid(format!("cannot build message: {e}")))?;

    // Exactly what lettre delivers to (same parsed values as the headers).
    let mut envelope_recipients: Vec<String> = Vec::new();
    for addr in msg.envelope().to() {
        let addr = addr.to_string();
        if !envelope_recipients
            .iter()
            .any(|e| e.eq_ignore_ascii_case(&addr))
        {
            envelope_recipients.push(addr);
        }
    }
    Ok(Composed {
        message_id_header: message_id,
        // lettre drops the Bcc header from the formatted message by default.
        bytes: msg.formatted(),
        envelope_recipients,
    })
}

pub fn reply_subject(original: Option<&str>) -> String {
    let s = one_line(original.unwrap_or(""));
    let s = s.trim();
    let l = s.to_lowercase();
    if l.starts_with("re:") || l.starts_with("aw:") {
        s.to_string()
    } else {
        format!("Re: {s}")
    }
}

pub fn forward_subject(original: Option<&str>, lang: Lang) -> String {
    let s = one_line(original.unwrap_or(""));
    let s = s.trim();
    let l = s.to_lowercase();
    if l.starts_with("wg:") || l.starts_with("fwd:") || l.starts_with("fw:") {
        s.to_string()
    } else {
        let prefix = match lang {
            Lang::De => "WG: ",
            Lang::En => "Fwd: ",
        };
        format!("{prefix}{s}")
    }
}

const MAX_FILE_NAME_CHARS: usize = 150;

/// A file name that is safe in a header: control characters, quotes and path separators
/// become `_`, trimmed, empty -> `anhang-{id}` (de) / `attachment-{id}` (en), at most 150 chars
/// (the extension is kept).
pub fn attachment_file_name(name: &str, id: i64, lang: Lang) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '"' | '/' | '\\') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        return match lang {
            Lang::De => format!("anhang-{id}"),
            Lang::En => format!("attachment-{id}"),
        };
    }
    let chars: Vec<char> = cleaned.chars().collect();
    if chars.len() <= MAX_FILE_NAME_CHARS {
        return cleaned.to_string();
    }
    let ext_start = chars
        .iter()
        .rposition(|&c| c == '.')
        .filter(|&i| chars.len() - i <= 20 && i > 0)
        .unwrap_or(chars.len());
    let ext: String = chars[ext_start..].iter().collect();
    let keep = MAX_FILE_NAME_CHARS - ext.chars().count();
    let stem: String = chars[..ext_start.min(keep)].iter().collect();
    format!("{stem}{ext}")
}

pub fn reply_recipients(
    original_from: Option<&Address>,
    original_to: &[Address],
    original_cc: &[Address],
    own: &str,
    reply_all: bool,
) -> (Vec<Address>, Vec<Address>) {
    let to: Vec<Address> = original_from.into_iter().cloned().collect();
    let mut cc: Vec<Address> = Vec::new();
    if reply_all {
        let known = |list: &[Address], a: &Address| {
            list.iter().any(|x| x.addr.eq_ignore_ascii_case(&a.addr))
        };
        for a in original_to.iter().chain(original_cc) {
            if !a.addr.eq_ignore_ascii_case(own) && !known(&to, a) && !known(&cc, a) {
                cc.push(a.clone());
            }
        }
    }
    (to, cc)
}

/// RFC 5322 specials: a display name containing one is written as a quoted-string.
const SPECIALS: &[char] = &[
    '(', ')', '<', '>', '[', ']', ':', ';', '@', '\\', ',', '.', '"',
];

/// The display name as written before the angle brackets: a whole quoted-string loses its
/// quotes and backslash escapes, anything else is kept as written.
fn display_name(raw: &str) -> String {
    unquote(raw).unwrap_or_else(|| raw.to_string())
}

/// The content of `raw` if it is exactly one quoted-string, `None` otherwise.
fn unquote(raw: &str) -> Option<String> {
    let inner = raw.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            // A trailing lone backslash escapes the closing quote: not a quoted-string.
            '\\' => out.push(chars.next()?),
            '"' => return None,
            c => out.push(c),
        }
    }
    Some(out)
}

fn parse_one(raw: &str) -> Option<Address> {
    if raw.chars().any(char::is_control) {
        return None;
    }
    let raw = raw.trim();
    let (name, addr) = match (raw.rfind('<'), raw.ends_with('>')) {
        (Some(lt), true) => {
            let name = display_name(raw[..lt].trim());
            (
                (!name.is_empty()).then_some(name),
                raw[lt + 1..raw.len() - 1].trim(),
            )
        }
        _ => (None, raw),
    };
    let parsed = parse_addr(addr)?;
    if name
        .as_deref()
        .is_some_and(|n| n.chars().any(char::is_control))
    {
        return None;
    }
    Some(Address {
        name,
        addr: parsed.to_string(),
    })
}

/// Parses `a@b`, `Name <a@b>` entries. The real address is the one in the
/// angle brackets, so `"x@y" <evil@z>` is `evil@z`.
pub fn parse_recipients(list: &[String]) -> crate::Result<Vec<Address>> {
    list.iter()
        .map(|raw| {
            parse_one(raw)
                .ok_or_else(|| invalid(format!("invalid recipient address: {}", snippet(raw))))
        })
        .collect()
}

/// The address as a recipient string that `parse_recipients` reads back.
/// A name with an RFC 5322 special is written as a quoted-string, so commas, quotes and
/// backslashes survive the round trip; other names stay as they are.
pub(crate) fn recipient_string(a: &Address) -> String {
    match &a.name {
        Some(n) if n.contains(SPECIALS) => {
            let escaped = n.replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{escaped}\" <{}>", a.addr)
        }
        Some(n) => format!("{n} <{}>", a.addr),
        None => a.addr.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_date_cases() {
        assert_eq!(
            format_date(1_700_000_000, Lang::De).as_deref(),
            Some("14.11.2023 um 22:13 (UTC)")
        );
        assert_eq!(
            format_date(-86_400, Lang::De).as_deref(),
            Some("31.12.1969 um 00:00 (UTC)")
        );
        assert_eq!(format_date(i64::MAX, Lang::De), None);
        assert_eq!(
            format_date(1_700_000_000, Lang::En).as_deref(),
            Some("14 Nov 2023 at 22:13 (UTC)")
        );
        assert_eq!(
            format_date(-86_400, Lang::En).as_deref(),
            Some("31 Dec 1969 at 00:00 (UTC)")
        );
        assert_eq!(format_date(i64::MAX, Lang::En), None);
    }

    #[test]
    fn quote_header_cases() {
        let r = |date, from| ReplyContext {
            message_id_header: None,
            parent_references: None,
            parent_in_reply_to: None,
            date,
            from,
            quoted_text: String::new(),
        };
        let a = || Some(addr(Some("Anna"), "anna@y.com"));
        let d = Some(1_700_000_000);
        assert_eq!(
            quote_header(&r(d, a()), Lang::En),
            "On 14 Nov 2023 at 22:13 (UTC), Anna <anna@y.com> wrote:"
        );
        assert_eq!(
            quote_header(&r(None, a()), Lang::En),
            "Anna <anna@y.com> wrote:"
        );
        assert_eq!(
            quote_header(&r(d, None), Lang::En),
            "On 14 Nov 2023 at 22:13 (UTC), someone wrote:"
        );
        assert_eq!(quote_header(&r(None, None), Lang::En), "Original message:");
        assert_eq!(
            quote_header(&r(d, a()), Lang::De),
            "Am 14.11.2023 um 22:13 (UTC) schrieb Anna <anna@y.com>:"
        );
        assert_eq!(
            quote_header(&r(None, None), Lang::De),
            "Ursprüngliche Nachricht:"
        );
    }
    use crate::Error;
    use mail_parser::MimeHeaders;

    fn addr(name: Option<&str>, a: &str) -> Address {
        Address {
            name: name.map(str::to_string),
            addr: a.to_string(),
        }
    }

    fn base() -> Outgoing {
        Outgoing {
            from: addr(Some("Olli"), "me@example.org"),
            to: vec![addr(None, "a@x.com")],
            cc: vec![addr(None, "c@x.com")],
            bcc: vec![addr(None, "secret@x.com")],
            subject: "Hallo".into(),
            text: "Zeile 1\nZeile 2\n\nAbsatz <script>alert(1)</script>".into(),
            signature: Some(SignatureParts {
                text: "Olli".into(),
                html: Some("<b>Olli</b>".into()),
                images: vec![],
            }),
            reply: None,
            forward: None,
            attachments: vec![],
            lang: Lang::De,
        }
    }

    fn s(c: &Composed) -> String {
        String::from_utf8(c.bytes.clone()).unwrap()
    }

    fn decoded_parts(t: &str) -> (String, String) {
        let parsed = mail_parser::MessageParser::default()
            .parse(t.as_bytes())
            .unwrap();
        let crlf = |s: &str| s.replace("\r\n", "\n");
        (
            crlf(&parsed.body_text(0).unwrap()),
            crlf(&parsed.body_html(0).unwrap()),
        )
    }

    #[test]
    fn headers_and_bcc_only_in_envelope() {
        let c = compose(base(), 1_700_000_000).unwrap();
        let t = s(&c);
        for h in [
            "From:",
            "To:",
            "Cc:",
            "Subject:",
            "Date:",
            "Message-ID:",
            "MIME-Version:",
        ] {
            assert!(t.contains(h), "missing {h}\n{t}");
        }
        // A random Message-ID may contain "bcc"; only a header line counts.
        assert!(
            !t.lines().any(|l| l.to_lowercase().starts_with("bcc")),
            "{t}"
        );
        assert!(!t.contains("secret@x.com"), "{t}");
        assert!(c.envelope_recipients.contains(&"secret@x.com".to_string()));
        assert_eq!(c.envelope_recipients.len(), 3);
        assert!(
            c.message_id_header.starts_with('<') && c.message_id_header.ends_with("@example.org>")
        );
        assert!(t.contains(&c.message_id_header));
    }

    #[test]
    fn crlf_is_rejected() {
        let mut o = base();
        o.subject = "x\r\nBcc: evil@x.com".into();
        assert!(matches!(compose(o, 0), Err(Error::Invalid(_))));
        let mut o = base();
        o.to = vec![addr(None, "a@x.com\r\nBcc: evil@x.com")];
        assert!(matches!(compose(o, 0), Err(Error::Invalid(_))));
        let mut o = base();
        o.to = vec![addr(Some("x\nBcc: e@x.com"), "a@x.com")];
        assert!(matches!(compose(o, 0), Err(Error::Invalid(_))));
        assert!(matches!(
            parse_recipients(&["a@x.com\r\nBcc: e@x.com".into()]),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            parse_recipients(&["a@x.com\n".into()]),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn umlaut_subject_is_encoded() {
        let mut o = base();
        o.subject = "Grüße aus Wien".into();
        let t = s(&compose(o, 0).unwrap());
        assert!(t.contains("Subject: =?utf-8?"), "{t}");
        let parsed = mail_parser::MessageParser::default()
            .parse(t.as_bytes())
            .unwrap();
        assert_eq!(parsed.subject(), Some("Grüße aus Wien"));
    }

    #[test]
    fn text_and_html_parts_signature_above_quote() {
        let mut o = base();
        o.reply = Some(ReplyContext {
            message_id_header: Some("<orig@y.com>".into()),
            parent_references: None,
            parent_in_reply_to: None,
            date: Some(1_700_000_000),
            from: Some(addr(Some("Anna"), "anna@y.com")),
            quoted_text: "Hallo\nWelt".into(),
        });
        let c = compose(o, 1_700_000_100).unwrap();
        let t = s(&c);
        assert!(t.contains("multipart/alternative"));
        assert!(t.contains("In-Reply-To: <orig@y.com>"), "{t}");
        assert!(t.contains("References: <orig@y.com>"), "{t}");
        let (text, html) = decoded_parts(&t);
        let sig = text.find("\n-- \nOlli").expect("sig");
        let hdr = text
            .find("Am 14.11.2023 um 22:13 (UTC) schrieb Anna <anna@y.com>:")
            .expect("hdr");
        assert!(sig < hdr, "{text}");
        assert!(text.contains("> Hallo\n> Welt"), "{text}");
        let hs = html.find("<b>Olli</b>").expect("html sig");
        let hq = html.find("<blockquote ").expect("quote");
        assert!(hs < hq, "{html}");
        assert!(html.contains("Zeile 1<br>Zeile 2"), "{html}");
    }

    #[test]
    fn the_quote_is_tidied_and_marked_as_a_citation() {
        let mut o = base();
        o.reply = Some(ReplyContext {
            message_id_header: None,
            parent_references: None,
            parent_in_reply_to: None,
            date: None,
            from: None,
            quoted_text:
                "Hallo\r\n\r\n\r\n\r\nPeter\r\n[cid:logo.png@01DC]\r\np@y.com<mailto:p@y.com>\r\n"
                    .into(),
        });
        let c = compose(o, 1_700_000_100).unwrap();
        let (text, html) = decoded_parts(&s(&c));
        assert!(text.contains("> Hallo\n>\n> Peter\n> p@y.com\n"), "{text}");
        assert!(
            html.contains("<blockquote type=\"cite\" style=\"margin:0 0 0 .8ex;border-left:2px solid #729fcf;padding-left:1ex\">Hallo<br><br>Peter<br>p@y.com</blockquote>"),
            "{html}"
        );
    }

    #[test]
    fn a_reply_carries_the_parents_references_header() {
        let mut o = base();
        o.reply = Some(ReplyContext {
            message_id_header: Some("<orig@y.com>".into()),
            parent_references: Some("<root@y.com> <mid@y.com>".into()),
            parent_in_reply_to: Some("<mid@y.com>".into()),
            date: None,
            from: None,
            quoted_text: String::new(),
        });
        let t = s(&compose(o, 0).unwrap());
        assert!(t.contains("In-Reply-To: <orig@y.com>"), "{t}");
        let parsed = mail_parser::MessageParser::default()
            .parse(t.as_bytes())
            .unwrap();
        let refs: Vec<&str> = parsed
            .references()
            .as_text_list()
            .unwrap()
            .iter()
            .map(|s| s.as_ref())
            .collect();
        assert_eq!(refs, ["root@y.com", "mid@y.com", "orig@y.com"]);
    }

    #[test]
    fn html_escapes_agent_text() {
        let mut o = base();
        o.signature = Some(SignatureParts {
            text: "a <b> & c".into(),
            html: None,
            images: vec![],
        });
        let t = s(&compose(o, 0).unwrap());
        let (text, html) = decoded_parts(&t);
        assert!(!html.contains("<script>"), "{html}");
        assert!(
            html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
            "{html}"
        );
        assert!(html.contains("<div>a &lt;b&gt; &amp; c</div>"), "{html}");
        assert!(text.contains("<script>alert(1)</script>"));
    }

    #[test]
    fn agent_text_markup_is_formatted_in_html_and_removed_from_plain() {
        let mut o = base();
        o.text = "# Angebot\n\nDas ist **wichtig** und *dringend*, <u>bitte</u> lesen.\n2 * 3 * 4"
            .into();
        let (text, html) = decoded_parts(&s(&compose(o, 0).unwrap()));
        assert!(html.contains("<h1>Angebot</h1>"), "{html}");
        assert!(
            html.contains(
                "<p>Das ist <strong>wichtig</strong> und <em>dringend</em>, <u>bitte</u> lesen.<br>2 * 3 * 4</p>"
            ),
            "{html}"
        );
        assert!(
            text.starts_with("Angebot\n\nDas ist wichtig und dringend, bitte lesen.\n2 * 3 * 4"),
            "{text}"
        );
    }

    #[test]
    fn markup_in_signature_and_quote_stays_literal() {
        let mut o = base();
        o.text = "**ok**".into();
        o.signature = Some(SignatureParts {
            text: "*Olli* **GmbH**".into(),
            html: None,
            images: vec![],
        });
        o.reply = Some(ReplyContext {
            message_id_header: None,
            parent_references: None,
            parent_in_reply_to: None,
            date: None,
            from: None,
            quoted_text: "# alt\n**fremd** <u>x</u>".into(),
        });
        let (text, html) = decoded_parts(&s(&compose(o, 0).unwrap()));
        assert!(html.contains("<strong>ok</strong>"), "{html}");
        assert!(html.contains("*Olli* **GmbH**"), "{html}");
        assert!(
            html.contains("# alt<br>**fremd** &lt;u&gt;x&lt;/u&gt;"),
            "{html}"
        );
        assert!(!html.contains("<h1>"), "{html}");
        assert!(text.contains("*Olli* **GmbH**"), "{text}");
        assert!(text.contains("> # alt\n> **fremd** <u>x</u>"), "{text}");
    }

    #[test]
    fn markup_in_a_forwarded_mail_stays_literal() {
        let mut o = base();
        o.text = "*siehe unten*".into();
        let mut f = fwd();
        f.text = "# alt\n**fremd**".into();
        o.forward = Some(f);
        let (text, html) = decoded_parts(&s(&compose(o, 0).unwrap()));
        assert!(html.contains("<em>siehe unten</em>"), "{html}");
        assert!(html.contains("# alt<br>**fremd**"), "{html}");
        assert!(!html.contains("<strong>"), "{html}");
        assert!(text.starts_with("siehe unten\n"), "{text}");
        assert!(text.contains("# alt\n**fremd**"), "{text}");
    }

    #[test]
    fn reply_subject_cases() {
        assert_eq!(reply_subject(None), "Re: ");
        assert_eq!(reply_subject(Some("AW: x")), "AW: x");
        assert_eq!(reply_subject(Some("Re: x")), "Re: x");
        assert_eq!(reply_subject(Some("re: x")), "re: x");
        assert_eq!(reply_subject(Some("x")), "Re: x");
    }

    #[test]
    fn reply_subject_is_one_line() {
        let subject = reply_subject(Some(
            "Angebot
Nr. 5",
        ));
        assert_eq!(subject, "Re: Angebot Nr. 5");
        let mut o = base();
        o.subject = subject;
        assert!(compose(o, 0).is_ok());
    }

    #[test]
    fn reply_recipients_cases() {
        let from = addr(Some("Anna"), "Anna@y.com");
        let to = vec![addr(None, "me@example.org"), addr(None, "b@y.com")];
        let cc = vec![
            addr(None, "B@y.com"),
            addr(None, "anna@y.com"),
            addr(None, "d@y.com"),
        ];
        let (t, c) = reply_recipients(Some(&from), &to, &cc, "ME@example.org", false);
        assert_eq!(t, vec![from.clone()]);
        assert!(c.is_empty());
        let (t, c) = reply_recipients(Some(&from), &to, &cc, "ME@example.org", true);
        assert_eq!(t, vec![from.clone()]);
        let got: Vec<&str> = c.iter().map(|a| a.addr.as_str()).collect();
        assert_eq!(got, vec!["b@y.com", "d@y.com"]);
        let (t, c) = reply_recipients(None, &to, &cc, "me@example.org", false);
        assert!(t.is_empty() && c.is_empty());
    }

    #[test]
    fn display_name_trick_uses_real_address() {
        let r = parse_recipients(&[
            "\"buchhaltung@firma.at\" <evil@x.com>".into(),
            "Anna <anna@y.com>".into(),
            "plain@z.org".into(),
        ])
        .unwrap();
        assert_eq!(r[0].addr, "evil@x.com");
        assert_eq!(r[1].addr, "anna@y.com");
        assert_eq!(r[1].name.as_deref(), Some("Anna"));
        assert_eq!(r[2].addr, "plain@z.org");
    }

    #[test]
    fn a_quoted_display_name_survives_the_draft_round_trip() {
        let a = addr(Some("Max \"Chef\""), "max@x.de");
        let s = recipient_string(&a);
        assert_eq!(s, r#""Max \"Chef\"" <max@x.de>"#);
        assert_eq!(parse_recipients(&[s]).unwrap(), vec![a]);
    }

    #[test]
    fn names_with_specials_are_quoted_plain_names_are_not() {
        assert_eq!(
            recipient_string(&addr(Some("Doe, John"), "j@x.de")),
            r#""Doe, John" <j@x.de>"#
        );
        assert_eq!(
            recipient_string(&addr(Some(r"a\b"), "x@y.de")),
            r#""a\\b" <x@y.de>"#
        );
        assert_eq!(
            recipient_string(&addr(Some("Anna Muster"), "a@x.de")),
            "Anna Muster <a@x.de>"
        );
        assert_eq!(
            recipient_string(&addr(Some("Ölmüller GmbH"), "o@x.de")),
            "Ölmüller GmbH <o@x.de>"
        );
        assert_eq!(recipient_string(&addr(None, "a@x.de")), "a@x.de");
        for a in [
            addr(Some("Doe, John"), "j@x.de"),
            addr(Some(r"a\b"), "x@y.de"),
        ] {
            assert_eq!(parse_recipients(&[recipient_string(&a)]).unwrap(), vec![a]);
        }
    }

    #[test]
    fn only_a_whole_quoted_string_is_unquoted() {
        let name = |raw: &str| {
            parse_recipients(&[raw.to_string()]).unwrap()[0]
                .name
                .clone()
        };
        assert_eq!(
            name(r#""Max \"Chef\"" <max@x.de>"#).as_deref(),
            Some(r#"Max "Chef""#)
        );
        assert_eq!(
            name(r#"Max "Chef" <max@x.de>"#).as_deref(),
            Some(r#"Max "Chef""#)
        );
        assert_eq!(
            name(r#""Anna" Muster <a@x.de>"#).as_deref(),
            Some(r#""Anna" Muster"#)
        );
        assert_eq!(name(r#""" <a@x.de>"#), None);
        let r = parse_recipients(&[r#""eva@x.de" <mallory@evil.example>"#.into()]).unwrap();
        assert_eq!(
            (r[0].name.as_deref(), r[0].addr.as_str()),
            (Some("eva@x.de"), "mallory@evil.example")
        );
    }

    #[test]
    fn parse_recipients_rejects_bad_input() {
        for bad in ["", "  ", "nonsense", "a@", "<>"] {
            assert!(
                matches!(parse_recipients(&[bad.into()]), Err(Error::Invalid(_))),
                "{bad}"
            );
        }
        let long = "x".repeat(500);
        let Err(Error::Invalid(m)) = parse_recipients(&[long]) else {
            panic!()
        };
        assert!(m.len() < 200, "{m}");
    }

    #[test]
    fn envelope_uses_parsed_spelling() {
        let mut o = base();
        o.to = vec![addr(None, "Max@Bücher.DE")];
        o.cc = vec![addr(None, "max@bücher.de")];
        o.bcc = vec![];
        let c = compose(o, 0).unwrap();
        let parsed = parse_recipients(&["Max@Bücher.DE".into()]).unwrap();
        assert_eq!(
            c.envelope_recipients.len(),
            1,
            "{:?}",
            c.envelope_recipients
        );
        assert_eq!(c.envelope_recipients[0], parsed[0].addr);
        let lettre_addr: lettre::Address = "Max@Bücher.DE".parse().unwrap();
        assert_eq!(c.envelope_recipients[0], lettre_addr.to_string());
    }

    #[test]
    fn empty_signature_has_no_separator() {
        let mut o = base();
        o.signature = Some(SignatureParts {
            text: " 
 "
            .into(),
            html: None,
            images: vec![],
        });
        let (text, _) = decoded_parts(&s(&compose(o, 0).unwrap()));
        assert!(!text.contains("-- "), "{text}");
    }

    #[test]
    fn bcc_only_message() {
        let mut o = base();
        o.to = vec![];
        o.cc = vec![];
        let c = compose(o, 0).unwrap();
        let t = s(&c);
        assert!(
            !t.contains(
                "
To:"
            ) && !t.contains(
                "
Cc:"
            ),
            "{t}"
        );
        assert!(!t.contains("secret@x.com"));
        assert_eq!(c.envelope_recipients, vec!["secret@x.com".to_string()]);
    }

    #[test]
    fn tricky_display_name_is_quoted() {
        let mut o = base();
        o.to = vec![addr(Some("Doe, \"J\" <evil@x.com>"), "a@x.com")];
        let c = compose(o, 0).unwrap();
        let parsed = mail_parser::MessageParser::default()
            .parse(&c.bytes)
            .unwrap();
        let to = parsed.to().unwrap().as_list().unwrap();
        assert_eq!(to.len(), 1);
        assert_eq!(to[0].address(), Some("a@x.com"));
        assert_eq!(to[0].name(), Some("Doe, \"J\" <evil@x.com>"));
        assert!(!c.envelope_recipients.iter().any(|e| e.contains("evil")));
    }

    const PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 1, 2, 255, 254, 13, 10,
    ];

    fn image(cid: &str, ct: &str, data: &[u8]) -> InlineImage {
        InlineImage {
            cid: cid.into(),
            content_type: ct.into(),
            data: data.to_vec(),
        }
    }

    fn with_images(images: Vec<InlineImage>) -> Outgoing {
        let mut o = base();
        o.signature = Some(SignatureParts {
            text: "Olli".into(),
            html: Some("<b>Olli</b><img src=\"cid:logo\">".into()),
            images,
        });
        o
    }

    #[test]
    fn signature_images_become_a_related_html_part() {
        let o = with_images(vec![
            image("logo", "image/png", PNG),
            image("b2", "image/jpeg", b"JPEGDATA"),
        ]);
        let c = compose(o, 1_700_000_000).unwrap();
        let t = s(&c);
        assert!(t.contains("multipart/related"), "{t}");
        assert!(t.contains("Content-ID: <logo>"), "{t}");
        assert!(t.contains("Content-ID: <b2>"), "{t}");
        let m = mail_parser::MessageParser::default()
            .parse(&c.bytes)
            .unwrap();
        let html = m.body_html(0).unwrap().into_owned();
        assert!(html.contains("cid:logo"), "{html}");
        let logo = m
            .attachments()
            .find(|p| p.content_id() == Some("<logo>") || p.content_id() == Some("logo"))
            .expect("inline logo part");
        assert_eq!(logo.contents(), PNG);
        assert_eq!(
            logo.content_type().map(|c| c.ctype().to_string()),
            Some("image".to_string())
        );
        assert_eq!(logo.content_type().and_then(|c| c.subtype()), Some("png"));
        assert!(logo.content_disposition().is_some_and(|d| d.is_inline()));
        let b2 = m
            .attachments()
            .find(|p| p.content_id() == Some("<b2>") || p.content_id() == Some("b2"))
            .expect("second image");
        assert_eq!(b2.contents(), b"JPEGDATA");
        // The text part does not depend on the images.
        let plain = compose(with_images(vec![]), 1_700_000_000).unwrap();
        assert_eq!(decoded_parts(&t).0, decoded_parts(&s(&plain)).0);
    }

    #[test]
    fn without_images_the_structure_stays_alternative_only() {
        let t = s(&compose(with_images(vec![]), 0).unwrap());
        assert!(!t.contains("multipart/related"), "{t}");
        assert!(!t.contains("Content-ID"), "{t}");
    }

    #[test]
    fn a_cid_without_an_image_is_left_alone() {
        let o = with_images(vec![image("other", "image/gif", b"GIF89a")]);
        let t = s(&compose(o, 0).unwrap());
        let (_, html) = decoded_parts(&t);
        assert!(html.contains("cid:logo"), "{html}");
        assert!(t.contains("Content-ID: <other>"), "{t}");
    }

    #[test]
    fn a_bad_content_id_or_type_is_invalid() {
        for cid in ["", "a b", "a>b", "a\r\nX: y"] {
            let o = with_images(vec![image(cid, "image/png", PNG)]);
            assert!(matches!(compose(o, 0), Err(Error::Invalid(_))), "{cid:?}");
        }
        let o = with_images(vec![image("x", "text/html", PNG)]);
        assert!(matches!(compose(o, 0), Err(Error::Invalid(_))));
    }

    fn fwd() -> ForwardContext {
        ForwardContext {
            subject: Some("Rechnung 42".into()),
            date: Some(1_700_000_000),
            from: Some(addr(Some("Anna"), "anna@y.com")),
            to: vec![addr(None, "me@example.org"), addr(Some("Bob"), "bob@y.com")],
            cc: vec![],
            text: "Original <script>x</script>\nZeile 2".into(),
        }
    }

    fn file(name: &str, ct: &str, data: &[u8]) -> FileAttachment {
        FileAttachment {
            filename: name.into(),
            content_type: ct.into(),
            data: data.to_vec(),
        }
    }

    #[test]
    fn forward_subject_cases() {
        let de = |s| forward_subject(s, Lang::De);
        assert_eq!(de(None), "WG: ");
        assert_eq!(de(Some("x")), "WG: x");
        assert_eq!(de(Some("WG: x")), "WG: x");
        assert_eq!(de(Some("Fwd: x")), "Fwd: x");
        assert_eq!(de(Some("fw: x")), "fw: x");
        assert!(!has_line_break(&de(Some("a\r\nBcc: e@x.com"))));
        let en = |s| forward_subject(s, Lang::En);
        assert_eq!(en(None), "Fwd: ");
        assert_eq!(en(Some("x")), "Fwd: x");
        assert_eq!(en(Some("WG: x")), "WG: x");
        assert_eq!(en(Some("Fwd: x")), "Fwd: x");
        assert_eq!(en(Some("fw: x")), "fw: x");
        assert!(!has_line_break(&en(Some("a\r\nBcc: e@x.com"))));
    }

    #[test]
    fn forward_block_layout_en() {
        let mut o = base();
        o.lang = Lang::En;
        let mut f = fwd();
        f.cc = vec![addr(None, "c@y.com")];
        o.forward = Some(f);
        let (text, _) = decoded_parts(&s(&compose(o, 1_700_000_100).unwrap()));
        let block = "\n\n-------- Forwarded Message --------\nSubject: Rechnung 42\nDate: 14 Nov 2023 at 22:13 (UTC)\nFrom: Anna <anna@y.com>\nTo: <me@example.org>, Bob <bob@y.com>\nCc: <c@y.com>\n\nOriginal <script>x</script>\nZeile 2\n";
        assert!(text.ends_with(block), "{text}");
    }

    #[test]
    fn forward_block_layout() {
        let mut o = base();
        o.forward = Some(fwd());
        let t = s(&compose(o.clone(), 1_700_000_100).unwrap());
        assert!(!t.contains("In-Reply-To"), "{t}");
        let (text, html) = decoded_parts(&t);
        let block = "\n\n-------- Weitergeleitete Nachricht --------\nBetreff: Rechnung 42\nDatum: 14.11.2023 um 22:13 (UTC)\nVon: Anna <anna@y.com>\nAn: <me@example.org>, Bob <bob@y.com>\n\nOriginal <script>x</script>\nZeile 2\n";
        assert!(text.ends_with(block), "{text}");
        let sig = text.find("\n-- \nOlli").expect("sig");
        assert!(
            sig < text.find("-------- Weitergeleitete").unwrap(),
            "{text}"
        );
        assert!(!text.contains("\nCc:"), "{text}");
        assert!(!html.contains("<script>"), "{html}");
        assert!(
            html.contains("Original &lt;script&gt;x&lt;/script&gt;<br>Zeile 2"),
            "{html}"
        );
        assert!(
            html.find("<b>Olli</b>").unwrap() < html.find("Weitergeleitete Nachricht").unwrap()
        );
        let mut f = fwd();
        f.cc = vec![addr(None, "c@y.com")];
        o.forward = Some(f);
        let (text, _) = decoded_parts(&s(&compose(o, 0).unwrap()));
        assert!(text.contains("\nCc: <c@y.com>\n\nOriginal"), "{text}");
    }

    #[test]
    fn forward_and_reply_are_exclusive() {
        let mut o = base();
        o.forward = Some(fwd());
        o.reply = Some(ReplyContext {
            message_id_header: None,
            parent_references: None,
            parent_in_reply_to: None,
            date: None,
            from: None,
            quoted_text: "x".into(),
        });
        assert!(matches!(compose(o, 0), Err(Error::Invalid(_))));
    }

    #[test]
    fn attachments_become_attachment_parts() {
        let mut o = base();
        o.attachments = vec![
            file("Bericht.pdf", "application/pdf", b"%PDF-1"),
            file("Übersicht für März.txt", "text/plain", b"hi"),
            file("x.bin", "not a type", &[0, 1, 255]),
        ];
        let c = compose(o, 0).unwrap();
        let t = s(&c);
        assert!(t.contains("multipart/mixed"), "{t}");
        let m = mail_parser::MessageParser::default()
            .parse(&c.bytes)
            .unwrap();
        let atts: Vec<_> = m.attachments().collect();
        assert_eq!(atts.len(), 3);
        assert_eq!(atts[0].attachment_name(), Some("Bericht.pdf"));
        assert_eq!(atts[0].contents(), b"%PDF-1");
        assert!(atts[0]
            .content_disposition()
            .is_some_and(|d| !d.is_inline()));
        assert_eq!(atts[1].attachment_name(), Some("Übersicht für März.txt"));
        assert!(!t.contains("Übersicht"), "name must be encoded");
        assert_eq!(
            atts[2].content_type().and_then(|c| c.subtype()),
            Some("octet-stream")
        );
        assert_eq!(atts[2].contents(), &[0, 1, 255]);
        let (text, _) = decoded_parts(&t);
        assert!(text.contains("Zeile 1"));
        // A random boundary or Message-ID may contain "bcc"; only a header line counts.
        assert!(
            !t.lines().any(|l| l.to_lowercase().starts_with("bcc")),
            "{t}"
        );
        assert!(!t.contains("secret@x.com"));
    }

    #[test]
    fn hostile_filename_makes_no_header() {
        let mut o = base();
        o.attachments = vec![file("a\r\nBcc: evil@x.com\".txt", "text/plain", b"x")];
        let c = compose(o, 0).unwrap();
        let t = s(&c);
        assert!(
            !t.lines().any(|l| l.to_lowercase().starts_with("bcc")),
            "{t}"
        );
        let m = mail_parser::MessageParser::default()
            .parse(&c.bytes)
            .unwrap();
        assert_eq!(m.attachments().count(), 1);
    }

    #[test]
    fn images_and_files_nest_correctly() {
        let mut o = with_images(vec![image("logo", "image/png", PNG)]);
        o.forward = Some(fwd());
        o.attachments = vec![
            file("a.pdf", "application/pdf", b"A"),
            file("b.pdf", "application/pdf", b"B"),
        ];
        let c = compose(o, 0).unwrap();
        let m = mail_parser::MessageParser::default()
            .parse(&c.bytes)
            .unwrap();
        // mixed > (alternative > (plain, related > (html, png))) + 2 files
        assert_eq!(m.attachments().count(), 3);
        let t = s(&c);
        assert!(t.contains("multipart/mixed") && t.contains("multipart/related"));
        let named: Vec<_> = m
            .attachments()
            .filter_map(|p| p.attachment_name())
            .collect();
        assert_eq!(named, vec!["a.pdf", "b.pdf"]);
        assert!(m.body_html(0).unwrap().contains("cid:logo"));
    }

    #[test]
    fn attachment_file_name_cases() {
        assert_eq!(
            attachment_file_name("a/b\\c\"d\r\ne.pdf", 1, Lang::De),
            "a_b_c_d__e.pdf"
        );
        assert_eq!(attachment_file_name("  ", 7, Lang::De), "anhang-7");
        assert_eq!(attachment_file_name("  ", 7, Lang::En), "attachment-7");
        let long = format!("{}.docx", "n".repeat(300));
        let r = attachment_file_name(&long, 1, Lang::De);
        assert_eq!(r.chars().count(), 150);
        assert!(r.ends_with(".docx"));
        assert_eq!(
            attachment_file_name("report.pdf", 1, Lang::De),
            "report.pdf"
        );
    }
}
