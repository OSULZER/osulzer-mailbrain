//! Pure helpers: choosing which MIME text parts to fetch and decoding them.

use mail_parser::MessageParser;

use super::model::{PartInfo, RemoteHeader};
use crate::util::sha256_hex;

/// Upper bound of bytes fetched per text part.
pub const MAX_TEXT_BYTES: u32 = 1_048_576;

/// Picks the text parts worth fetching: plain text if any, else HTML.
pub fn select_text_parts(parts: &[PartInfo]) -> Vec<PartInfo> {
    let texts: Vec<&PartInfo> = parts
        .iter()
        .filter(|p| !p.is_attachment && matches!(p.mime_type.as_str(), "text/plain" | "text/html"))
        .collect();
    let want = if texts.iter().any(|p| p.mime_type == "text/plain") {
        "text/plain"
    } else {
        "text/html"
    };
    texts
        .into_iter()
        .filter(|p| p.mime_type == want)
        .cloned()
        .collect()
}

/// Decodes transfer encoding and charset of a raw part; HTML becomes text.
/// Never fails: undecodable input falls back to a lossy UTF-8 conversion.
pub fn decode_part(info: &PartInfo, raw: &[u8]) -> String {
    let is_html = info.mime_type == "text/html";

    let mut msg = Vec::with_capacity(raw.len() + 128);
    // Literal type: the server-provided mime type is never interpolated into the header.
    msg.extend_from_slice(if is_html {
        b"Content-Type: text/html"
    } else {
        b"Content-Type: text/plain"
    });
    if let Some(cs) = info.charset.as_deref().filter(|c| is_header_token(c)) {
        msg.extend_from_slice(format!("; charset={cs}").as_bytes());
    }
    msg.extend_from_slice(b"\r\n");
    if let Some(enc) = info.encoding.as_deref().filter(|e| is_header_token(e)) {
        msg.extend_from_slice(format!("Content-Transfer-Encoding: {enc}\r\n").as_bytes());
    }
    msg.extend_from_slice(b"\r\n");
    msg.extend_from_slice(raw);

    let parsed = MessageParser::new().parse(&msg).and_then(|m| {
        let body = if is_html {
            m.body_html(0)
        } else {
            m.body_text(0)
        };
        body.map(|b| b.into_owned())
    });
    let text = parsed.unwrap_or_else(|| String::from_utf8_lossy(raw).into_owned());

    if is_html {
        html_to_text(&text)
    } else {
        text
    }
}

/// HTML to plain text with html2text. html2text panics on some tables (0.17.4, colspan and
/// rowspan), so a panic falls back to `tags_stripped` instead of losing the text.
pub(crate) fn html_to_text(html: &str) -> String {
    std::panic::catch_unwind(|| html2text::from_read(html.as_bytes(), 100))
        .ok()
        .and_then(Result::ok)
        .unwrap_or_else(|| tags_stripped(html))
}

/// Crude fallback: drops tags and the content of script and style elements, turns `&nbsp;`
/// into a space, collapses blanks and drops empty lines. Other entities stay as written.
pub(crate) fn tags_stripped(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut i = 0;
    while i < html.len() {
        let Some(lt) = html[i..].find('<').map(|p| i + p) else {
            out.push_str(&html[i..]);
            break;
        };
        out.push_str(&html[i..lt]);
        let Some(gt) = html[lt..].find('>').map(|p| lt + p) else {
            break;
        };
        out.push(' ');
        i = gt + 1;
        for el in ["script", "style"] {
            if lower[lt + 1..].starts_with(el) {
                let close = format!("</{el}");
                i = match lower[i..].find(&close) {
                    Some(p) => lower[i + p..]
                        .find('>')
                        .map_or(html.len(), |q| i + p + q + 1),
                    None => html.len(),
                };
            }
        }
    }
    out.replace("&nbsp;", " ")
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Header values are interpolated, so only plain tokens are accepted.
fn is_header_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':' | b'+'))
}

/// Joins decoded parts into one body text.
pub fn body_text(decoded: &[(PartInfo, String)]) -> String {
    let joined = decoded
        .iter()
        .map(|(_, t)| t.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    joined.replace("\r\n", "\n").trim().to_string()
}

/// Stable deduplication key of a message.
pub fn message_key(h: &RemoteHeader) -> String {
    if let Some(id) = h.message_id.as_deref() {
        let id = id
            .trim()
            .trim_start_matches('<')
            .trim_end_matches('>')
            .trim()
            .to_lowercase();
        if !id.is_empty() {
            return id;
        }
    }
    let date = h.date.map(|d| d.to_string()).unwrap_or_default();
    let from = h.from.as_ref().map(|a| a.addr.as_str()).unwrap_or("");
    let subject = h.subject.as_deref().unwrap_or("");
    let hex = sha256_hex(format!("{date}|{from}|{subject}|{}", h.size).as_bytes());
    format!("nomid:{hex}")
}

/// True if the header carries nothing that identifies the mail (no Message-ID, no envelope).
pub fn is_bare(h: &RemoteHeader) -> bool {
    h.message_id.is_none()
        && h.subject.is_none()
        && h.date.is_none()
        && h.from.is_none()
        && h.to.is_empty()
        && h.cc.is_empty()
}

/// Key of a bare header: unique per folder, UIDVALIDITY and UID, so two bare headers never
/// collapse into one message.
pub fn bare_message_key(folder_id: i64, uidvalidity: u32, uid: u32) -> String {
    let hex = sha256_hex(format!("bare|{folder_id}|{uidvalidity}|{uid}").as_bytes());
    format!("nomid:{hex}")
}

/// Decodes a Content-Transfer-Encoding (base64, quoted-printable; anything else is identity).
/// Consumes the raw bytes: base64 and quoted-printable are decoded inside the same buffer,
/// identity returns it as is. Broken base64 is an error, never the undecoded bytes;
/// quoted-printable never fails (see [`quoted_printable_in_place`]).
pub fn decode_transfer(raw: Vec<u8>, encoding: Option<&str>) -> Result<Vec<u8>, TransferError> {
    let enc = encoding.map(|e| e.trim().to_ascii_lowercase());
    match enc.as_deref() {
        Some("base64") => base64_in_place(raw),
        Some("quoted-printable") => Ok(quoted_printable_in_place(raw)),
        _ => Ok(raw),
    }
}

/// Why a transfer-encoded part could not be decoded.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum TransferError {
    #[error("invalid base64")]
    Base64,
}

/// Lenient quoted-printable decoding inside the buffer (the write position never passes the
/// read position): `=XY` with two hex digits (either case) becomes the byte, `=` before CRLF
/// or LF is a soft line break and vanishes, and any other `=` stays literally with what follows
/// (RFC 2045 §6.7: sloppy mailers leave `?id=xyz` unencoded). Never fails.
fn quoted_printable_in_place(mut buf: Vec<u8>) -> Vec<u8> {
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let len = buf.len();
    let (mut r, mut w) = (0, 0);
    while r < len {
        let c = buf[r];
        if c == b'=' {
            if let (Some(&a), Some(&b)) = (buf.get(r + 1), buf.get(r + 2)) {
                if let (Some(hi), Some(lo)) = (hex(a), hex(b)) {
                    buf[w] = (hi << 4) | lo;
                    (r, w) = (r + 3, w + 1);
                    continue;
                }
                if (a, b) == (b'\r', b'\n') {
                    r += 3;
                    continue;
                }
            }
            if buf.get(r + 1) == Some(&b'\n') {
                r += 2;
                continue;
            }
        }
        buf[w] = c;
        (r, w) = (r + 1, w + 1);
    }
    buf.truncate(w);
    buf
}

/// The value of a base64 alphabet char (standard alphabet), `None` for any other byte.
fn base64_value(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Strict base64 decoding without a second buffer: whitespace is dropped in place, then each
/// group of four chars is written back as three bytes (the write position never passes the
/// read position). Padding closes a segment and the next one may follow (mailers that encode
/// in chunks pad each chunk); the segments' bytes are concatenated. Missing padding at the very
/// end and too much or too little padding after two or three chars are accepted. Any other
/// char, padding after zero or one char of a group, or a cut-off segment (one char left at the
/// end) is an error.
fn base64_in_place(mut buf: Vec<u8>) -> Result<Vec<u8>, TransferError> {
    buf.retain(|b| !b.is_ascii_whitespace());
    let len = buf.len();
    let (mut r, mut w) = (0, 0);
    // Chars of the current group (0..=3) and their bits.
    let (mut n, mut group) = (0usize, 0u32);
    while r < len {
        let c = buf[r];
        if c == b'=' {
            while r < len && buf[r] == b'=' {
                r += 1;
            }
            // Padding carries no data: any run of `=` closes a group of two or three chars,
            // whatever its length. After no char or one char of a group it does not fit.
            if n < 2 {
                return Err(TransferError::Base64);
            }
            w = flush_group(&mut buf, w, group, n);
            (n, group) = (0, 0);
            continue;
        }
        let v = base64_value(c).ok_or(TransferError::Base64)?;
        group = (group << 6) | u32::from(v);
        n += 1;
        r += 1;
        if n == 4 {
            w = flush_group(&mut buf, w, group, n);
            (n, group) = (0, 0);
        }
    }
    match n {
        0 => {}
        // Cut off: one char carries no whole byte.
        1 => return Err(TransferError::Base64),
        _ => w = flush_group(&mut buf, w, group, n),
    }
    buf.truncate(w);
    // The decoded bytes are often kept (cache, forward): return the unused quarter.
    buf.shrink_to_fit();
    Ok(buf)
}

/// Writes the bytes of a group of `n` (2..=4) chars at `w` and returns the next write position.
/// Four chars give three bytes, three give two, two give one.
fn flush_group(buf: &mut [u8], w: usize, group: u32, n: usize) -> usize {
    let bytes = (group << (6 * (4 - n))).to_be_bytes();
    let out = n - 1;
    buf[w..w + out].copy_from_slice(&bytes[1..1 + out]);
    w + out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_key_digest_is_unchanged() {
        assert_eq!(
            bare_message_key(1, 2, 3),
            "nomid:6b6cffa38f5e17166fc4eb7a8698171cc0ebad95a6119a9214e0cd5c598cf191"
        );
    }

    fn transfer(encoding: Option<&str>, raw: &[u8]) -> Result<Vec<u8>, TransferError> {
        decode_transfer(raw.to_vec(), encoding)
    }

    #[test]
    fn decode_transfer_variants() {
        assert_eq!(
            transfer(Some("base64"), b"SGFsbG8g\r\nV2VsdA==\r\n").unwrap(),
            b"Hallo Welt"
        );
        assert_eq!(transfer(Some("BASE64"), b" SGFs bG8= ").unwrap(), b"Hallo");
        assert_eq!(transfer(Some("base64"), b"SGFsbA==").unwrap(), b"Hall");
        assert_eq!(transfer(Some("base64"), b"").unwrap(), b"");
        assert_eq!(
            transfer(Some("quoted-printable"), b"Stra=DFe =\r\nlang=3D1").unwrap(),
            b"Stra\xdfe lang=1"
        );
        assert_eq!(transfer(Some("7bit"), b"a=3Db").unwrap(), b"a=3Db");
        assert_eq!(transfer(Some("x-weird"), b"abc").unwrap(), b"abc");
        assert_eq!(transfer(None, b"abc").unwrap(), b"abc");
    }

    #[test]
    fn base64_with_an_invalid_character_is_an_error() {
        assert_eq!(
            transfer(Some("base64"), b"SGVs*bG8="),
            Err(TransferError::Base64)
        );
        assert_eq!(transfer(Some("base64"), b"!!!"), Err(TransferError::Base64));
    }

    #[test]
    fn truncated_base64_is_an_error() {
        assert!(transfer(Some("base64"), b"SGVsb").is_err());
    }

    #[test]
    fn base64_with_line_breaks_and_missing_padding_decodes() {
        assert_eq!(transfer(Some("base64"), b"SGVs\r\nbG8").unwrap(), b"Hello");
    }

    #[test]
    fn base64_round_trips_every_byte_and_length() {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let encode = |data: &[u8]| -> Vec<u8> {
            let mut out = Vec::new();
            for chunk in data.chunks(3) {
                let mut b = [0u8; 3];
                b[..chunk.len()].copy_from_slice(chunk);
                let n = u32::from_be_bytes([0, b[0], b[1], b[2]]);
                for i in 0..4 {
                    out.push(if i <= chunk.len() {
                        ALPHABET[(n >> (18 - 6 * i)) as usize & 63]
                    } else {
                        b'='
                    });
                }
            }
            out
        };
        let all: Vec<u8> = (0..=255u8).collect();
        for len in [0, 1, 2, 3, 4, 5, 255, 256] {
            let data = &all[..len];
            let mut wire = encode(data);
            assert_eq!(transfer(Some("base64"), &wire).unwrap(), data, "{len}");
            // the same without padding, broken into lines
            while wire.last() == Some(&b'=') {
                wire.pop();
            }
            let lined: Vec<u8> = wire
                .chunks(76)
                .flat_map(|l| l.iter().copied().chain(*b"\r\n"))
                .collect();
            assert_eq!(transfer(Some("base64"), &lined).unwrap(), data, "{len}");
        }
    }

    #[test]
    fn base64_padded_per_chunk_decodes_segment_by_segment() {
        assert_eq!(transfer(Some("base64"), b"QQ==\r\nQg==").unwrap(), b"AB");
        assert_eq!(
            transfer(Some("base64"), b"SGVsbG8=\r\nV29ybGQ=").unwrap(),
            b"HelloWorld"
        );
        // the last segment may lack its padding
        assert_eq!(transfer(Some("base64"), b"QQ==\r\nQg").unwrap(), b"AB");
    }

    #[test]
    fn base64_with_non_zero_trailing_bits_is_accepted() {
        // lenient, like most decoders: the unused bits of the last character are ignored
        assert_eq!(transfer(Some("base64"), b"QR==").unwrap(), b"A");
        assert_eq!(transfer(Some("base64"), b"QUJ=").unwrap(), b"AB");
    }

    #[test]
    fn base64_with_excess_padding_decodes() {
        assert_eq!(transfer(Some("base64"), b"SGVsbG8==").unwrap(), b"Hello");
        assert_eq!(transfer(Some("base64"), b"QQ===Qg==").unwrap(), b"AB");
        // padding carries no data, so short padding closes the segment as well
        assert_eq!(transfer(Some("base64"), b"SGVsbA=").unwrap(), b"Hell");
    }

    #[test]
    fn base64_with_misplaced_padding_is_an_error() {
        for bad in [&b"SGVs=bG8="[..], b"Q=", b"=QQ==", b"=", b"SGVsbG8=x"] {
            assert_eq!(
                transfer(Some("base64"), bad),
                Err(TransferError::Base64),
                "{:?}",
                String::from_utf8_lossy(bad)
            );
        }
    }

    #[test]
    fn quoted_printable_keeps_a_broken_sequence_literally() {
        let qp = |raw: &[u8]| transfer(Some("quoted-printable"), raw).unwrap();
        assert_eq!(qp(b"a=3Db"), b"a=b");
        assert_eq!(qp(b"soft=\r\nbreak"), b"softbreak");
        assert_eq!(qp(b"soft=\nbreak"), b"softbreak");
        assert_eq!(qp(b"x?id=xyz"), b"x?id=xyz");
        assert_eq!(qp(b"end="), b"end=");
        assert_eq!(qp(b"=4"), b"=4");
        assert_eq!(qp(b"=e4"), [0xE4]);
        assert_eq!(qp(b"a=G1b"), b"a=G1b");
        assert_eq!(qp(b"=3d=3D"), b"==");
    }

    fn part(part: &str, mime: &str, charset: Option<&str>, encoding: Option<&str>) -> PartInfo {
        PartInfo {
            part: part.into(),
            mime_type: mime.into(),
            charset: charset.map(Into::into),
            encoding: encoding.map(Into::into),
            size: 10,
            filename: None,
            is_attachment: false,
            disposition: None,
        }
    }

    fn hdr(message_id: Option<&str>) -> RemoteHeader {
        RemoteHeader {
            uid: 1,
            flags: vec![],
            size: 100,
            message_id: message_id.map(Into::into),
            subject: Some("Hallo".into()),
            date: Some(1_700_000_000),
            from: Some(super::super::model::Address {
                name: None,
                addr: "a@b.de".into(),
            }),
            to: vec![],
            cc: vec![],
            parts: vec![],
            in_reply_to: None,
            references: None,
        }
    }

    #[test]
    fn prefers_plain_over_html() {
        let parts = vec![
            part("1", "text/plain", None, None),
            part("2", "text/html", None, None),
        ];
        let sel = select_text_parts(&parts);
        assert_eq!(sel.len(), 1);
        assert_eq!(sel[0].part, "1");
    }

    #[test]
    fn falls_back_to_html() {
        let parts = vec![part("1", "text/html", None, None)];
        let sel = select_text_parts(&parts);
        assert_eq!(sel.len(), 1);
        assert_eq!(sel[0].mime_type, "text/html");
    }

    #[test]
    fn skips_text_attachments() {
        let mut p = part("1", "text/plain", None, None);
        p.is_attachment = true;
        assert!(select_text_parts(&[p]).is_empty());
    }

    #[test]
    fn decodes_quoted_printable_latin1() {
        let info = part(
            "1",
            "text/plain",
            Some("iso-8859-1"),
            Some("quoted-printable"),
        );
        assert_eq!(
            decode_part(&info, b"Gr=FC=DFe aus K=F6ln"),
            "Grüße aus Köln"
        );
    }

    #[test]
    fn decodes_base64_utf8() {
        let info = part("1", "text/plain", Some("utf-8"), Some("base64"));
        assert_eq!(decode_part(&info, b"R3LDvMOfZQ=="), "Grüße");
    }

    #[test]
    fn html_becomes_text() {
        let s = decode_part(
            &part("1", "text/html", Some("utf-8"), None),
            b"<p>Hallo <b>Welt</b></p><script>x()</script>",
        );
        assert!(s.contains("Hallo"));
        assert!(s.contains("Welt"));
        assert!(!s.contains('<'));
        assert!(!s.contains("x()"));
    }

    /// html2text 0.17.4 panics on this table (lib.rs:688, `unwrap` on the column map).
    const PANICKING_TABLE: &[u8] = b"<p>Vor der Tabelle</p><table><tr><td colspan=2>Links</td>\
        <td colspan=3 rowspan=2>Rechts</td></tr></table><script>x()</script><p>Danach</p>";

    #[test]
    fn html_that_makes_html2text_panic_still_yields_its_text() {
        let s = decode_part(
            &part("1", "text/html", Some("utf-8"), None),
            PANICKING_TABLE,
        );
        for word in ["Vor der Tabelle", "Links", "Rechts", "Danach"] {
            assert!(s.contains(word), "{word:?} missing in {s:?}");
        }
        assert!(!s.contains('<'), "tags left in {s:?}");
        assert!(!s.contains("x()"), "script left in {s:?}");
    }

    #[test]
    fn tags_stripped_drops_tags_scripts_and_styles() {
        assert_eq!(
            tags_stripped(
                "<style>p{}</style><p>Hallo&nbsp;<b>Welt</b></p>\n\n<SCRIPT>a()</SCRIPT>Ende <"
            ),
            "Hallo Welt\nEnde"
        );
    }

    #[test]
    fn mime_type_is_never_interpolated_into_the_header() {
        let info = part(
            "1",
            "text/plain
Content-Transfer-Encoding: base64",
            None,
            None,
        );
        assert_eq!(decode_part(&info, b"R3LDvMOfZQ=="), "R3LDvMOfZQ==");
    }

    #[test]
    fn unknown_charset_does_not_panic() {
        let info = part("1", "text/plain", Some("x-unbekannt"), None);
        let _ = decode_part(&info, &[0xFF, 0xFE]);
    }

    #[test]
    fn truncated_base64_does_not_panic() {
        let info = part("1", "text/plain", Some("utf-8"), Some("base64"));
        let _ = decode_part(&info, b"R3LDvMO");
        let _ = decode_part(&info, b"R3LDvMOf");
    }

    #[test]
    fn key_normalizes_message_id() {
        assert_eq!(
            message_key(&hdr(Some(" <ABC@Example.com> "))),
            "abc@example.com"
        );
    }

    #[test]
    fn key_without_message_id_is_stable_and_distinct() {
        let a = message_key(&hdr(None));
        assert!(a.starts_with("nomid:"));
        assert_eq!(a, message_key(&hdr(None)));
        assert_eq!(a, message_key(&hdr(Some("  <> "))));
        let mut other = hdr(None);
        other.subject = Some("Anders".into());
        assert_ne!(a, message_key(&other));
        let mut nodate = hdr(None);
        nodate.date = None;
        assert!(message_key(&nodate).starts_with("nomid:"));
        assert_ne!(a, message_key(&nodate));
    }

    #[test]
    fn bare_key_differs_per_folder_uidvalidity_and_uid() {
        let mut bare = hdr(None);
        (bare.subject, bare.date, bare.from) = (None, None, None);
        assert!(is_bare(&bare));
        assert!(!is_bare(&hdr(None)));
        let k = bare_message_key(1, 1, 2);
        assert!(k.starts_with("nomid:"));
        assert_eq!(k, bare_message_key(1, 1, 2));
        for other in [
            bare_message_key(2, 1, 2),
            bare_message_key(1, 2, 2),
            bare_message_key(1, 1, 3),
        ] {
            assert_ne!(k, other);
        }
    }

    #[test]
    fn body_text_joins_and_trims() {
        let a = (
            part("1", "text/plain", None, None),
            " Eins\r\nzwei ".to_string(),
        );
        let b = (part("2", "text/plain", None, None), "Drei\n".to_string());
        assert_eq!(body_text(&[a, b]), "Eins\nzwei \n\nDrei");
    }
}
