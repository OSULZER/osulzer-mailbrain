//! Pure mapping from IMAP protocol types (async-imap / imap-proto) to the mail model.

use async_imap::imap_proto::{
    Address as ProtoAddress, AttributeValue, BodyContentCommon, BodyParams, BodyStructure,
    ContentEncoding, MailboxDatum, MessageSection, NameAttribute, Response, SectionPath,
};
use async_imap::types::Flag;
use mail_parser::MessageParser;

use crate::db::folders::FolderRole;
use crate::mail::model::{Address, PartInfo, RemoteFolder, RemoteHeader, SpecialUse};
use crate::mail::refs;

/// Decodes an IMAP mailbox name (modified UTF-7, RFC 3501 5.1.3) to UTF-8.
/// Malformed shifted sequences are kept verbatim.
pub fn decode_mutf7(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(end) = after.find('-') else {
            out.push_str(&rest[i..]);
            return out;
        };
        let enc = &after[..end];
        if enc.is_empty() {
            out.push('&');
        } else if let Some(text) = decode_utf16_base64(enc) {
            out.push_str(&text);
        } else {
            out.push_str(&rest[i..i + end + 2]);
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

fn decode_utf16_base64(enc: &str) -> Option<String> {
    let mut bits = 0u32;
    let mut nbits = 0u32;
    let mut bytes = Vec::new();
    for c in enc.chars() {
        let v = match c {
            'A'..='Z' => c as u32 - 'A' as u32,
            'a'..='z' => c as u32 - 'a' as u32 + 26,
            '0'..='9' => c as u32 - '0' as u32 + 52,
            '+' => 62,
            ',' => 63,
            _ => return None,
        };
        bits = (bits << 6) | v;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            bytes.push((bits >> nbits) as u8);
            bits &= (1 << nbits) - 1;
        }
    }
    if bytes.len() % 2 != 0 || bits != 0 {
        return None;
    }
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_be_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16(&units).ok()
}

/// Decodes RFC 2047 encoded words in a header value; invalid UTF-8 is replaced lossily.
pub fn decode_header_text(raw: &[u8]) -> String {
    let mut msg = b"Subject: ".to_vec();
    msg.extend_from_slice(raw);
    msg.extend_from_slice(b"\r\n\r\n");
    MessageParser::default()
        .parse(&msg)
        .and_then(|m| m.subject().map(str::to_owned))
        .unwrap_or_else(|| String::from_utf8_lossy(raw).into_owned())
}

/// Parses an RFC 5322 date into a Unix timestamp.
pub fn parse_date(raw: &[u8]) -> Option<i64> {
    let mut msg = b"Date: ".to_vec();
    msg.extend_from_slice(raw);
    msg.extend_from_slice(b"\r\n\r\n");
    MessageParser::default()
        .parse(&msg)?
        .date()
        .map(|d| d.to_timestamp())
}

/// Parses an IMAP INTERNALDATE (`dd-Mon-yyyy hh:mm:ss +zzzz`, the day may be space-padded).
pub fn parse_internal_date(raw: &str) -> Option<i64> {
    parse_date(raw.trim().replacen('-', " ", 2).as_bytes())
}

pub fn map_addresses(list: Option<&Vec<ProtoAddress<'_>>>) -> Vec<Address> {
    list.into_iter()
        .flatten()
        .filter_map(|a| {
            // Entries without a host are group markers, not mailboxes.
            let mailbox = String::from_utf8_lossy(a.mailbox.as_deref()?).into_owned();
            let host = String::from_utf8_lossy(a.host.as_deref()?).into_owned();
            let name = a
                .name
                .as_deref()
                .map(decode_header_text)
                .filter(|n| !n.is_empty());
            Some(Address {
                name,
                addr: format!("{mailbox}@{host}"),
            })
        })
        .collect()
}

pub fn flag_str(f: &Flag<'_>) -> String {
    match f {
        Flag::Seen => "\\Seen".into(),
        Flag::Answered => "\\Answered".into(),
        Flag::Flagged => "\\Flagged".into(),
        Flag::Deleted => "\\Deleted".into(),
        Flag::Draft => "\\Draft".into(),
        Flag::Recent => "\\Recent".into(),
        Flag::MayCreate => "\\*".into(),
        Flag::Custom(c) => c.to_string(),
    }
}

/// Role and selectability of a LIST entry.
pub fn folder_role(name: &str, attrs: &[NameAttribute<'_>]) -> (Option<FolderRole>, bool) {
    let mut role = None;
    let mut selectable = true;
    for a in attrs {
        match a {
            NameAttribute::NoSelect => selectable = false,
            NameAttribute::Sent => role = Some(FolderRole::Sent),
            NameAttribute::Drafts => role = Some(FolderRole::Drafts),
            NameAttribute::Trash => role = Some(FolderRole::Trash),
            NameAttribute::Junk => role = Some(FolderRole::Junk),
            NameAttribute::Archive => role = Some(FolderRole::Archive),
            NameAttribute::Extension(e) if e.eq_ignore_ascii_case("\\NonExistent") => {
                selectable = false
            }
            _ => {}
        }
    }
    if name.eq_ignore_ascii_case("INBOX") {
        role = Some(FolderRole::Inbox);
    }
    (role, selectable)
}

/// The special-use flags a LIST entry carries that only Gmail gives a meaning.
pub fn special_use(attrs: &[NameAttribute<'_>]) -> Option<SpecialUse> {
    attrs.iter().find_map(|a| match a {
        NameAttribute::All => Some(SpecialUse::All),
        NameAttribute::Flagged => Some(SpecialUse::Flagged),
        NameAttribute::Extension(e) if e.eq_ignore_ascii_case("\\Important") => {
            Some(SpecialUse::Important)
        }
        _ => None,
    })
}

/// Gmail's folders: `\Important` and `\Flagged` are virtual views (every mail in them is
/// also elsewhere) and are not synced; `\All` is the archive, whatever its name, and is
/// synced last. Call only for a Gmail account, before `resolve_roles`.
pub fn gmail_folder_rules(folders: &mut [RemoteFolder]) {
    for f in folders {
        match f.special {
            Some(SpecialUse::Important | SpecialUse::Flagged) => {
                f.skip_sync = true;
                f.role = None;
                f.role_by_name = false;
            }
            Some(SpecialUse::All) => {
                f.role = Some(FolderRole::Archive);
                f.role_by_name = false;
                f.sync_last = true;
            }
            None => {}
        }
    }
}

/// The role a folder name suggests, from its last path segment (case-insensitive). Junk
/// and trash count only at top level or directly under INBOX (`Spam`, `INBOX.Spam`), so a
/// nested user folder like `Projekte/Spam` keeps its mails in the index.
pub fn name_role(path: &str, delimiter: Option<char>) -> Option<FolderRole> {
    const NAMES: [(FolderRole, &[&str]); 5] = [
        (
            FolderRole::Trash,
            &[
                "trash",
                "deleted",
                "deleted items",
                "deleted messages",
                "papierkorb",
                "gelöschte elemente",
                "gelöschte objekte",
            ],
        ),
        (FolderRole::Archive, &["archive", "archives", "archiv"]),
        (
            FolderRole::Sent,
            &[
                "sent",
                "sent items",
                "sent messages",
                "gesendet",
                "gesendete elemente",
                "gesendete objekte",
            ],
        ),
        (FolderRole::Drafts, &["drafts", "entwürfe"]),
        (FolderRole::Junk, &["junk", "spam", "junk-e-mail"]),
    ];
    let segments: Vec<&str> = match delimiter {
        Some(d) => path.split(d).collect(),
        None => path.split(['.', '/']).collect(),
    };
    let last = segments.last()?.to_lowercase();
    let role = NAMES
        .iter()
        .find(|(_, names)| names.contains(&last.as_str()))
        .map(|(role, _)| *role)?;
    let shallow = match segments.as_slice() {
        [_] => true,
        [parent, _] => parent.eq_ignore_ascii_case("INBOX"),
        _ => false,
    };
    match role {
        FolderRole::Junk | FolderRole::Trash if !shallow => None,
        r => Some(r),
    }
}

/// Fills in roles the server did not announce, from the folder names. Only selectable
/// folders count. A special-use role on any folder wins for that role; among several name
/// matches for one role the shortest path wins, then the alphabetically first.
pub fn resolve_roles(folders: &mut [RemoteFolder]) {
    let announced: Vec<FolderRole> = folders
        .iter()
        .filter(|f| f.selectable)
        .filter_map(|f| f.role)
        .collect();
    // role -> index of the best name match so far
    let mut best: Vec<(FolderRole, usize)> = Vec::new();
    for (i, f) in folders.iter().enumerate() {
        if !f.selectable || f.role.is_some() {
            continue;
        }
        let Some(role) = name_role(&f.path, f.delimiter) else {
            continue;
        };
        if announced.contains(&role) {
            continue;
        }
        let key = |j: usize| (folders[j].path.chars().count(), folders[j].path.as_str());
        match best.iter_mut().find(|(r, _)| *r == role) {
            Some((_, j)) if key(i) < key(*j) => *j = i,
            Some(_) => {}
            None => best.push((role, i)),
        }
    }
    for (role, i) in best {
        folders[i].role = Some(role);
        folders[i].role_by_name = true;
    }
}

fn param<'a>(params: &'a BodyParams<'_>, key: &str) -> Option<&'a str> {
    params
        .as_ref()?
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_ref())
}

fn encoding_str(e: &ContentEncoding<'_>) -> String {
    match e {
        ContentEncoding::SevenBit => "7bit".into(),
        ContentEncoding::EightBit => "8bit".into(),
        ContentEncoding::Binary => "binary".into(),
        ContentEncoding::Base64 => "base64".into(),
        ContentEncoding::QuotedPrintable => "quoted-printable".into(),
        ContentEncoding::Other(o) => o.to_ascii_lowercase(),
    }
}

/// Flattens a BODYSTRUCTURE into the leaf parts with their IMAP part numbers.
/// Encapsulated `message/rfc822` parts are listed as one part and not descended into.
pub fn flatten_structure(bs: &BodyStructure<'_>) -> Vec<PartInfo> {
    let mut out = Vec::new();
    walk(bs, "", &mut out);
    out
}

fn walk(bs: &BodyStructure<'_>, number: &str, out: &mut Vec<PartInfo>) {
    match bs {
        BodyStructure::Multipart { bodies, .. } => {
            for (i, b) in bodies.iter().enumerate() {
                let child = if number.is_empty() {
                    (i + 1).to_string()
                } else {
                    format!("{number}.{}", i + 1)
                };
                walk(b, &child, out);
            }
        }
        BodyStructure::Basic { common, other, .. }
        | BodyStructure::Text { common, other, .. }
        | BodyStructure::Message { common, other, .. } => {
            let number = if number.is_empty() { "1" } else { number };
            out.push(leaf(
                common,
                number,
                &encoding_str(&other.transfer_encoding),
                other.octets,
            ));
        }
    }
}

/// At most this many RFC 2231 continuation parts are read.
const MAX_PARAM_PARTS: usize = 64;

/// The value of an RFC 2231 parameter (`name*=charset'lang'pct`, or continuations `name*0`,
/// `name*0*`, ...), if the parameters carry one. Parts are joined in numeric order; a gap ends
/// the value. An unknown charset or invalid bytes decode lossily as UTF-8.
fn param_rfc2231(params: &BodyParams<'_>, name: &str) -> Option<String> {
    let mut parts: Vec<Option<(bool, &str)>> = vec![None; MAX_PARAM_PARTS];
    let mut single: Option<&str> = None;
    for (k, v) in params.as_ref()?.iter() {
        let Some(rest) = k
            .get(..name.len())
            .filter(|p| p.eq_ignore_ascii_case(name))
            .map(|_| &k[name.len()..])
            .and_then(|r| r.strip_prefix('*'))
        else {
            continue;
        };
        if rest.is_empty() {
            single = Some(v.as_ref());
            continue;
        }
        let (digits, encoded) = match rest.strip_suffix('*') {
            Some(d) => (d, true),
            None => (rest, false),
        };
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Some(slot) = digits.parse::<usize>().ok().and_then(|i| parts.get_mut(i)) {
            *slot = Some((encoded, v.as_ref()));
        }
    }

    let mut bytes = Vec::new();
    let mut charset = "";
    // Percent-decodes one encoded part; part 0 starts with `charset'lang'`.
    fn extended<'a>(raw: &'a str, first: bool, bytes: &mut Vec<u8>) -> Option<&'a str> {
        let mut cs = None;
        let mut value = raw;
        if first {
            let mut it = raw.splitn(3, '\'');
            if let (Some(c), Some(_lang), Some(rest)) = (it.next(), it.next(), it.next()) {
                cs = Some(c);
                value = rest;
            }
        }
        pct_decode(value, bytes);
        cs
    }
    if let Some(v) = single {
        charset = extended(v, true, &mut bytes).unwrap_or("");
    } else {
        let mut any = false;
        for (i, part) in parts.iter().enumerate() {
            let Some((encoded, v)) = part else { break };
            any = true;
            if *encoded {
                if let Some(c) = extended(v, i == 0, &mut bytes) {
                    charset = c;
                }
            } else {
                bytes.extend_from_slice(v.as_bytes());
            }
        }
        if !any {
            return None;
        }
    }
    Some(
        match encoding_rs::Encoding::for_label(charset.trim().as_bytes()) {
            Some(enc) => enc.decode_without_bom_handling(&bytes).0.into_owned(),
            None => String::from_utf8_lossy(&bytes).into_owned(),
        },
    )
}

fn pct_decode(s: &str, out: &mut Vec<u8>) {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
}

/// A parameter by name: the RFC 2231 form if present, else the plain one (RFC 2047 words
/// decoded). An RFC 2231 value that decodes to nothing but whitespace counts as absent, so the
/// plain parameter (and for a file name then the content type's `name`) is still tried.
fn param_value(params: &BodyParams<'_>, name: &str) -> Option<String> {
    param_rfc2231(params, name)
        .filter(|v| !v.trim().is_empty())
        .or_else(|| param(params, name).map(|f| decode_header_text(f.as_bytes())))
}

fn leaf(common: &BodyContentCommon<'_>, number: &str, encoding: &str, size: u32) -> PartInfo {
    let disposition = common.disposition.as_ref();
    let filename = disposition
        .and_then(|d| param_value(&d.params, "filename"))
        .or_else(|| param_value(&common.ty.params, "name"))
        .filter(|f| !f.is_empty());
    let is_attachment =
        filename.is_some() || disposition.is_some_and(|d| d.ty.eq_ignore_ascii_case("attachment"));
    PartInfo {
        part: number.to_string(),
        mime_type: format!("{}/{}", common.ty.ty, common.ty.subtype).to_ascii_lowercase(),
        charset: param(&common.ty.params, "charset").map(str::to_ascii_lowercase),
        encoding: Some(encoding.to_string()),
        size,
        filename,
        is_attachment,
        disposition: disposition.map(|d| d.ty.to_ascii_lowercase()),
    }
}

/// A LIST entry: the name as sent by the server (modified UTF-7) and the decoded folder.
pub fn map_list(r: &Response<'_>) -> Option<(String, RemoteFolder)> {
    let Response::MailboxData(MailboxDatum::List(l)) = r else {
        return None;
    };
    let path = decode_mutf7(&l.name);
    let (role, selectable) = folder_role(&path, &l.name_attributes);
    Some((
        l.name.to_string(),
        RemoteFolder {
            path,
            role,
            selectable,
            delimiter: l.delimiter.as_deref().and_then(|d| d.chars().next()),
            role_by_name: false,
            skip_sync: false,
            sync_last: false,
            special: special_use(&l.name_attributes),
        },
    ))
}

fn fetch_attrs<'r, 'a>(r: &'r Response<'a>) -> Option<&'r [AttributeValue<'a>]> {
    match r {
        Response::Fetch(_, attrs) => Some(attrs),
        _ => None,
    }
}

fn flags_of(attrs: &[AttributeValue<'_>]) -> Vec<String> {
    attrs
        .iter()
        .find_map(|a| match a {
            AttributeValue::Flags(f) => Some(
                f.iter()
                    .map(|s| flag_str(&Flag::from(s.as_ref())))
                    .collect(),
            ),
            _ => None,
        })
        .unwrap_or_default()
}

fn uid_of(attrs: &[AttributeValue<'_>]) -> Option<u32> {
    attrs.iter().find_map(|a| match a {
        AttributeValue::Uid(u) => Some(*u),
        _ => None,
    })
}

fn size_of(attrs: &[AttributeValue<'_>]) -> u32 {
    attrs
        .iter()
        .find_map(|a| match a {
            AttributeValue::Rfc822Size(s) => Some(*s),
            _ => None,
        })
        .unwrap_or(0)
}

pub fn map_flags(r: &Response<'_>) -> Option<(u32, Vec<String>)> {
    let attrs = fetch_attrs(r)?;
    Some((uid_of(attrs)?, flags_of(attrs)))
}

/// The `BODY[HEADER...]` section of a FETCH response: imap-proto files both `BODY[HEADER]` and
/// `BODY[HEADER.FIELDS (...)]` under `SectionPath::Full(MessageSection::Header)`.
fn header_section<'a>(attrs: &'a [AttributeValue<'_>]) -> Option<&'a [u8]> {
    attrs.iter().find_map(|a| match a {
        AttributeValue::BodySection {
            section: Some(SectionPath::Full(MessageSection::Header)),
            data: Some(d),
            ..
        } => Some(d.as_ref()),
        _ => None,
    })
}

/// A parsed `In-Reply-To` or `References` value (mail-parser strips the angle brackets) in
/// the stored form of `refs::stored_ids`.
fn stored_ids_of(v: &mail_parser::HeaderValue<'_>) -> Option<String> {
    let ids: Vec<String> = v
        .as_text_list()?
        .iter()
        .map(|id| format!("<{id}>"))
        .collect();
    refs::stored_ids(&ids.join(" "))
}

/// Header from `(HEADER_ITEMS)` or `(HEADER_ITEMS_BASIC)` (`imap_source`). A FETCH without
/// ENVELOPE (e.g. an unsolicited flag update) is not a header. A missing or unreadable
/// References section gives `references: None`, never an error.
pub fn map_header(r: &Response<'_>) -> Option<RemoteHeader> {
    let attrs = fetch_attrs(r)?;
    let env = attrs.iter().find_map(|a| match a {
        AttributeValue::Envelope(e) => Some(e),
        _ => None,
    })?;
    let text = |v: &Option<std::borrow::Cow<'_, [u8]>>| v.as_deref().map(decode_header_text);
    let references = header_section(attrs)
        .and_then(|b| MessageParser::default().parse(b))
        .and_then(|m| stored_ids_of(m.references()));
    Some(RemoteHeader {
        uid: uid_of(attrs)?,
        flags: flags_of(attrs),
        size: size_of(attrs),
        message_id: env
            .message_id
            .as_deref()
            .map(|m| String::from_utf8_lossy(m).trim().to_string())
            .filter(|m| !m.is_empty()),
        subject: text(&env.subject),
        // The Date header, or the server's arrival time when it is missing or unreadable.
        date: env.date.as_deref().and_then(parse_date).or_else(|| {
            attrs.iter().find_map(|a| match a {
                AttributeValue::InternalDate(d) => parse_internal_date(d),
                _ => None,
            })
        }),
        from: map_addresses(env.from.as_ref()).into_iter().next(),
        to: map_addresses(env.to.as_ref()),
        cc: map_addresses(env.cc.as_ref()),
        // Unreadable structure: no parts instead of an error.
        parts: attrs
            .iter()
            .find_map(|a| match a {
                AttributeValue::BodyStructure(b) => Some(flatten_structure(b)),
                _ => None,
            })
            .unwrap_or_default(),
        in_reply_to: env
            .in_reply_to
            .as_deref()
            .and_then(|v| refs::stored_ids(&String::from_utf8_lossy(v))),
        references,
    })
}

/// Fallback header from `(UID FLAGS RFC822.SIZE BODY.PEEK[HEADER])`, parsed with mail-parser.
pub fn map_header_block(r: &Response<'_>) -> Option<RemoteHeader> {
    let attrs = fetch_attrs(r)?;
    let block = header_section(attrs);
    let mut h = bare_header(uid_of(attrs)?);
    h.flags = flags_of(attrs);
    h.size = size_of(attrs);
    if let Some(msg) = block.and_then(|b| MessageParser::default().parse(b)) {
        let addrs = |a: Option<&mail_parser::Address<'_>>| -> Vec<Address> {
            a.into_iter()
                .flat_map(|a| a.iter())
                .filter_map(|x| {
                    Some(Address {
                        name: x
                            .name
                            .as_deref()
                            .map(str::to_owned)
                            .filter(|n| !n.is_empty()),
                        addr: x.address.as_deref()?.to_owned(),
                    })
                })
                .collect()
        };
        h.message_id = msg.message_id().map(|m| format!("<{m}>"));
        h.subject = msg.subject().map(str::to_owned);
        h.date = msg.date().map(|d| d.to_timestamp());
        h.from = addrs(msg.from()).into_iter().next();
        h.to = addrs(msg.to());
        h.cc = addrs(msg.cc());
        h.in_reply_to = stored_ids_of(msg.in_reply_to());
        h.references = stored_ids_of(msg.references());
    }
    Some(h)
}

/// A header carrying nothing but the UID.
pub fn bare_header(uid: u32) -> RemoteHeader {
    RemoteHeader {
        uid,
        flags: vec![],
        size: 0,
        message_id: None,
        subject: None,
        date: None,
        from: None,
        to: vec![],
        cc: vec![],
        parts: vec![],
        in_reply_to: None,
        references: None,
    }
}

/// All `BODY[<n>(.<m>)*]` sections of a FETCH response for `uid` as (part path, bytes);
/// responses for other UIDs are ignored.
pub fn map_part_data(r: &Response<'_>, uid: u32) -> Option<Vec<(Vec<u32>, Vec<u8>)>> {
    let attrs = fetch_attrs(r)?;
    if uid_of(attrs)? != uid {
        return None;
    }
    Some(
        attrs
            .iter()
            .filter_map(|a| match a {
                AttributeValue::BodySection {
                    section: Some(SectionPath::Part(path, None)),
                    data: Some(d),
                    ..
                } => Some((path.clone(), d.to_vec())),
                _ => None,
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_imap::imap_proto::{AttributeValue, Response};

    fn structure(line: &str) -> Vec<PartInfo> {
        let (_, resp) = Response::parse(line.as_bytes()).unwrap();
        let Response::Fetch(_, attrs) = resp else {
            panic!("not a fetch")
        };
        attrs
            .iter()
            .find_map(|a| match a {
                AttributeValue::BodyStructure(b) => Some(flatten_structure(b)),
                _ => None,
            })
            .unwrap()
    }

    #[test]
    fn mutf7_decodes_umlauts_and_ampersand() {
        assert_eq!(decode_mutf7("INBOX"), "INBOX");
        assert_eq!(decode_mutf7("Entw&APw-rfe"), "Entwürfe");
        assert_eq!(decode_mutf7("A &- B"), "A & B");
        assert_eq!(decode_mutf7("&AOQ-&APY-&APw-"), "äöü");
        assert_eq!(decode_mutf7("&Zf-"), "&Zf-", "malformed stays verbatim");
        assert_eq!(decode_mutf7("&ZeVnLIqe-"), "日本語");
    }

    #[test]
    fn decodes_rfc2047_header_text() {
        assert_eq!(
            decode_header_text(b"=?UTF-8?Q?Gr=C3=BC=C3=9Fe_aus_K=C3=B6ln?="),
            "Grüße aus Köln"
        );
        assert_eq!(decode_header_text(b"Plain subject"), "Plain subject");
        assert_eq!(
            decode_header_text(b"=?ISO-8859-1?Q?K=F6ln?="),
            "Köln",
            "other charsets"
        );
    }

    #[test]
    fn parses_envelope_date() {
        assert_eq!(
            parse_date(b"Mon, 03 Mar 2025 10:00:00 +0000"),
            Some(1740996000)
        );
        assert_eq!(parse_date(b"garbage"), None);
    }

    #[test]
    fn roles_from_special_use() {
        assert_eq!(
            folder_role("Sent Items", &[NameAttribute::Sent]),
            (Some(FolderRole::Sent), true)
        );
        assert_eq!(folder_role("inbox", &[]), (Some(FolderRole::Inbox), true));
        assert_eq!(
            folder_role("Archiv", &[NameAttribute::NoSelect, NameAttribute::Archive]),
            (Some(FolderRole::Archive), false)
        );
        assert_eq!(folder_role("Projekte", &[]), (None, true));
    }

    fn remote(path: &str, role: Option<FolderRole>, delimiter: Option<char>) -> RemoteFolder {
        RemoteFolder {
            path: path.into(),
            role,
            selectable: true,
            delimiter,
            role_by_name: false,
            skip_sync: false,
            sync_last: false,
            special: None,
        }
    }

    /// The folders of a LIST answer as the source maps them.
    fn listed(lines: &[&str]) -> Vec<RemoteFolder> {
        lines
            .iter()
            .map(|l| {
                let raw = format!("* LIST {l}\r\n");
                let (_, r) = Response::parse(raw.as_bytes()).unwrap();
                map_list(&r).unwrap().1
            })
            .collect()
    }

    const GMAIL_LIST: [&str; 8] = [
        r#"(\HasNoChildren) "/" "INBOX""#,
        r#"(\HasNoChildren \Drafts) "/" "[Gmail]/Entw&APw-rfe""#,
        r#"(\HasNoChildren \Important) "/" "[Gmail]/Wichtig""#,
        r#"(\HasNoChildren \Sent) "/" "[Gmail]/Gesendet""#,
        r#"(\HasNoChildren \Junk) "/" "[Gmail]/Spam""#,
        r#"(\HasNoChildren \Flagged) "/" "[Gmail]/Markiert""#,
        r#"(\HasNoChildren \Trash) "/" "[Gmail]/Papierkorb""#,
        r#"(\All \HasNoChildren) "/" "[Gmail]/Alle Nachrichten""#,
    ];

    fn gmail_list() -> Vec<RemoteFolder> {
        listed(&GMAIL_LIST)
    }

    #[test]
    fn list_entries_carry_the_gmail_special_use_flags() {
        let l = gmail_list();
        let special: Vec<_> = l.iter().map(|f| f.special).collect();
        assert_eq!(
            special,
            [
                None,
                None,
                Some(SpecialUse::Important),
                None,
                None,
                Some(SpecialUse::Flagged),
                None,
                Some(SpecialUse::All),
            ]
        );
        // Parsing alone changes no role and skips nothing.
        assert!(l.iter().all(|f| !f.skip_sync && !f.sync_last));
        assert_eq!(l[7].role, None);
    }

    #[test]
    fn gmail_rules_skip_views_and_make_all_mail_the_archive() {
        let mut l = gmail_list();
        gmail_folder_rules(&mut l);
        resolve_roles(&mut l);
        let got: Vec<_> = l
            .iter()
            .map(|f| {
                (
                    f.path.as_str(),
                    f.role,
                    f.role_by_name,
                    f.skip_sync,
                    f.sync_last,
                )
            })
            .collect();
        use FolderRole::*;
        assert_eq!(
            got,
            [
                ("INBOX", Some(Inbox), false, false, false),
                ("[Gmail]/Entwürfe", Some(Drafts), false, false, false),
                ("[Gmail]/Wichtig", None, false, true, false),
                ("[Gmail]/Gesendet", Some(Sent), false, false, false),
                ("[Gmail]/Spam", Some(Junk), false, false, false),
                ("[Gmail]/Markiert", None, false, true, false),
                ("[Gmail]/Papierkorb", Some(Trash), false, false, false),
                // not by name: the server announced it
                (
                    "[Gmail]/Alle Nachrichten",
                    Some(Archive),
                    false,
                    false,
                    true
                ),
            ]
        );
    }

    #[test]
    fn without_gmail_the_same_list_keeps_todays_roles_and_skips_nothing() {
        let mut l = gmail_list();
        resolve_roles(&mut l);
        assert!(l.iter().all(|f| !f.skip_sync && !f.sync_last));
        let roles: Vec<_> = l.iter().map(|f| f.role).collect();
        use FolderRole::*;
        assert_eq!(
            roles,
            [
                Some(Inbox),
                Some(Drafts),
                None,
                Some(Sent),
                Some(Junk),
                None,
                Some(Trash),
                None
            ]
        );
    }

    #[test]
    fn gmail_host_check_is_case_insensitive() {
        use super::super::imap_source::is_gmail_host;
        assert!(is_gmail_host("imap.gmail.com"));
        assert!(is_gmail_host("IMAP.Gmail.COM"));
        assert!(!is_gmail_host("imap.example.com"));
        assert!(!is_gmail_host("gmail.com"));
    }

    /// `(path, role, by name)` of every folder with a role, after `resolve_roles`.
    fn resolved(mut folders: Vec<RemoteFolder>) -> Vec<(String, FolderRole, bool)> {
        resolve_roles(&mut folders);
        folders
            .into_iter()
            .filter_map(|f| f.role.map(|r| (f.path, r, f.role_by_name)))
            .collect()
    }

    #[test]
    fn name_role_uses_the_last_segment_case_insensitively() {
        let cases: [(&str, Option<char>, Option<FolderRole>); 14] = [
            ("Trash", Some('/'), Some(FolderRole::Trash)),
            ("INBOX.Deleted Items", Some('.'), Some(FolderRole::Trash)),
            ("gelöschte elemente", None, Some(FolderRole::Trash)),
            ("Papierkorb", Some('/'), Some(FolderRole::Trash)),
            ("INBOX/Archiv", Some('/'), Some(FolderRole::Archive)),
            ("INBOX.ARCHIVES", Some('.'), Some(FolderRole::Archive)),
            ("INBOX.Archives.2026", Some('.'), None),
            ("Gesendete Objekte", Some('/'), Some(FolderRole::Sent)),
            ("Sent Messages", Some('.'), Some(FolderRole::Sent)),
            ("INBOX.Entwürfe", Some('.'), Some(FolderRole::Drafts)),
            ("Junk-E-Mail", Some('/'), Some(FolderRole::Junk)),
            ("INBOX.Spam", Some('.'), Some(FolderRole::Junk)),
            // Unknown delimiter: both `.` and `/` split.
            ("Mail/Archive", None, Some(FolderRole::Archive)),
            ("INBOX", Some('.'), None),
        ];
        for (path, delim, want) in cases {
            assert_eq!(name_role(path, delim), want, "{path}");
        }
        // With a known delimiter the other character is part of the name.
        assert_eq!(name_role("Mail.Archive", Some('/')), None);
    }

    #[test]
    fn junk_and_trash_by_name_only_at_top_level_or_under_inbox() {
        let cases: [(&str, Option<char>, Option<FolderRole>); 12] = [
            ("Spam", Some('/'), Some(FolderRole::Junk)),
            ("INBOX.Spam", Some('.'), Some(FolderRole::Junk)),
            ("inbox/Trash", Some('/'), Some(FolderRole::Trash)),
            ("INBOX/Trash", None, Some(FolderRole::Trash)),
            ("Projekte/Spam", Some('/'), None),
            ("Kunden.Müller.Deleted", Some('.'), None),
            ("INBOX.Projekte.Spam", Some('.'), None),
            ("Projekte/Papierkorb", None, None),
            ("Mail.Trash", Some('.'), None),
            // Archive, sent and drafts keep the last-segment rule.
            ("Projekte/Archiv", Some('/'), Some(FolderRole::Archive)),
            ("INBOX.Kunden.Sent", Some('.'), Some(FolderRole::Sent)),
            ("Mail/Drafts", Some('/'), Some(FolderRole::Drafts)),
        ];
        for (path, delim, want) in cases {
            assert_eq!(name_role(path, delim), want, "{path}");
        }
    }

    #[test]
    fn roles_for_the_real_dovecot_account() {
        let d = Some('.');
        let got = resolved(vec![
            remote("INBOX", Some(FolderRole::Inbox), d),
            remote("INBOX.Spam", None, d),
            remote("INBOX.Sent", Some(FolderRole::Sent), d),
            remote("INBOX.Drafts", Some(FolderRole::Drafts), d),
            remote("INBOX.Archives", None, d),
            remote("INBOX.Archives.2026", None, d),
            remote("INBOX.Archiv", None, d),
            remote("INBOX.INBOX.Statusmeldungen", None, d),
            remote("INBOX.INBOX.PayPal", None, d),
        ]);
        assert_eq!(
            got,
            [
                ("INBOX".to_string(), FolderRole::Inbox, false),
                ("INBOX.Spam".to_string(), FolderRole::Junk, true),
                ("INBOX.Sent".to_string(), FolderRole::Sent, false),
                ("INBOX.Drafts".to_string(), FolderRole::Drafts, false),
                // Shorter path wins over INBOX.Archives; no trash at all.
                ("INBOX.Archiv".to_string(), FolderRole::Archive, true),
            ]
        );
    }

    #[test]
    fn greenmail_style_folders_without_flags_get_roles() {
        let got = resolved(vec![
            remote("INBOX", Some(FolderRole::Inbox), Some('.')),
            remote("Archive", None, Some('.')),
            remote("Drafts", None, Some('.')),
            remote("Sent", None, Some('.')),
            remote("Trash", None, Some('.')),
        ]);
        assert_eq!(
            got,
            [
                ("INBOX".to_string(), FolderRole::Inbox, false),
                ("Archive".to_string(), FolderRole::Archive, true),
                ("Drafts".to_string(), FolderRole::Drafts, true),
                ("Sent".to_string(), FolderRole::Sent, true),
                ("Trash".to_string(), FolderRole::Trash, true),
            ]
        );
    }

    #[test]
    fn special_use_wins_and_ties_go_alphabetically() {
        let d = Some('/');
        let mut unselectable = remote("Papierkorb", None, d);
        unselectable.selectable = false;
        let got = resolved(vec![
            remote("Sent", None, d),
            remote("Postausgang", Some(FolderRole::Sent), d),
            remote("Trash", None, d),
            remote("Junk", None, d),
            remote("Spam", None, d),
            unselectable,
        ]);
        assert_eq!(
            got,
            [
                ("Postausgang".to_string(), FolderRole::Sent, false),
                ("Trash".to_string(), FolderRole::Trash, true),
                ("Junk".to_string(), FolderRole::Junk, true),
            ]
        );
    }

    #[test]
    fn flattens_alternative_with_attachment() {
        let parts = structure(
            "* 1 FETCH (BODYSTRUCTURE ((\"text\" \"plain\" (\"charset\" \"UTF-8\") NIL NIL \"quoted-printable\" 120 4 NIL NIL NIL)(\"application\" \"pdf\" (\"name\" \"a.pdf\") NIL NIL \"base64\" 9000 NIL (\"attachment\" (\"filename\" \"a.pdf\")) NIL) \"mixed\" (\"boundary\" \"x\") NIL NIL))\r\n",
        );
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].part, "1");
        assert_eq!(parts[0].mime_type, "text/plain");
        assert_eq!(parts[0].charset.as_deref(), Some("utf-8"));
        assert_eq!(parts[0].encoding.as_deref(), Some("quoted-printable"));
        assert_eq!(parts[0].size, 120);
        assert!(!parts[0].is_attachment);
        assert_eq!(parts[1].part, "2");
        assert_eq!(parts[1].mime_type, "application/pdf");
        assert_eq!(parts[1].filename.as_deref(), Some("a.pdf"));
        assert!(parts[1].is_attachment);
        assert_eq!(parts[0].disposition, None);
        assert_eq!(parts[1].disposition.as_deref(), Some("attachment"));
        assert!(!parts[1].is_inline_image());
    }

    fn attachment_name(disposition_params: &str) -> Option<String> {
        let parts = structure(&format!(
            "* 1 FETCH (BODYSTRUCTURE (\"application\" \"pdf\" NIL NIL NIL \"base64\" 9 NIL (\"attachment\" ({disposition_params})) NIL))\r\n"
        ));
        parts[0].filename.clone()
    }

    #[test]
    fn rfc2231_file_names_are_decoded() {
        assert_eq!(
            attachment_name(r#""filename*" "UTF-8''%C3%9Cbersicht%20M%C3%A4rz.pdf""#).as_deref(),
            Some("Übersicht März.pdf")
        );
        assert_eq!(
            attachment_name(r#""filename*0*" "UTF-8''%C3%9Cber" "filename*1*" "sicht.pdf""#)
                .as_deref(),
            Some("Übersicht.pdf")
        );
        assert_eq!(
            attachment_name(r#""filename*0" "Bericht " "filename*1" "2026.pdf""#).as_deref(),
            Some("Bericht 2026.pdf")
        );
        assert_eq!(
            attachment_name(r#""filename*" "ISO-8859-1''%DCbersicht.pdf""#).as_deref(),
            Some("Übersicht.pdf")
        );
        assert_eq!(
            attachment_name(r#""filename" "alt.pdf" "filename*" "UTF-8''neu.pdf""#).as_deref(),
            Some("neu.pdf")
        );
        // A gap ends the value; the order of the parameters does not matter.
        assert_eq!(
            attachment_name(r#""filename*2" "c" "filename*0" "a" "filename*1" "b""#).as_deref(),
            Some("abc")
        );
        assert_eq!(
            attachment_name(r#""filename*0" "a" "filename*2" "c""#).as_deref(),
            Some("a")
        );
    }

    #[test]
    fn an_empty_rfc2231_file_name_falls_back_to_the_plain_one() {
        assert_eq!(
            attachment_name(r#""filename*" "UTF-8''" "filename" "plan.pdf""#).as_deref(),
            Some("plan.pdf")
        );
        assert_eq!(
            attachment_name(r#""filename*" "UTF-8''%20" "filename" "plan.pdf""#).as_deref(),
            Some("plan.pdf")
        );
        // without a plain file name the content type's name follows
        let parts = structure(
            "* 1 FETCH (BODYSTRUCTURE (\"application\" \"pdf\" (\"name\" \"liste.pdf\") NIL NIL \"base64\" 9 NIL (\"attachment\" (\"filename*\" \"UTF-8''\")) NIL))\r\n",
        );
        assert_eq!(parts[0].filename.as_deref(), Some("liste.pdf"));
    }

    #[test]
    fn malformed_rfc2231_values_decode_leniently() {
        let name = |p: &str| attachment_name(p);
        assert_eq!(
            name(r#""filename*" "UTF-8''%ZZ.pdf""#).as_deref(),
            Some("%ZZ.pdf")
        );
        assert_eq!(name(r#""filename*" "UTF-8''a%4""#).as_deref(), Some("a%4"));
        assert_eq!(
            name(r#""filename*" "UTF-8''a%C3""#).as_deref(),
            Some("a\u{FFFD}")
        );
        assert_eq!(
            name(r#""filename*" "X-UNKNOWN''%C3%9C.pdf""#).as_deref(),
            Some("Ü.pdf")
        );
        assert_eq!(
            name(r#""filename*" "%C3%9C.pdf""#).as_deref(),
            Some("Ü.pdf")
        );
        assert_eq!(
            name(r#""filename*0" "a" "filename*64" "b""#).as_deref(),
            Some("a")
        );
        assert_eq!(
            name(r#""filename*x" "b" "filename" "plan.pdf""#).as_deref(),
            Some("plan.pdf")
        );
    }

    #[test]
    fn rfc2231_name_in_content_type_gives_the_kind() {
        let parts = structure(
            "* 1 FETCH (BODYSTRUCTURE (\"application\" \"octet-stream\" (\"name*\" \"UTF-8''Liste.xlsx\") NIL NIL \"base64\" 9 NIL NIL NIL))\r\n",
        );
        assert_eq!(parts[0].filename.as_deref(), Some("Liste.xlsx"));
        assert_eq!(
            crate::attachments::extract::kind_of(&parts[0].mime_type, parts[0].filename.as_deref()),
            Some(crate::attachments::extract::DocKind::Xlsx)
        );
    }

    #[test]
    fn inline_disposition_is_kept_lowercased() {
        let parts = structure(
            "* 1 FETCH (BODYSTRUCTURE ((\"text\" \"html\" NIL NIL NIL \"7bit\" 9 1 NIL NIL NIL)(\"image\" \"png\" (\"name\" \"image001.png\") \"<logo>\" NIL \"base64\" 700 NIL (\"INLINE\" (\"filename\" \"image001.png\")) NIL)(\"image\" \"jpeg\" (\"name\" \"foto.jpg\") NIL NIL \"base64\" 900 NIL (\"attachment\" (\"filename\" \"foto.jpg\")) NIL) \"related\" NIL NIL NIL))\r\n",
        );
        assert_eq!(parts[1].disposition.as_deref(), Some("inline"));
        assert!(parts[1].is_attachment && parts[1].is_inline_image());
        assert!(parts[2].is_attachment && !parts[2].is_inline_image());
    }

    #[test]
    fn part_info_without_disposition_deserializes() {
        let p: PartInfo = serde_json::from_str(
            r#"{"part":"2","mime_type":"image/png","charset":null,"encoding":"base64","size":7,"filename":"a.png","is_attachment":true}"#,
        )
        .unwrap();
        assert_eq!(p.disposition, None);
        assert!(p.is_inline_image());
    }

    #[test]
    fn flattens_nested_and_single_part() {
        let nested = structure(
            "* 1 FETCH (BODYSTRUCTURE (((\"text\" \"plain\" NIL NIL NIL \"7bit\" 5 1 NIL NIL NIL)(\"text\" \"html\" NIL NIL NIL \"7bit\" 9 1 NIL NIL NIL) \"alternative\" NIL NIL NIL)(\"image\" \"png\" NIL NIL NIL \"base64\" 7 NIL NIL NIL) \"mixed\" NIL NIL NIL))\r\n",
        );
        let numbers: Vec<_> = nested.iter().map(|p| p.part.as_str()).collect();
        assert_eq!(numbers, ["1.1", "1.2", "2"]);
        assert!(!nested[2].is_attachment);

        let single = structure(
            "* 1 FETCH (BODYSTRUCTURE (\"text\" \"html\" (\"charset\" \"utf-8\") NIL NIL \"7bit\" 40 2 NIL NIL NIL))\r\n",
        );
        assert_eq!(single.len(), 1);
        assert_eq!(single[0].part, "1");
        assert_eq!(single[0].mime_type, "text/html");
    }

    #[test]
    fn flag_only_fetch_is_not_a_header() {
        let (_, resp) = Response::parse(b"* 12 FETCH (UID 2 FLAGS (\\Seen))\r\n").unwrap();
        assert_eq!(map_header(&resp), None);
        assert_eq!(map_flags(&resp), Some((2, vec!["\\Seen".to_string()])));
    }

    fn header_date(envelope_date: &str, internal: &str) -> Option<i64> {
        let line = format!(
            "* 1 FETCH (UID 4 INTERNALDATE \"{internal}\" ENVELOPE ({envelope_date} \"S\" NIL NIL NIL NIL NIL NIL NIL \"<m@x>\"))\r\n"
        );
        let (_, resp) = Response::parse(line.as_bytes()).unwrap();
        map_header(&resp).unwrap().date
    }

    #[test]
    fn a_mail_without_a_date_header_gets_the_internal_date() {
        assert_eq!(
            header_date("NIL", "17-Nov-2026 09:30:00 +0100"),
            Some(1794904200)
        );
    }

    #[test]
    fn an_unparsable_date_header_falls_back_to_the_internal_date() {
        assert_eq!(
            header_date("\"garbage\"", "17-Nov-2026 09:30:00 +0100"),
            Some(1794904200)
        );
    }

    #[test]
    fn the_date_header_wins_when_it_parses() {
        assert_eq!(
            header_date(
                "\"Mon, 03 Mar 2025 10:00:00 +0000\"",
                "17-Nov-2026 09:30:00 +0100"
            ),
            Some(1740996000)
        );
    }

    #[test]
    fn an_internal_date_with_a_padded_day_parses() {
        assert_eq!(
            header_date("NIL", " 7-Nov-2026 09:30:00 +0100"),
            Some(1794904200 - 10 * 86400)
        );
    }

    #[test]
    fn internal_date_with_a_negative_offset() {
        assert_eq!(
            header_date("NIL", "17-Nov-2026 03:30:00 -0500"),
            Some(1794904200)
        );
    }

    #[test]
    fn an_unparsable_internal_date_without_a_date_header_gives_no_date() {
        assert_eq!(header_date("NIL", "not a date"), None);
    }

    #[test]
    fn part_data_of_another_uid_is_ignored() {
        let (_, resp) = Response::parse(b"* 1 FETCH (UID 8 BODY[1] {5}\r\nhello)\r\n").unwrap();
        assert_eq!(map_part_data(&resp, 7), None);
        assert_eq!(
            map_part_data(&resp, 8),
            Some(vec![(vec![1], b"hello".to_vec())])
        );
    }

    #[test]
    fn partial_body_section_response_is_parsed() {
        // RFC 3501 7.4.2: origin octet, SP, literal.
        let (_, resp) = Response::parse(b"* 1 FETCH (UID 1 BODY[1]<0> {5}\r\nhello)\r\n").unwrap();
        let Response::Fetch(_, attrs) = resp else {
            panic!("not a fetch")
        };
        assert!(attrs.iter().any(|a| matches!(
            a,
            AttributeValue::BodySection { data: Some(d), index: Some(0), .. } if d.as_ref() == b"hello"
        )));
    }

    #[test]
    fn header_fetch_carries_in_reply_to_and_references() {
        let block = "References: <a@x>\r\n <p@x>\r\n\r\n";
        let raw = format!(
            "* 1 FETCH (UID 4 ENVELOPE (NIL \"S\" NIL NIL NIL NIL NIL NIL \"<p@x>\" \"<m@x>\") \
             BODY[HEADER.FIELDS (REFERENCES)] {{{}}}\r\n{block})\r\n",
            block.len()
        );
        let (_, resp) = Response::parse(raw.as_bytes()).unwrap();
        let h = map_header(&resp).unwrap();
        assert_eq!(h.in_reply_to.as_deref(), Some("<p@x>"));
        assert_eq!(h.references.as_deref(), Some("<a@x> <p@x>"));
        // without the section and with NIL In-Reply-To: both None
        let (_, resp) = Response::parse(
            b"* 1 FETCH (UID 4 ENVELOPE (NIL \"S\" NIL NIL NIL NIL NIL NIL NIL \"<m@x>\"))\r\n",
        )
        .unwrap();
        let h = map_header(&resp).unwrap();
        assert_eq!((h.in_reply_to, h.references), (None, None));
    }

    #[test]
    fn header_block_fallback_carries_both_fields() {
        let block = "Message-ID: <m@x>\r\nIn-Reply-To: <p@x>\r\nReferences: <a@x> <p@x>\r\n\r\n";
        let raw = format!(
            "* 1 FETCH (UID 9 BODY[HEADER] {{{}}}\r\n{block})\r\n",
            block.len()
        );
        let (_, resp) = Response::parse(raw.as_bytes()).unwrap();
        let h = map_header_block(&resp).unwrap();
        assert_eq!(
            (h.in_reply_to.as_deref(), h.references.as_deref()),
            (Some("<p@x>"), Some("<a@x> <p@x>"))
        );
    }
}
