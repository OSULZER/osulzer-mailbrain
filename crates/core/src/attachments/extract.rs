//! Text extraction from attachments. Pure and blocking; callers add timeouts.

use std::io::{Cursor, Read};
use std::panic::{catch_unwind, AssertUnwindSafe};

use quick_xml::events::Event;

use super::xlsx_guard::{xlsx_sheet_cells, Bounds, MAX_SHEET_CELLS};
use crate::mail::parts::MAX_TEXT_BYTES;

/// Per zip entry limit of decompressed bytes.
const MAX_ENTRY_BYTES: u64 = 50 * 1024 * 1024;
/// Limit of decompressed bytes over all entries read from one document.
const MAX_TOTAL_BYTES: u64 = 100 * 1024 * 1024;
/// Raw spreadsheet text is read up to this size (the final text is capped later).
const WORKBOOK_TEXT_LIMIT: usize = 4 * MAX_TEXT_BYTES as usize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocKind {
    Pdf,
    Docx,
    Xlsx,
    Xls,
    Pptx,
    Text,
    Html,
}

#[derive(Debug, thiserror::Error)]
pub enum ExtractError {
    #[error("unsupported")]
    Unsupported,
    #[error("unreadable")]
    Unreadable,
    #[error("too large")]
    TooLarge,
}

/// Picks the document kind by MIME type, then by file extension when the MIME type is
/// generic or unknown. Images, audio, video and mails are never eligible.
pub fn kind_of(mime: &str, filename: Option<&str>) -> Option<DocKind> {
    let mime = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let by_mime = match mime.as_str() {
        "application/pdf" | "application/x-pdf" => Some(DocKind::Pdf),
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => {
            Some(DocKind::Docx)
        }
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => Some(DocKind::Xlsx),
        "application/vnd.ms-excel" => Some(DocKind::Xls),
        "application/vnd.openxmlformats-officedocument.presentationml.presentation" => {
            Some(DocKind::Pptx)
        }
        "text/plain"
        | "text/csv"
        | "text/markdown"
        | "text/x-markdown"
        | "text/tab-separated-values" => Some(DocKind::Text),
        "text/html" | "application/xhtml+xml" => Some(DocKind::Html),
        _ => None,
    };
    // Outlook sends CSV files as `application/vnd.ms-excel`: the extension tells.
    if by_mime == Some(DocKind::Xls) && has_text_extension(filename) {
        return Some(DocKind::Text);
    }
    if by_mime.is_some() {
        return by_mime;
    }
    let excluded = ["image/", "audio/", "video/", "message/"];
    if excluded.iter().any(|p| mime.starts_with(p)) {
        return None;
    }
    let ext = filename?.rsplit_once('.')?.1.to_ascii_lowercase();
    match ext.as_str() {
        "pdf" => Some(DocKind::Pdf),
        "docx" => Some(DocKind::Docx),
        "xlsx" => Some(DocKind::Xlsx),
        "xls" => Some(DocKind::Xls),
        "pptx" => Some(DocKind::Pptx),
        "txt" | "csv" | "tsv" | "md" | "markdown" => Some(DocKind::Text),
        "html" | "htm" => Some(DocKind::Html),
        _ => None,
    }
}

fn has_text_extension(filename: Option<&str>) -> bool {
    filename
        .and_then(|f| f.rsplit_once('.'))
        .is_some_and(|(_, ext)| matches!(ext.to_ascii_lowercase().as_str(), "csv" | "tsv" | "txt"))
}

/// Text rather than a binary workbook: no NUL and almost no control characters in the first
/// 4 KB.
fn looks_like_text(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(4096)];
    if head.is_empty() || head.contains(&0) {
        return false;
    }
    let controls = head
        .iter()
        .filter(|b| **b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r' | 0x0C))
        .count();
    controls * 100 <= head.len()
}

/// A "spreadsheet" calamine cannot read that is really text (a CSV sent as Excel): decoded
/// with the charset, else as UTF-8, else as Windows-1252 (what Excel writes).
fn sheet_as_text(bytes: &[u8], charset: Option<&str>) -> String {
    if charset.is_none() && std::str::from_utf8(bytes).is_err() {
        return encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned();
    }
    decode_text(bytes, charset)
}

pub fn is_eligible(mime: &str, filename: Option<&str>) -> bool {
    kind_of(mime, filename).is_some()
}

/// Pure and blocking. Returns trimmed text capped at MAX_TEXT_BYTES; never panics outward.
/// A panicking library may still print its panic message to stderr.
pub fn extract_text(
    kind: DocKind,
    bytes: &[u8],
    charset: Option<&str>,
) -> Result<String, ExtractError> {
    let result = catch_unwind(AssertUnwindSafe(|| match kind {
        DocKind::Pdf => pdf_text(bytes),
        DocKind::Docx => docx_text(bytes),
        DocKind::Pptx => pptx_text(bytes),
        DocKind::Xlsx => sheet_text(bytes),
        DocKind::Xls => match sheet_text(bytes) {
            Err(ExtractError::Unreadable) if looks_like_text(bytes) => {
                Ok(sheet_as_text(bytes, charset))
            }
            other => other,
        },
        DocKind::Text => Ok(decode_text(bytes, charset)),
        DocKind::Html => {
            let text = decode_text(bytes, charset);
            Ok(crate::mail::parts::html_to_text(&text))
        }
    }));
    match result {
        Ok(Ok(text)) => Ok(finish(text)),
        Ok(Err(e)) => Err(e),
        Err(_) => Err(ExtractError::Unreadable),
    }
}

/// Trims and caps the text at MAX_TEXT_BYTES on a char boundary.
fn finish(text: String) -> String {
    let trimmed = text.trim();
    let max = MAX_TEXT_BYTES as usize;
    if trimmed.len() <= max {
        return trimmed.to_string();
    }
    let mut end = max;
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    trimmed[..end].trim_end().to_string()
}

fn decode_text(bytes: &[u8], charset: Option<&str>) -> String {
    match charset.and_then(|c| encoding_rs::Encoding::for_label(c.trim().as_bytes())) {
        Some(enc) => enc.decode(bytes).0.into_owned(),
        None => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn pdf_text(bytes: &[u8]) -> Result<String, ExtractError> {
    match pdf_extract::extract_text_from_mem(bytes) {
        Ok(t) => Ok(t),
        // The library tries the empty password; a protected file has no readable text for us.
        Err(pdf_extract::OutputError::PdfError(lopdf::Error::Decryption(_))) => Ok(String::new()),
        Err(_) => Err(ExtractError::Unreadable),
    }
}

/// Reads zip entries under the per-entry and total decompression limits.
struct Archive<'a> {
    zip: zip::ZipArchive<Cursor<&'a [u8]>>,
    total: u64,
}

impl<'a> Archive<'a> {
    fn open(bytes: &'a [u8]) -> Result<Self, ExtractError> {
        let zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| ExtractError::Unreadable)?;
        Ok(Self { zip, total: 0 })
    }

    fn names(&self) -> Vec<String> {
        self.zip
            .file_names()
            .filter_map(|n| n.ok().map(|n| n.into_owned()))
            .collect()
    }

    fn read(&mut self, name: &str) -> Result<Vec<u8>, ExtractError> {
        let entry = self
            .zip
            .by_name(name)
            .map_err(|_| ExtractError::Unreadable)?;
        let mut buf = Vec::new();
        entry
            .take(MAX_ENTRY_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|_| ExtractError::Unreadable)?;
        self.total += buf.len() as u64;
        if buf.len() as u64 > MAX_ENTRY_BYTES || self.total > MAX_TOTAL_BYTES {
            return Err(ExtractError::TooLarge);
        }
        Ok(buf)
    }
}

/// Text of an OOXML part: `text_tag` contents, a newline per `para_tag`, optional tabs.
fn ooxml_text(
    xml: &[u8],
    text_tag: &str,
    para_tag: &str,
    tab_tag: Option<&str>,
) -> Result<String, ExtractError> {
    let mut reader = quick_xml::Reader::from_reader(xml);
    let mut out = String::new();
    let mut in_text = false;
    loop {
        match reader.read_event().map_err(|_| ExtractError::Unreadable)? {
            Event::Start(e) => {
                if e.local_name().as_ref() == text_tag {
                    in_text = true;
                }
            }
            Event::Empty(e) => {
                if tab_tag.is_some_and(|t| e.local_name().as_ref() == t) {
                    out.push('\t');
                }
            }
            Event::End(e) => {
                let name = e.local_name();
                if name.as_ref() == text_tag {
                    in_text = false;
                } else if name.as_ref() == para_tag {
                    out.push('\n');
                }
            }
            Event::Text(t) if in_text => {
                out.push_str(&t.html_content());
            }
            Event::GeneralRef(r) if in_text => {
                if let Ok(Some(c)) = r.resolve_char_ref() {
                    out.push(c);
                } else {
                    match &*r.html_content() {
                        "amp" => out.push('&'),
                        "lt" => out.push('<'),
                        "gt" => out.push('>'),
                        "quot" => out.push('"'),
                        "apos" => out.push('\''),
                        _ => {}
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(out)
}

fn docx_text(bytes: &[u8]) -> Result<String, ExtractError> {
    let mut archive = Archive::open(bytes)?;
    let xml = archive.read("word/document.xml")?;
    ooxml_text(&xml, "t", "p", Some("tab"))
}

fn pptx_text(bytes: &[u8]) -> Result<String, ExtractError> {
    let mut archive = Archive::open(bytes)?;
    let mut slides: Vec<(u32, String)> = archive
        .names()
        .into_iter()
        .filter_map(|name| {
            let n = name
                .strip_prefix("ppt/slides/slide")?
                .strip_suffix(".xml")?
                .parse::<u32>()
                .ok()?;
            Some((n, name))
        })
        .collect();
    if slides.is_empty() {
        return Err(ExtractError::Unreadable);
    }
    slides.sort();
    let mut parts = Vec::with_capacity(slides.len());
    for (_, name) in slides {
        let xml = archive.read(&name)?;
        parts.push(ooxml_text(&xml, "t", "p", None)?.trim().to_string());
    }
    Ok(parts.join("\n\n"))
}

/// Decompresses every entry through our own `take()` limit (never trusting declared sizes)
/// before the bytes go to a library that reads the zip itself. Every entry is also measured
/// as a worksheet (calamine follows the workbook's relationships, so any entry can be one).
fn check_xlsx_limits(bytes: &[u8]) -> Result<(), ExtractError> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| ExtractError::Unreadable)?;
    let mut total = 0u64;
    for i in 0..zip.len() {
        let entry = zip.by_index(i).map_err(|_| ExtractError::Unreadable)?;
        let mut buf = Vec::new();
        entry
            .take(MAX_ENTRY_BYTES + 1)
            .read_to_end(&mut buf)
            .map_err(|_| ExtractError::Unreadable)?;
        let n = buf.len() as u64;
        total += n;
        if n > MAX_ENTRY_BYTES || total > MAX_TOTAL_BYTES {
            return Err(ExtractError::TooLarge);
        }
        if xlsx_sheet_cells(&buf) > MAX_SHEET_CELLS {
            return Err(ExtractError::TooLarge);
        }
    }
    Ok(())
}

/// BIFF records from `stream`: `(type, data)`; `CONTINUE` records are skipped (calamine
/// attaches them to the record before). Ends at the first malformed record.
fn biff_records(mut stream: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || loop {
        if stream.len() < 4 {
            return None;
        }
        let typ = u16::from_le_bytes([stream[0], stream[1]]);
        let len = usize::from(u16::from_le_bytes([stream[2], stream[3]]));
        if stream.len() < len + 4 {
            return None;
        }
        let (rec, rest) = stream.split_at(len + 4);
        stream = rest;
        if typ != 0x003C {
            return Some((typ, &rec[4..]));
        }
    })
}

fn u16_at(d: &[u8], i: usize) -> u64 {
    d.get(i..i + 2)
        .map_or(0, |b| u64::from(u16::from_le_bytes([b[0], b[1]])))
}

fn u32_at(d: &[u8], i: usize) -> u64 {
    d.get(i..i + 4).map_or(0, |b| {
        u64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    })
}

/// What calamine would allocate for the sheet at `pos`, walking its records the way calamine
/// does: cells (BIFF rows and columns are 16 bit, so 65536 × 65536 is possible) and the
/// `Dimensions` record, which calamine reserves capacity for.
fn xls_sheet_cells(sheet: &[u8]) -> u64 {
    let mut bounds = Bounds::default();
    let mut reserve = 0u64;
    let (mut seen_bof, mut depth) = (false, 0usize);
    for (typ, d) in biff_records(sheet) {
        if depth > 0 {
            match typ {
                0x0809 => depth += 1,
                0x000A => depth -= 1,
                _ => {}
            }
            continue;
        }
        match typ {
            0x0809 if seen_bof => depth += 1,
            0x0809 => seen_bof = true,
            // Dimensions, read like calamine's parse_dimensions.
            0x0200 => {
                let (rf, rl, mut cf, cl) = match d.len() {
                    10 => (u16_at(d, 0), u16_at(d, 2), u16_at(d, 4), u16_at(d, 6)),
                    14 | 16 => (u32_at(d, 0), u32_at(d, 4), u16_at(d, 8), u16_at(d, 10)),
                    _ => continue,
                };
                if cf > 0xFF || cl < cf {
                    cf = 0;
                }
                if rl >= 1 && cl >= 1 {
                    let rows = (rl - 1).saturating_sub(rf).saturating_add(1);
                    let cols = (cl - 1).saturating_sub(cf).saturating_add(1);
                    reserve = reserve.max(rows.saturating_mul(cols));
                }
            }
            // Number, Label, RString, BoolErr, Rk, LabelSst, Formula: row and column first.
            0x0203 | 0x0204 | 0x00D6 | 0x0205 | 0x027E | 0x00FD | 0x0006 if d.len() >= 4 => {
                bounds.add(u16_at(d, 0), u16_at(d, 2));
            }
            // MulRk: row, first column, …, last column.
            0x00BD if d.len() >= 6 => {
                let row = u16_at(d, 0);
                bounds.add(row, u16_at(d, 2));
                bounds.add(row, u16_at(d, d.len() - 2));
            }
            0x000A => break,
            _ => {}
        }
    }
    bounds.cells().max(reserve)
}

/// Measures every sheet of a BIFF workbook (`Workbook` or `Book` stream of the compound file)
/// before calamine parses it; calamine materializes all sheets while opening the file.
fn check_xls_limits(bytes: &[u8]) -> Result<(), ExtractError> {
    let mut cf =
        cfb::CompoundFile::open(Cursor::new(bytes)).map_err(|_| ExtractError::Unreadable)?;
    let mut stream = match cf.open_stream("/Workbook") {
        Ok(s) => s,
        Err(_) => cf
            .open_stream("/Book")
            .map_err(|_| ExtractError::Unreadable)?,
    };
    // A stream holds no more than the file it is stored in.
    let mut data = Vec::new();
    (&mut stream)
        .take(bytes.len() as u64)
        .read_to_end(&mut data)
        .map_err(|_| ExtractError::Unreadable)?;
    // Sheet positions from the BoundSheet records of the globals substream.
    let mut positions = Vec::new();
    for (typ, d) in biff_records(&data) {
        match typ {
            0x0085 => positions.push(u32_at(d, 0) as usize),
            0x000A => break,
            _ => {}
        }
    }
    for pos in positions {
        let Some(sheet) = data.get(pos..) else {
            continue;
        };
        if xls_sheet_cells(sheet) > MAX_SHEET_CELLS {
            return Err(ExtractError::TooLarge);
        }
    }
    Ok(())
}

/// Text of every sheet, read with calamine after the size checks. The format is picked by
/// the bytes, not the declared kind: a zip is read as XLSX, a compound file as XLS (BIFF);
/// anything else (XLSB, ODS, garbage) is unreadable.
fn sheet_text(bytes: &[u8]) -> Result<String, ExtractError> {
    if bytes.starts_with(b"PK\x03\x04") {
        check_xlsx_limits(bytes)?;
        let wb: calamine::Xlsx<_> = calamine::open_workbook_from_rs(Cursor::new(bytes))
            .map_err(|_| ExtractError::Unreadable)?;
        workbook_text(wb)
    } else if bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]) {
        check_xls_limits(bytes)?;
        let wb: calamine::Xls<_> = calamine::open_workbook_from_rs(Cursor::new(bytes))
            .map_err(|_| ExtractError::Unreadable)?;
        workbook_text(wb)
    } else {
        Err(ExtractError::Unreadable)
    }
}

fn workbook_text<RS, R>(mut wb: R) -> Result<String, ExtractError>
where
    RS: std::io::Read + std::io::Seek,
    R: calamine::Reader<RS>,
{
    let mut out = String::new();
    for name in wb.sheet_names() {
        let range = wb
            .worksheet_range(&name)
            .map_err(|_| ExtractError::Unreadable)?;
        out.push_str(&format!("# {name}\n"));
        append_rows(&mut out, range.rows());
        // Enough for the cap; stop early on huge workbooks.
        if out.len() > WORKBOOK_TEXT_LIMIT {
            break;
        }
    }
    Ok(out)
}

/// Appends the non-empty rows as tab-separated lines and stops reading rows as soon as `out`
/// exceeds `WORKBOOK_TEXT_LIMIT`. Returns the number of rows consumed.
fn append_rows<I, R, C>(out: &mut String, rows: I) -> usize
where
    I: IntoIterator<Item = R>,
    R: IntoIterator<Item = C>,
    C: std::fmt::Display,
{
    let mut consumed = 0;
    for row in rows {
        consumed += 1;
        let cells: Vec<String> = row.into_iter().map(|c| c.to_string()).collect();
        if cells.iter().any(|c| !c.trim().is_empty()) {
            out.push_str(&cells.join("\t"));
            out.push('\n');
        }
        if out.len() > WORKBOOK_TEXT_LIMIT {
            break;
        }
    }
    consumed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut zw = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opts =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            zw.start_file(*name, opts).unwrap();
            zw.write_all(data).unwrap();
        }
        zw.finish().unwrap().into_inner()
    }

    #[test]
    fn workbook_text_stops_reading_rows_at_the_limit() {
        let consumed = std::cell::Cell::new(0usize);
        let row = "x".repeat(99); // one cell, so no tab: 99 bytes plus the newline = 100 per row
        let rows = (0..200_000).map(|_| {
            consumed.set(consumed.get() + 1);
            vec![row.clone()]
        });
        let mut out = String::new();
        let n = append_rows(&mut out, rows);
        assert_eq!(n, consumed.get());
        // Rows are appended until `out` passes the limit: the row that crosses it is the last one.
        assert_eq!(n, WORKBOOK_TEXT_LIMIT / 100 + 1); // 41_944
        assert!(out.len() <= 4 * MAX_TEXT_BYTES as usize + 100);
    }

    fn pdf_with_text(text: &str) -> Vec<u8> {
        pdf_build(&format!("BT /F1 24 Tf 72 700 Td ({text}) Tj ET"), false)
    }

    /// A PDF whose trailer references a standard /Encrypt dictionary (bogus keys: the empty
    /// password does not open it).
    fn encrypted_pdf() -> Vec<u8> {
        pdf_build("BT /F1 24 Tf 72 700 Td (geheim) Tj ET", true)
    }

    fn pdf_build(content: &str, encrypted: bool) -> Vec<u8> {
        let hex32 = "00".repeat(32);
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        if encrypted {
            objs.push(format!(
                "<< /Filter /Standard /V 1 /R 2 /O <{hex32}> /U <{hex32}> /P -4 >>"
            ));
        }
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes(),
        );
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        let extra = if encrypted {
            " /Encrypt 6 0 R /ID [<00112233445566778899aabbccddeeff> <00112233445566778899aabbccddeeff>]"
        } else {
            ""
        };
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R{extra} >>\nstartxref\n{xref}\n%%EOF\n",
                objs.len() + 1
            )
            .as_bytes(),
        );
        out
    }

    fn docx() -> Vec<u8> {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p><w:r><w:t>Hallo Welt</w:t></w:r></w:p><w:p><w:r><w:t>Spalte</w:t></w:r><w:r><w:tab/></w:r><w:r><w:t xml:space="preserve">Zwei &amp; Ü</w:t></w:r></w:p></w:body></w:document>"#;
        make_zip(&[("word/document.xml", xml.as_bytes())])
    }

    fn pptx() -> Vec<u8> {
        let s = |t: &str| {
            format!(
                r#"<p:sld xmlns:p="p" xmlns:a="a"><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>{t}</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#
            )
        };
        let (s1, s2, s10) = (s("Folie eins"), s("Folie zwei"), s("Folie zehn"));
        // Deliberately stored out of order: numeric order is required (10 after 2).
        make_zip(&[
            ("ppt/slides/slide10.xml", s10.as_bytes()),
            ("ppt/slides/slide2.xml", s2.as_bytes()),
            ("ppt/slides/slide1.xml", s1.as_bytes()),
        ])
    }

    fn xlsx() -> Vec<u8> {
        xlsx_with(
            r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>Name</t></is></c><c r="B1" t="inlineStr"><is><t>Betrag</t></is></c></row><row r="3"><c r="A3" t="inlineStr"><is><t>Miete</t></is></c><c r="B3"><v>1200</v></c></row></sheetData></worksheet>"#,
        )
    }

    fn xlsx_with(sheet: &str) -> Vec<u8> {
        let ct = r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/></Types>"#;
        let rels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
        let wb = r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Umsatz" sheetId="1" r:id="rId1"/></sheets></workbook>"#;
        let wbrels = r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#;
        make_zip(&[
            ("[Content_Types].xml", ct.as_bytes()),
            ("_rels/.rels", rels.as_bytes()),
            ("xl/workbook.xml", wb.as_bytes()),
            ("xl/_rels/workbook.xml.rels", wbrels.as_bytes()),
            ("xl/worksheets/sheet1.xml", sheet.as_bytes()),
        ])
    }

    #[test]
    fn kind_by_mime_and_extension() {
        assert_eq!(kind_of("application/pdf", None), Some(DocKind::Pdf));
        assert_eq!(kind_of("Application/PDF; name=x", None), Some(DocKind::Pdf));
        assert_eq!(
            kind_of("application/octet-stream", Some("x.PDF")),
            Some(DocKind::Pdf)
        );
        assert_eq!(kind_of("application/octet-stream", None), None);
        assert_eq!(kind_of("image/png", None), None);
        assert_eq!(kind_of("image/png", Some("a.pdf")), None);
        assert_eq!(kind_of("application/octet-stream", Some("a.doc")), None);
        assert_eq!(kind_of("application/msword", Some("a.doc")), None);
        assert_eq!(kind_of("message/rfc822", Some("a.eml")), None);
        assert_eq!(
            kind_of(
                "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
                None
            ),
            Some(DocKind::Docx)
        );
        assert_eq!(
            kind_of(
                "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                None
            ),
            Some(DocKind::Xlsx)
        );
        assert_eq!(
            kind_of("application/vnd.ms-excel", None),
            Some(DocKind::Xls)
        );
        assert_eq!(
            kind_of(
                "application/vnd.openxmlformats-officedocument.presentationml.presentation",
                None
            ),
            Some(DocKind::Pptx)
        );
        assert_eq!(kind_of("text/csv", None), Some(DocKind::Text));
        assert_eq!(kind_of("text/html", None), Some(DocKind::Html));
        assert_eq!(
            kind_of("application/x-unknown", Some("n.md")),
            Some(DocKind::Text)
        );
        assert_eq!(
            kind_of("application/octet-stream", Some("a.htm")),
            Some(DocKind::Html)
        );
        assert!(is_eligible("application/pdf", None));
        assert!(!is_eligible("image/png", Some("a.png")));
    }

    #[test]
    fn csv_sent_as_excel_is_text() {
        let xls = "application/vnd.ms-excel";
        assert_eq!(kind_of(xls, Some("export.csv")), Some(DocKind::Text));
        assert_eq!(kind_of(xls, Some("liste.TSV")), Some(DocKind::Text));
        assert_eq!(kind_of(xls, Some("a.txt")), Some(DocKind::Text));
        assert_eq!(kind_of(xls, Some("mappe.xls")), Some(DocKind::Xls));
        assert_eq!(kind_of(xls, None), Some(DocKind::Xls));
        // a CSV named .xls still reads as text (Excel's Windows-1252)
        let csv = b"Name;Betrag\r\nM\xfcller;12,50\r\n";
        assert_eq!(
            extract_text(DocKind::Xls, csv, None).unwrap(),
            "Name;Betrag\r\nMüller;12,50"
        );
        assert_eq!(
            extract_text(DocKind::Xls, "a;b\nä;ö".as_bytes(), None).unwrap(),
            "a;b\nä;ö"
        );
        // binary garbage stays unreadable
        assert!(matches!(
            extract_text(DocKind::Xls, b"\x01\x02\x03\x00\x04garbage", None),
            Err(ExtractError::Unreadable)
        ));
    }

    #[test]
    fn pdf_text() {
        let t = extract_text(DocKind::Pdf, &pdf_with_text("Rechnung 4711"), None).unwrap();
        assert!(t.contains("Rechnung 4711"), "got {t:?}");
    }

    #[test]
    fn encrypted_pdf_yields_empty_text() {
        let t = extract_text(DocKind::Pdf, &encrypted_pdf(), None).unwrap();
        assert_eq!(t, "");
    }

    #[test]
    fn image_only_pdf_yields_empty_text() {
        let pdf = pdf_build("q 100 0 0 100 72 600 cm Q", false);
        assert_eq!(extract_text(DocKind::Pdf, &pdf, None).unwrap(), "");
    }

    #[test]
    fn docx_text() {
        let t = extract_text(DocKind::Docx, &docx(), None).unwrap();
        assert_eq!(t, "Hallo Welt\nSpalte\tZwei & Ü");
    }

    #[test]
    fn pptx_text_in_numeric_order() {
        let t = extract_text(DocKind::Pptx, &pptx(), None).unwrap();
        assert_eq!(t, "Folie eins\n\nFolie zwei\n\nFolie zehn");
    }

    #[test]
    fn xlsx_text() {
        let t = extract_text(DocKind::Xlsx, &xlsx(), None).unwrap();
        assert_eq!(t, "# Umsatz\nName\tBetrag\nMiete\t1200");
    }

    const SHEET_NS: &str = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">"#;

    #[test]
    fn xlsx_with_far_apart_cells_is_refused_before_calamine() {
        // ~1 KB: calamine would allocate 1048576 × 16384 cells and abort the process.
        let sheet = format!(
            r#"{SHEET_NS}<sheetData><row r="1"><c r="A1"><v>1</v></c></row><row r="1048576"><c r="XFD1048576"><v>2</v></c></row></sheetData></worksheet>"#
        );
        let file = xlsx_with(&sheet);
        assert!(file.len() < 4096);
        for kind in [DocKind::Xlsx, DocKind::Xls] {
            assert!(
                matches!(extract_text(kind, &file, None), Err(ExtractError::TooLarge)),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn xlsx_cells_without_references_are_positioned_like_calamine() {
        // No `r` on the cells: the column runs on per cell, the row comes from `<row r>`.
        let cells = "<c><v>1</v></c>".repeat(400);
        let sheet = format!(
            r#"{SHEET_NS}<sheetData><row r="1">{cells}</row><row r="20000"><c><v>1</v></c></row></sheetData></worksheet>"#
        );
        assert!(matches!(
            extract_text(DocKind::Xlsx, &xlsx_with(&sheet), None),
            Err(ExtractError::TooLarge)
        ));
        // A declared dimension beyond the cap is refused too.
        let sheet = format!(
            r#"{SHEET_NS}<dimension ref="A1:XFD1048576"/><sheetData><row r="1"><c r="A1"><v>1</v></c></row></sheetData></worksheet>"#
        );
        assert!(matches!(
            extract_text(DocKind::Xlsx, &xlsx_with(&sheet), None),
            Err(ExtractError::TooLarge)
        ));
        // A normal sheet with a dimension still reads.
        let sheet = format!(
            r#"{SHEET_NS}<dimension ref="A1:B2"/><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>ok</t></is></c></row></sheetData></worksheet>"#
        );
        assert_eq!(
            extract_text(DocKind::Xlsx, &xlsx_with(&sheet), None).unwrap(),
            "# Umsatz\nok"
        );
    }

    /// A cell at XFD1, then a self-closing row 1048576 and a row without `r`: calamine
    /// reads `<row r="1048576"/>` as start and end, so the last cell lands on row 1048577
    /// and the range spans 1048577 × 16384 cells.
    const FAR_ROWS: &str =
        r#"<row r="1"><c r="XFD1"><v>1</v></c></row><row r="1048576"/><row><c><v>2</v></c></row>"#;
    const FAR_ROWS_CELLS: u64 = 1_048_577 * 16_384;

    /// The measurement is asserted before the extraction: if it let the sheet through,
    /// calamine would allocate the whole range and abort the test process.
    fn assert_far_rows_refused(sheet: &str) {
        assert_eq!(xlsx_sheet_cells(sheet.as_bytes()), FAR_ROWS_CELLS);
        assert!(matches!(
            extract_text(DocKind::Xlsx, &xlsx_with(sheet), None),
            Err(ExtractError::TooLarge)
        ));
    }

    #[test]
    fn xlsx_with_a_self_closing_far_row_is_refused() {
        assert_far_rows_refused(&format!(
            r#"{SHEET_NS}<sheetData>{FAR_ROWS}</sheetData></worksheet>"#
        ));
    }

    #[test]
    fn xlsx_with_a_mismatched_end_tag_is_still_measured() {
        // calamine does not check end names, so `</b>` does not stop it.
        assert_far_rows_refused(&format!(
            r#"{SHEET_NS}<a></b><sheetData>{FAR_ROWS}</sheetData></worksheet>"#
        ));
    }

    #[test]
    fn xlsx_measurement_skips_cell_contents_like_calamine() {
        // calamine reads a `<row>` inside a cell's `<f>` as formula text, not as a row:
        // the cell after it stays on row 1048576.
        let sheet = format!(
            r#"{SHEET_NS}<sheetData><row r="1"><c r="XFD1"><v>1</v></c></row><row r="1048576"><c r="A1"><f><row r="1"></row></f></c><c><v>2</v></c></row></sheetData></worksheet>"#
        );
        assert_eq!(xlsx_sheet_cells(sheet.as_bytes()), 1_048_576 * 16_384);
        // A reference past calamine's u32 (which wraps in release builds) is not measurable.
        let sheet = format!(
            r#"{SHEET_NS}<sheetData><row><c r="A4294967297"><v>1</v></c></row></sheetData></worksheet>"#
        );
        assert_eq!(xlsx_sheet_cells(sheet.as_bytes()), u64::MAX);
        // A part that is no sheet (no `<sheetData>`) allocates nothing.
        assert_eq!(xlsx_sheet_cells(b"\x89PNG<<\x00garbage"), 0);
    }

    #[test]
    fn a_small_xlsx_with_self_closing_cells_is_still_read() {
        let sheet = format!(
            r#"{SHEET_NS}<sheetData><row r="1"><c r="A1"><v>1</v></c><c/><c r="C1"><v>3</v></c></row></sheetData></worksheet>"#
        );
        assert_eq!(xlsx_sheet_cells(sheet.as_bytes()), 3);
        let t = extract_text(DocKind::Xlsx, &xlsx_with(&sheet), None).unwrap();
        assert!(t.contains('1') && t.contains('3'), "got {t:?}");
    }

    fn biff(typ: u16, data: &[u8]) -> Vec<u8> {
        let mut r = typ.to_le_bytes().to_vec();
        r.extend_from_slice(&(data.len() as u16).to_le_bytes());
        r.extend_from_slice(data);
        r
    }

    fn biff_number(row: u16, col: u16, v: f64) -> Vec<u8> {
        let mut d = row.to_le_bytes().to_vec();
        d.extend_from_slice(&col.to_le_bytes());
        d.extend_from_slice(&0u16.to_le_bytes());
        d.extend_from_slice(&v.to_le_bytes());
        biff(0x0203, &d)
    }

    /// A compound file whose `Workbook` stream holds one sheet with `sheet_records`.
    fn xls_with(sheet_records: &[Vec<u8>]) -> Vec<u8> {
        let bof = |dt: u16| {
            let mut d = 0x0600u16.to_le_bytes().to_vec();
            d.extend_from_slice(&dt.to_le_bytes());
            d.extend_from_slice(&[0; 12]);
            biff(0x0809, &d)
        };
        let bound = |pos: u32| {
            let mut d = pos.to_le_bytes().to_vec();
            d.extend_from_slice(&[0, 0, 1, 0, b'S']);
            biff(0x0085, &d)
        };
        let globals_len = (bof(5).len() + bound(0).len() + biff(0x000A, &[]).len()) as u32;
        let mut stream = bof(5);
        stream.extend(bound(globals_len));
        stream.extend(biff(0x000A, &[]));
        stream.extend(bof(0x10));
        for r in sheet_records {
            stream.extend_from_slice(r);
        }
        stream.extend(biff(0x000A, &[]));
        let mut cf = cfb::CompoundFile::create(Cursor::new(Vec::new())).unwrap();
        cf.create_stream("/Workbook")
            .unwrap()
            .write_all(&stream)
            .unwrap();
        cf.flush().unwrap();
        cf.into_inner().into_inner()
    }

    #[test]
    fn xls_with_far_apart_cells_is_refused_before_calamine() {
        let file = xls_with(&[biff_number(0, 0, 1.0), biff_number(65535, 65535, 2.0)]);
        for kind in [DocKind::Xls, DocKind::Xlsx] {
            assert!(
                matches!(extract_text(kind, &file, None), Err(ExtractError::TooLarge)),
                "{kind:?}"
            );
        }
        // calamine reserves capacity for the declared Dimensions record
        let mut dims = 0u32.to_le_bytes().to_vec();
        dims.extend_from_slice(&1_048_576u32.to_le_bytes());
        dims.extend_from_slice(&[0, 0, 0xFF, 0, 0, 0]);
        let file = xls_with(&[biff(0x0200, &dims), biff_number(0, 0, 1.0)]);
        assert!(matches!(
            extract_text(DocKind::Xls, &file, None),
            Err(ExtractError::TooLarge)
        ));
    }

    #[test]
    fn small_xls_is_measured_and_read() {
        let file = xls_with(&[biff_number(0, 0, 1.0), biff_number(2, 1, 1200.0)]);
        assert!(check_xls_limits(&file).is_ok());
        let t = extract_text(DocKind::Xls, &file, None).unwrap();
        assert!(t.starts_with("# S") && t.contains("1200"), "{t:?}");
    }

    #[test]
    fn text_with_charset() {
        let latin1 = b"Stra\xdfe;M\xfcller\n";
        let t = extract_text(DocKind::Text, latin1, Some("iso-8859-1")).unwrap();
        assert_eq!(t, "Straße;Müller");
        let t = extract_text(DocKind::Text, "Grüße".as_bytes(), None).unwrap();
        assert_eq!(t, "Grüße");
        let t = extract_text(DocKind::Text, b"a\xffb", Some("nonsense")).unwrap();
        assert_eq!(t, "a\u{fffd}b");
    }

    #[test]
    fn html_text() {
        let t = extract_text(
            DocKind::Html,
            b"<html><body><h1>Titel</h1><p>Hallo <b>Welt</b></p></body></html>",
            None,
        )
        .unwrap();
        assert!(t.contains("Titel") && t.contains("Hallo") && t.contains("Welt"));
        assert!(!t.contains('<'));
    }

    #[test]
    fn cap_holds_at_char_boundary() {
        let big = "ä".repeat(MAX_TEXT_BYTES as usize); // 2 MiB
        let t = extract_text(DocKind::Text, big.as_bytes(), None).unwrap();
        assert!(t.len() <= MAX_TEXT_BYTES as usize);
        assert!(t.len() >= MAX_TEXT_BYTES as usize - 3);
        assert!(t.chars().all(|c| c == 'ä'));
    }

    #[test]
    fn zip_bomb_is_too_large() {
        let zeros = vec![0u8; 60 * 1024 * 1024];
        let bomb = make_zip(&[("word/document.xml", &zeros)]);
        assert!(bomb.len() < 1024 * 1024);
        assert!(matches!(
            extract_text(DocKind::Docx, &bomb, None),
            Err(ExtractError::TooLarge)
        ));
        let bomb = make_zip(&[("xl/worksheets/sheet1.xml", &zeros)]);
        assert!(matches!(
            extract_text(DocKind::Xlsx, &bomb, None),
            Err(ExtractError::TooLarge)
        ));
    }

    #[test]
    fn zip_bomb_is_caught_whatever_the_declared_kind() {
        let zeros = vec![0u8; 60 * 1024 * 1024];
        let bomb = make_zip(&[("xl/worksheets/sheet1.xml", &zeros)]);
        assert!(matches!(
            extract_text(DocKind::Xls, &bomb, None),
            Err(ExtractError::TooLarge)
        ));
    }

    #[test]
    fn forged_declared_size_does_not_defeat_the_limit() {
        let zeros = vec![0u8; 60 * 1024 * 1024];
        let mut bomb = make_zip(&[("xl/worksheets/sheet1.xml", &zeros)]);
        // Local header: uncompressed size at 22; central directory entry: at 24.
        assert_eq!(&bomb[..4], b"PK\x03\x04");
        bomb[22..26].copy_from_slice(&1000u32.to_le_bytes());
        let cd = bomb.windows(4).rposition(|w| w == b"PK\x01\x02").unwrap();
        bomb[cd + 24..cd + 28].copy_from_slice(&1000u32.to_le_bytes());
        for kind in [DocKind::Xlsx, DocKind::Xls, DocKind::Docx] {
            assert!(
                matches!(
                    extract_text(kind, &bomb, None),
                    Err(ExtractError::TooLarge | ExtractError::Unreadable)
                ),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn total_limit_across_entries() {
        let chunk = vec![b' '; 40 * 1024 * 1024];
        let pptx = make_zip(&[
            ("ppt/slides/slide1.xml", &chunk),
            ("ppt/slides/slide2.xml", &chunk),
            ("ppt/slides/slide3.xml", &chunk),
        ]);
        assert!(matches!(
            extract_text(DocKind::Pptx, &pptx, None),
            Err(ExtractError::TooLarge)
        ));
    }

    #[test]
    fn hostile_input_is_unreadable_without_panic() {
        let pdf = pdf_with_text("Rechnung 4711");
        for kind in [
            DocKind::Pdf,
            DocKind::Docx,
            DocKind::Xlsx,
            DocKind::Xls,
            DocKind::Pptx,
        ] {
            assert!(
                matches!(extract_text(kind, b"", None), Err(ExtractError::Unreadable)),
                "empty {kind:?}"
            );
            // Text-like bytes declared as XLS are read as text (CSV sent as Excel).
            let garbage: &[u8] = if kind == DocKind::Xls {
                b"\x01\x02garbage\x00bytes"
            } else {
                b"garbage bytes"
            };
            assert!(
                matches!(
                    extract_text(kind, garbage, None),
                    Err(ExtractError::Unreadable)
                ),
                "garbage {kind:?}"
            );
        }
        assert!(extract_text(DocKind::Pdf, &pdf[..pdf.len() / 2], None).is_err());
        let d = docx();
        assert!(matches!(
            extract_text(DocKind::Docx, &d[..d.len() / 2], None),
            Err(ExtractError::Unreadable)
        ));
        // A zip without the expected part.
        let other = make_zip(&[("x.txt", b"hi")]);
        assert!(matches!(
            extract_text(DocKind::Docx, &other, None),
            Err(ExtractError::Unreadable)
        ));
    }
}
