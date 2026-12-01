//! A port of calamine 0.38.0's sheet reading, used to measure a worksheet before calamine
//! allocates its dense area. Calamine is pinned with `=0.38.0` in `crates/core/Cargo.toml`;
//! re-check this port against calamine's `xlsx` module before any calamine upgrade.

use quick_xml::events::{BytesStart, Event};
use quick_xml::name::QName;

/// Largest sheet area (rows × columns between the outermost cells) handed to calamine: it
/// allocates the whole dense area at once, so a tiny file with cells at A1 and XFD1048576
/// would ask for hundreds of GB and abort the process (an abort `catch_unwind` cannot stop).
pub(super) const MAX_SHEET_CELLS: u64 = 5_000_000;

/// Bounding box of cell positions (0-based).
#[derive(Default)]
pub(super) struct Bounds {
    any: bool,
    min_r: u64,
    max_r: u64,
    min_c: u64,
    max_c: u64,
}

impl Bounds {
    pub(super) fn add(&mut self, r: u64, c: u64) {
        if !self.any {
            *self = Bounds {
                any: true,
                min_r: r,
                max_r: r,
                min_c: c,
                max_c: c,
            };
            return;
        }
        self.min_r = self.min_r.min(r);
        self.max_r = self.max_r.max(r);
        self.min_c = self.min_c.min(c);
        self.max_c = self.max_c.max(c);
    }

    pub(super) fn cells(&self) -> u64 {
        if !self.any {
            return 0;
        }
        (self.max_r - self.min_r + 1).saturating_mul(self.max_c - self.min_c + 1)
    }
}

/// `"B7"` → `(row 6, col 1)`, 0-based, saturating; `None` if it is no cell reference.
fn cell_ref(s: &str) -> Option<(u64, u64)> {
    let s = s.trim_start_matches('$');
    let split = s.find(|c: char| !c.is_ascii_alphabetic())?;
    let (letters, digits) = s.split_at(split);
    let digits = digits.trim_start_matches('$');
    if letters.is_empty() || digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let col = letters.bytes().fold(0u64, |acc, b| {
        acc.saturating_mul(26)
            .saturating_add(u64::from(b.to_ascii_uppercase() - b'A') + 1)
    });
    let row = digits.bytes().fold(0u64, |acc, b| {
        acc.saturating_mul(10).saturating_add(u64::from(b - b'0'))
    });
    Some((row.saturating_sub(1), col.saturating_sub(1)))
}

/// Area of an XLSX range like `"A1:XFD1048576"` (a single cell is 1).
fn ref_area(range: &str) -> Option<u64> {
    let mut parts = range.split(':');
    let a = cell_ref(parts.next()?)?;
    let b = parts.next().map_or(Some(a), cell_ref)?;
    let rows = a.0.abs_diff(b.0).saturating_add(1);
    let cols = a.1.abs_diff(b.1).saturating_add(1);
    Some(rows.saturating_mul(cols))
}

/// The sheet XML could not be read to `</sheetData>` the way calamine reads it.
struct SheetUnreadable;

type SheetReader<'a> = quick_xml::Reader<&'a [u8]>;

/// An XML reader configured like calamine 0.38's sheet reader (`xlsx::xml_reader`): empty
/// elements expand to start and end, end names and comments are not checked, text is not
/// trimmed. Any other setting yields a different event stream than calamine sees.
fn calamine_xml_reader(xml: &[u8]) -> SheetReader<'_> {
    let mut reader = quick_xml::Reader::from_reader(xml);
    let config = reader.config_mut();
    config.check_end_names = false;
    config.trim_text(false);
    config.check_comments = false;
    config.expand_empty_elements = true;
    reader
}

/// Raw `(key, value)` attribute pairs scanned like calamine's `RawAttrIter`: keys are taken
/// literally (no namespace handling), values are not unescaped, a key without `=` or an
/// unquoted value is an error.
fn raw_attr_items(raw: &str) -> impl Iterator<Item = Result<(&str, &str), SheetUnreadable>> {
    let bytes = raw.as_bytes();
    let mut pos = 0;
    std::iter::from_fn(move || {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            return None;
        }
        let key_start = pos;
        while pos < bytes.len() && bytes[pos] != b'=' {
            pos += 1;
        }
        if pos >= bytes.len() {
            pos = bytes.len();
            return Some(Err(SheetUnreadable));
        }
        let key = raw[key_start..pos].trim_ascii_end();
        pos += 1;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let quote = match bytes.get(pos) {
            Some(&q @ (b'"' | b'\'')) => q,
            _ => {
                pos = bytes.len();
                return Some(Err(SheetUnreadable));
            }
        };
        pos += 1;
        let val_start = pos;
        while pos < bytes.len() && bytes[pos] != quote {
            pos += 1;
        }
        let val = &raw[val_start..pos];
        if pos < bytes.len() {
            pos += 1;
        }
        Some(Ok((key, val)))
    })
}

/// The first attribute literally named `name` (calamine's `raw_attr`).
fn raw_attr<'e>(e: &'e BytesStart<'_>, name: &str) -> Result<Option<&'e str>, SheetUnreadable> {
    for item in raw_attr_items(e.attributes_raw()) {
        let (k, v) = item?;
        if k == name {
            return Ok(Some(v));
        }
    }
    Ok(None)
}

/// The `r` and `t` attributes of a `<c>`, read like calamine's `get_attrs!(c, "r", "s",
/// "t")`: a repeated key overwrites the earlier value, and scanning stops once three of the
/// keys were seen (so a malformed attribute after that is not an error).
fn cell_attrs<'e>(
    e: &'e BytesStart<'_>,
) -> Result<(Option<&'e str>, Option<&'e str>), SheetUnreadable> {
    let (mut r, mut t, mut found) = (None, None, 0);
    for item in raw_attr_items(e.attributes_raw()) {
        let (k, v) = item?;
        match k {
            "r" => r = Some(v),
            "t" => t = Some(v),
            "s" => {}
            _ => continue,
        }
        found += 1;
        if found == 3 {
            break;
        }
    }
    Ok((r, t))
}

/// `"B7"` → `(6, Some(1))`, `"7"` → `(6, None)`, parsed like calamine's
/// `get_row_and_optional_column`. Where calamine's `u32` arithmetic would overflow (it
/// wraps in release builds), the reference counts as unreadable.
fn calamine_ref(s: &str) -> Result<(u32, Option<u32>), SheetUnreadable> {
    let bytes = s.as_bytes();
    let (mut col, mut row) = (0u32, 0u32);
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        i += 1;
        let letter = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a',
            b'0'..=b'9' => {
                row = u32::from(b - b'0');
                break;
            }
            _ => return Err(SheetUnreadable),
        };
        col = col
            .checked_mul(26)
            .and_then(|c| c.checked_add(u32::from(letter) + 1))
            .ok_or(SheetUnreadable)?;
    }
    for &b in &bytes[i..] {
        if !b.is_ascii_digit() {
            return Err(SheetUnreadable);
        }
        row = row
            .checked_mul(10)
            .and_then(|r| r.checked_add(u32::from(b - b'0')))
            .ok_or(SheetUnreadable)?;
    }
    Ok((
        row.checked_sub(1).ok_or(SheetUnreadable)?,
        col.checked_sub(1),
    ))
}

/// Reads up to the `End` of `name` like calamine's loops that wait for one (no nesting).
fn skip_to_end(reader: &mut SheetReader<'_>, name: QName<'_>) -> Result<(), SheetUnreadable> {
    loop {
        match reader.read_event().map_err(|_| SheetUnreadable)? {
            Event::End(end) if end.name() == name => return Ok(()),
            Event::Eof => return Err(SheetUnreadable),
            _ => {}
        }
    }
}

/// Consumes an `<is>` like calamine's `read_string_with_bufs`: a `<t>` outside `<rPh>`
/// swallows everything up to its own end, the string ends at the end of `closing`.
fn skip_inline_string(
    reader: &mut SheetReader<'_>,
    closing: QName<'_>,
) -> Result<(), SheetUnreadable> {
    let mut phonetic = false;
    loop {
        match reader.read_event().map_err(|_| SheetUnreadable)? {
            Event::Start(e) if e.local_name().as_ref() == "rPh" => phonetic = true,
            Event::End(e) if e.name() == closing => return Ok(()),
            Event::End(e) if e.local_name().as_ref() == "rPh" => phonetic = false,
            Event::Start(e) if e.local_name().as_ref() == "t" && !phonetic => {
                raw_attr(&e, "xml:space")?;
                skip_to_end(reader, e.name())?;
            }
            Event::Eof => return Err(SheetUnreadable),
            _ => {}
        }
    }
}

/// Consumes one child element of a `<c>` like calamine's `read_value`.
fn skip_cell_value(
    reader: &mut SheetReader<'_>,
    e: &BytesStart<'_>,
    type_attr: Option<&str>,
) -> Result<(), SheetUnreadable> {
    let to_end = |reader: &mut SheetReader<'_>| {
        reader
            .read_to_end(e.name())
            .map(|_| ())
            .map_err(|_| SheetUnreadable)
    };
    match e.local_name().as_ref() {
        "is" => skip_inline_string(reader, e.name()),
        "v" if matches!(type_attr, Some("inlineStr" | "is")) => to_end(reader),
        "v" if matches!(type_attr, None | Some("n" | "s" | "b" | "e")) => {
            match reader.read_event().map_err(|_| SheetUnreadable)? {
                Event::End(end) if end.name() == e.name() => Ok(()),
                Event::Eof => Err(SheetUnreadable),
                _ => to_end(reader),
            }
        }
        "v" => skip_to_end(reader, e.name()),
        "f" => to_end(reader),
        _ => Err(SheetUnreadable),
    }
}

/// Bounding box of every cell calamine's `XlsxCellReader::next_cell` yields from here (just
/// after `<sheetData>`) to `</sheetData>`, with the same row and column bookkeeping: `<row
/// r>` sets the row, every `</row>` (also of a self-closing row) advances it and resets the
/// column, `<c r>` sets the column, every `<c>` advances it. Empty cells are counted too,
/// which calamine leaves out, so the box is never smaller than calamine's.
fn sheet_data_bounds(reader: &mut SheetReader<'_>) -> Result<Bounds, SheetUnreadable> {
    let mut bounds = Bounds::default();
    let (mut row, mut col) = (0u32, 0u32);
    loop {
        match reader.read_event().map_err(|_| SheetUnreadable)? {
            Event::Start(e) if e.local_name().as_ref() == "row" => {
                if let Some(r) = raw_attr(&e, "r")? {
                    row = calamine_ref(r)?.0;
                }
            }
            Event::End(e) if e.local_name().as_ref() == "row" => {
                row = row.checked_add(1).ok_or(SheetUnreadable)?;
                col = 0;
            }
            Event::Start(c) if c.local_name().as_ref() == "c" => {
                let (pos_attr, type_attr) = cell_attrs(&c)?;
                let pos = match pos_attr {
                    Some(r) => {
                        let (r, c) = calamine_ref(r)?;
                        let c = c.ok_or(SheetUnreadable)?;
                        col = c;
                        (r, c)
                    }
                    None => (row, col),
                };
                loop {
                    match reader.read_event().map_err(|_| SheetUnreadable)? {
                        Event::Start(e) => skip_cell_value(reader, &e, type_attr)?,
                        Event::End(e) if e.local_name().as_ref() == "c" => break,
                        Event::Eof => return Err(SheetUnreadable),
                        _ => {}
                    }
                }
                col = col.checked_add(1).ok_or(SheetUnreadable)?;
                bounds.add(u64::from(pos.0), u64::from(pos.1));
            }
            Event::End(e) if e.local_name().as_ref() == "sheetData" => return Ok(bounds),
            Event::Eof => return Err(SheetUnreadable),
            _ => {}
        }
    }
}

/// Largest area one XML part would make calamine allocate, read with calamine's own reader
/// configuration and cell bookkeeping: the bounding box of the cells in `<sheetData>`, and
/// the declared `<dimension ref>` before it. A part without `<sheetData>` (or one that
/// breaks before it) is no sheet to calamine and allocates nothing; a `<sheetData>` that
/// cannot be read to its end counts as too large.
pub(super) fn xlsx_sheet_cells(xml: &[u8]) -> u64 {
    let mut reader = calamine_xml_reader(xml);
    let mut dimension = 0u64;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => match e.local_name().as_ref() {
                "dimension" => {
                    if let Some(a) = raw_attr(&e, "ref").ok().flatten().and_then(ref_area) {
                        dimension = dimension.max(a);
                    }
                }
                "sheetData" => break,
                _ => {}
            },
            Ok(Event::Eof) | Err(_) => return dimension,
            _ => {}
        }
    }
    match sheet_data_bounds(&mut reader) {
        Ok(bounds) => bounds.cells().max(dimension),
        Err(SheetUnreadable) => u64::MAX,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calamine_ref_parses_like_calamine() {
        assert_eq!(calamine_ref("B7").ok(), Some((6, Some(1))));
        assert_eq!(calamine_ref("7").ok(), Some((6, None)));
        assert_eq!(calamine_ref("a1").ok(), Some((0, Some(0))));
        for bad in ["A0", "A", "$A1", "A1B", "A4294967296", "ZZZZZZZ1", ""] {
            assert!(calamine_ref(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn cell_attrs_reads_like_calamines_get_attrs() {
        let attrs = |raw: &str| {
            let e = BytesStart::from_content(raw, 1);
            cell_attrs(&e)
                .ok()
                .map(|(r, t)| (r.map(String::from), t.map(String::from)))
        };
        // a repeated key overwrites the earlier value
        assert_eq!(attrs(r#"c r="A1" r="B2""#), Some((Some("B2".into()), None)));
        // scanning stops after r, s and t: a malformed attribute behind them is no error
        assert_eq!(
            attrs(r#"c r="A1" s="1" t="n" junk"#),
            Some((Some("A1".into()), Some("n".into())))
        );
        // before that it is: a key without `=`, or an unquoted value
        assert_eq!(attrs(r#"c r="A1" junk"#), None);
        assert_eq!(attrs(r#"c r=A1"#), None);
        // keys are taken literally up to `=`: `junk r` is no `r`
        assert_eq!(attrs(r#"c junk r="A1""#), Some((None, None)));
    }

    #[test]
    fn an_inline_string_text_swallows_markup_up_to_its_end() {
        const NS: &str = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>"#;
        // a `<row>` inside `<t>` is text to calamine: one cell, not a far row
        let sheet = format!(
            r#"{NS}<row r="1"><c r="A1" t="inlineStr"><is><t><row r="1000000"/></t></is></c></row></sheetData></worksheet>"#
        );
        assert_eq!(xlsx_sheet_cells(sheet.as_bytes()), 1);
        // inside `<rPh>` a `<t>` swallows nothing: the string ends at the first `</is>`
        let sheet = format!(
            r#"{NS}<row r="1"><c r="A1" t="inlineStr"><is><rPh><t>x</t></rPh><t>y</t></is></c><c r="B1"><v>1</v></c></row></sheetData></worksheet>"#
        );
        assert_eq!(xlsx_sheet_cells(sheet.as_bytes()), 2);
        // an `<is>` that never ends makes the sheet unreadable: counted as too large
        let sheet = format!(r#"{NS}<row r="1"><c r="A1" t="inlineStr"><is><t>x</t>"#);
        assert_eq!(xlsx_sheet_cells(sheet.as_bytes()), u64::MAX);
    }
}
