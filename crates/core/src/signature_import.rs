//! Read-only discovery of signatures stored by Thunderbird and classic Outlook.

use regex::Regex;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Source {
    Thunderbird,
    Outlook,
}

impl Source {
    /// The value stored by `signatures::set_source` and sent to the UI.
    pub fn as_str(self) -> &'static str {
        match self {
            Source::Thunderbird => "thunderbird",
            Source::Outlook => "outlook",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalImage {
    /// The `src` value exactly as written in the HTML.
    pub reference: String,
    pub path: PathBuf,
    pub content_type: &'static str,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Stable id: `tb:<profile>:<identity>` or `ol:<file stem>`.
    pub id: String,
    pub source: Source,
    pub name: String,
    pub address: Option<String>,
    pub text: String,
    pub html: Option<String>,
    pub images: Vec<LocalImage>,
    /// Images that are not importable, each with its reason.
    pub skipped_images: Vec<SkippedImage>,
}

/// Why an image of a signature is not imported. The app maps it to German text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    /// Only PNG, JPEG and GIF are supported.
    UnsupportedType,
    FileNotFound,
    NotAFile,
    /// Larger than 1 MiB.
    TooLarge,
    /// The signature's images exceed 3 MiB in total.
    TotalTooLarge,
    /// The path is outside the signature's image folder.
    OutsideImageFolder,
    ImageFolderNotFound,
    /// Only local drive paths are supported.
    NotLocalDrive,
    RelativePath,
    /// The path contains `..`.
    ParentDirectory,
}

/// An image that is not imported: the file name or raw `src`, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedImage {
    pub label: String,
    pub reason: SkipReason,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Roots {
    /// `...\Thunderbird`
    pub thunderbird: Option<PathBuf>,
    /// `...\Microsoft\Signatures`
    pub outlook: Option<PathBuf>,
}

const MAX_IMAGE_BYTES: u64 = crate::db::signatures::MAX_IMAGE_BYTES as u64;
const MAX_TOTAL_IMAGE_BYTES: u64 = crate::db::signatures::MAX_IMAGES_TOTAL_BYTES as u64;
/// Cap for signature files (`.htm`, `.txt`, `sig_file`).
pub(crate) const MAX_SIGNATURE_FILE_BYTES: u64 = 1024 * 1024;
/// Cap for Thunderbird's `prefs.js` and `profiles.ini`.
const MAX_CONFIG_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Reads a file of at most `cap` bytes; `None` if it is larger or unreadable.
pub(crate) fn read_capped(path: &std::path::Path, cap: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let file = std::fs::File::open(path).ok()?;
    if file.metadata().ok()?.len() > cap {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(cap + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 <= cap).then_some(bytes)
}

/// Roots from the `APPDATA` environment variable; both `None` if it is missing.
pub fn default_roots() -> Roots {
    roots_from_appdata(std::env::var_os("APPDATA"))
}

fn roots_from_appdata(appdata: Option<std::ffi::OsString>) -> Roots {
    match appdata {
        Some(a) if !a.is_empty() => {
            let a = PathBuf::from(a);
            Roots {
                thunderbird: Some(a.join("Thunderbird")),
                outlook: Some(a.join("Microsoft").join("Signatures")),
            }
        }
        _ => Roots::default(),
    }
}

/// Finds all importable signatures. Never panics; unreadable entries are skipped.
/// Sorted: Thunderbird before Outlook, then by name.
pub fn discover(roots: &Roots) -> Vec<Candidate> {
    let mut out = Vec::new();
    if let Some(root) = &roots.thunderbird {
        out.extend(thunderbird::discover(root));
    }
    if let Some(root) = &roots.outlook {
        out.extend(outlook::discover(root));
    }
    out.sort_by(|a, b| {
        (a.source, a.name.to_lowercase(), &a.id).cmp(&(b.source, b.name.to_lowercase(), &b.id))
    });
    out
}

/// Reads one of the candidate's collected images. `reference` must be one of
/// `c.images[..].reference`; nothing else is ever read.
pub fn load_image(c: &Candidate, reference: &str) -> crate::Result<(Vec<u8>, &'static str)> {
    let img = c
        .images
        .iter()
        .find(|i| i.reference == reference)
        .ok_or(crate::Error::NotFound)?;
    let bytes = read_capped(&img.path, MAX_IMAGE_BYTES).ok_or_else(|| {
        crate::Error::Invalid("signature image is unreadable or too large".into())
    })?;
    Ok((bytes, img.content_type))
}

pub(crate) fn content_type_for(path: &std::path::Path) -> Option<&'static str> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        _ => None,
    }
}

/// Accumulates images of one signature while enforcing type and size limits.
#[derive(Default)]
struct ImageSet {
    images: Vec<LocalImage>,
    skipped: Vec<SkippedImage>,
    total: u64,
}

impl ImageSet {
    fn skip(&mut self, label: &str, reason: SkipReason) {
        self.skipped.push(SkippedImage {
            label: label.to_string(),
            reason,
        });
    }

    fn add(&mut self, reference: &str, path: PathBuf) {
        if self.images.iter().any(|i| i.reference == reference) {
            return;
        }
        let label = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| reference.to_string());
        let Some(content_type) = content_type_for(&path) else {
            self.skip(&label, SkipReason::UnsupportedType);
            return;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            self.skip(&label, SkipReason::FileNotFound);
            return;
        };
        if !meta.is_file() {
            self.skip(&label, SkipReason::NotAFile);
            return;
        }
        let size = meta.len();
        if size > MAX_IMAGE_BYTES {
            self.skip(&label, SkipReason::TooLarge);
            return;
        }
        if self.total + size > MAX_TOTAL_IMAGE_BYTES {
            self.skip(&label, SkipReason::TotalTooLarge);
            return;
        }
        self.total += size;
        self.images.push(LocalImage {
            reference: reference.to_string(),
            path,
            content_type,
            size,
        });
    }
}

/// `src` values of all `<img>` tags with HTML entities decoded. Only the tag's own first
/// `src` attribute counts: `data-src` and a ` src=` inside another attribute's value do not.
pub(crate) fn img_srcs(html: &str) -> Vec<String> {
    img_tags(html)
        .iter()
        .filter(|t| t.closed)
        .filter_map(|t| t.src())
        .map(|a| decode_entities(&a.value))
        .collect()
}

/// Replaces the raw `src` value of every `<img>` (found exactly like discovery) whose
/// entity-decoded form `replacement` maps to `Some(new)`. The quoting stays as written; a
/// replaced unquoted value gets double quotes. Everything else stays byte for byte.
pub fn rewrite_image_srcs(html: &str, replacement: impl Fn(&str) -> Option<String>) -> String {
    replace_img_tags(html, |tag, t| {
        let src = t.src()?;
        let value = src.value_range.clone()?;
        let new = replacement(&decode_entities(&src.value))?;
        let quoted = value.start > 0 && matches!(tag.as_bytes()[value.start - 1], b'"' | b'\'');
        let new = if quoted { new } else { format!("\"{new}\"") };
        Some(format!("{}{new}{}", &tag[..value.start], &tag[value.end..]))
    })
}

/// One attribute of a tag: lowercase name, the byte range from the whitespace before the
/// name to the end of the value, and the value without quotes (untrimmed). `value_range` is
/// the value's own range inside the quotes, `None` for a valueless attribute.
struct TagAttr {
    name: String,
    range: Range<usize>,
    value: String,
    value_range: Option<Range<usize>>,
}

/// One `<img ...>` tag: its byte range in the HTML, its attributes (ranges relative to the
/// tag start) and whether a `>` outside quotes closed it. An unclosed tag runs to the end of
/// the input, as a browser reads it.
struct ImgTag {
    range: Range<usize>,
    attrs: Vec<TagAttr>,
    closed: bool,
}

impl ImgTag {
    /// The first `src` attribute; browsers ignore later ones.
    fn src(&self) -> Option<&TagAttr> {
        self.attrs.iter().find(|a| a.name == "src")
    }
}

/// Byte offsets of every `<img` and `<image` start tag (any case) in `html`, also of ones that
/// lie inside another tag or a comment. The HTML tree builder turns `<image>` into `<img>`.
fn img_starts(html: &str) -> Vec<usize> {
    static START: OnceLock<Regex> = OnceLock::new();
    let start =
        START.get_or_init(|| Regex::new(r"(?i)<(?:img|image)(?:[\t\n\x0C\r />]|$)").unwrap());
    let mut starts = Vec::new();
    let mut from = 0;
    while let Some(m) = start.find_at(html, from) {
        starts.push(m.start());
        from = m.start() + 1;
    }
    starts
}

/// The `<img ...>` tag starting at byte `start` of `html`. Its end is found with the
/// attribute scanner, so a `>` inside a quoted value does not end it.
fn img_tag_at(html: &str, start: usize) -> ImgTag {
    let (attrs, end) = scan_tag(&html[start..]);
    let end = end.map(|e| start + e);
    ImgTag {
        range: start..end.unwrap_or(html.len()),
        attrs,
        closed: end.is_some(),
    }
}

/// Every `<img ...>` tag of `html`, left to right, without overlaps: a start inside a tag
/// already read is skipped. An unclosed tag ends the list.
fn img_tags(html: &str) -> Vec<ImgTag> {
    let mut tags: Vec<ImgTag> = Vec::new();
    for start in img_starts(html) {
        if tags.last().is_some_and(|t| start < t.range.end) {
            continue;
        }
        let tag = img_tag_at(html, start);
        let closed = tag.closed;
        tags.push(tag);
        if !closed {
            break;
        }
    }
    tags
}

/// Rebuilds `html` with every closed `<img>` tag for which `f(tag text, tag)` gives
/// `Some(new)` replaced by `new`; all other text stays as written.
fn replace_img_tags(html: &str, mut f: impl FnMut(&str, &ImgTag) -> Option<String>) -> String {
    let mut out = String::with_capacity(html.len());
    let mut last = 0;
    for t in img_tags(html).iter().filter(|t| t.closed) {
        if let Some(new) = f(&html[t.range.clone()], t) {
            out.push_str(&html[last..t.range.start]);
            out.push_str(&new);
            last = t.range.end;
        }
    }
    out.push_str(&html[last..]);
    out
}

/// Scans the attributes of the tag at the start of `tag` (which starts with `<img` or
/// `<image`) left to right like the HTML tokenizer, so text inside a quoted value is never
/// taken for an attribute; valueless attributes have an empty value. Each step reads optional
/// whitespace, a name (anything but whitespace, `/`, `>` and `=`, though a leading `=` belongs
/// to it) and optionally `=` with a `"…"`, `'…'` or unquoted value. Returns the attributes and
/// the byte offset just after the closing `>` (also of `/>`), or `None` if the input ends first.
fn scan_tag(tag: &str) -> (Vec<TagAttr>, Option<usize>) {
    let b = tag.as_bytes();
    let ws = |i: usize| i < b.len() && b[i].is_ascii_whitespace();
    let mut attrs = Vec::new();
    // Skip `<` and the tag name.
    let mut i = 1;
    while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'/' | b'>') {
        i += 1;
    }
    loop {
        let before = i;
        while ws(i) {
            i += 1;
        }
        if i >= b.len() {
            return (attrs, None);
        }
        if b[i] == b'>' {
            return (attrs, Some(i + 1));
        }
        if b[i] == b'/' {
            // `/>` ends the tag at the `>`; a stray `/` starts no name.
            i += 1;
            continue;
        }
        let start = if i > before { i - 1 } else { i };
        let name_start = i;
        // The first byte belongs to the name even if it is `=`; quotes are name bytes too.
        i += 1;
        while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'>' | b'/' | b'=') {
            i += 1;
        }
        let name = tag[name_start..i].to_ascii_lowercase();
        let name_end = i;
        while ws(i) {
            i += 1;
        }
        let mut value_range = None;
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while ws(i) {
                i += 1;
            }
            match b.get(i) {
                Some(&q @ (b'"' | b'\'')) => {
                    let open = i + 1;
                    let close = tag[open..].find(q as char).map_or(b.len(), |p| open + p);
                    value_range = Some(open..close);
                    i = (close + 1).min(b.len());
                }
                Some(_) => {
                    let open = i;
                    while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                        i += 1;
                    }
                    value_range = Some(open..i);
                }
                None => {}
            }
        } else {
            i = name_end;
        }
        attrs.push(TagAttr {
            name,
            range: start..i,
            value: value_range
                .clone()
                .map_or(String::new(), |r| tag[r].to_string()),
            value_range,
        });
    }
}

/// Makes images keep the size the signature sets. Signatures built with mail template tools
/// carry responsive `@media` rules (e.g. `.adapt-img { width:100%!important }` below 600 px)
/// that blow a logo up to full width in narrow preview panes; a signature never needs them, so
/// every `@media` block is dropped. An `<img>` with a numeric `width`/`height` attribute and no
/// such property in its `style` also gets it as CSS, for clients that ignore the attributes.
pub fn fix_image_sizes(html: &str) -> String {
    static MEDIA: OnceLock<Regex> = OnceLock::new();
    let media = MEDIA
        .get_or_init(|| Regex::new(r"(?is)@media[^{]*\{(?:[^{}]*\{[^{}]*\})*[^{}]*\}").unwrap());
    let html = media.replace_all(html, "");
    replace_img_tags(&html, |whole, t| {
        let (mut width, mut height, mut style) = (None, None, None);
        for a in &t.attrs {
            let value = a.value.trim().to_string();
            match a.name.as_str() {
                "width" => width = Some(value),
                "height" => height = Some(value),
                "style" => style = Some((a.range.clone(), value)),
                _ => {}
            }
        }
        let numeric = |v: &Option<String>| {
            v.as_ref()
                .filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
                .cloned()
        };
        let current = style
            .as_ref()
            .map_or(String::new(), |(_, s)| s.to_ascii_lowercase());
        let has = |prop: &str| {
            current
                .split(';')
                .any(|d| d.split(':').next().is_some_and(|p| p.trim() == prop))
        };
        let mut add = String::new();
        if let Some(w) = numeric(&width).filter(|_| !has("width")) {
            add.push_str(&format!("width:{w}px;"));
            if numeric(&height).is_none() && !has("height") {
                add.push_str("height:auto;");
            }
        }
        if let Some(h) = numeric(&height).filter(|_| !has("height")) {
            add.push_str(&format!("height:{h}px;"));
        }
        if add.is_empty() {
            return None;
        }
        Some(match style {
            Some((range, value)) => {
                let sep = if value.is_empty() || value.trim_end().ends_with(';') {
                    ""
                } else {
                    ";"
                };
                let new = format!(" style=\"{}{sep}{add}\"", value.replace('"', "&quot;"));
                format!("{}{}{}", &whole[..range.start], new, &whole[range.end..])
            }
            None => {
                let end = if whole.ends_with("/>") {
                    whole.len() - 2
                } else {
                    whole.len() - 1
                };
                format!(
                    "{} style=\"{add}\"{}",
                    whole[..end].trim_end(),
                    &whole[end..]
                )
            }
        })
    })
}

/// Removes every `<img>` (or `<image>`) whose `src` points at something local (`file:`, a
/// drive path, a relative path), or that has no `src` and a local `srcset` candidate, so no
/// local path stays in a stored signature. An image whose `src` is not local keeps its tag and
/// loses only a local `srcset`. `http(s):`, `data:` and `cid:` images and images without a
/// source stay. Call after the images that could be imported were rewritten to `cid:`.
///
/// A tag is read from every `<img` start, also from one inside another tag's value or a
/// comment, and the union of all cuts is removed: a fake tag whose open quote swallows
/// the real image after it then cannot hide that image. Removing joins the text around a
/// tag, which can form a new tag (`<<img …>img src=…>`), so passes repeat until nothing changes.
pub fn remove_local_images(html: &str) -> String {
    let mut html = html.to_string();
    loop {
        let out = remove_local_images_once(&html);
        if out == html {
            return out;
        }
        html = out;
    }
}

/// One pass of [`remove_local_images`]. A tag with a local `src`, or with no `src` and a local
/// `srcset`, is removed; a tag with a remote or imported `src` and a local `srcset` keeps the
/// image and loses only that `srcset` attribute (with the whitespace before it). A later
/// duplicate `srcset` becomes the first one in the next pass and is checked then.
fn remove_local_images_once(html: &str) -> String {
    let mut remove: Vec<Range<usize>> = Vec::new();
    // The smallest start of a cut that runs to the end of the input.
    let mut to_end: Option<usize> = None;
    for start in img_starts(html) {
        if to_end.is_some_and(|s| start >= s) {
            // Everything from here on goes already; this also bounds the rescans.
            break;
        }
        // An unclosed tag runs to the end of the input; it goes too if its source is local.
        let t = img_tag_at(html, start);
        let local_srcset = t
            .attrs
            .iter()
            .find(|a| a.name == "srcset")
            .filter(|s| is_local_srcset(&s.value));
        let cut = match (t.src(), local_srcset) {
            (Some(src), _) if is_local_url(&src.value) => t.range.clone(),
            (None, Some(_)) => t.range.clone(),
            (Some(_), Some(srcset)) => start + srcset.range.start..start + srcset.range.end,
            _ => continue,
        };
        if cut.end == html.len() {
            to_end = Some(to_end.map_or(cut.start, |s| s.min(cut.start)));
        }
        remove.push(cut);
    }
    // An attribute cut can lie after the tag of a later start inside one of the tag's values.
    remove.sort_by_key(|r| r.start);
    let mut out = String::with_capacity(html.len());
    let mut last = 0;
    for r in remove {
        if r.start > last {
            out.push_str(&html[last..r.start]);
        }
        last = last.max(r.end);
    }
    out.push_str(&html[last..]);
    out
}

/// Whether an image URL (as written, entity-encoded) points at something local. Like a
/// browser's URL parser only ASCII whitespace and C0 controls are trimmed, so a leading NBSP
/// makes a relative path.
fn is_local_url(raw: &str) -> bool {
    is_local_decoded_url(&decode_entities(raw))
}

/// Whether any candidate of a `srcset` value (as written) points at something local. The
/// whole value is decoded before it is split on `,`, as a browser does, so `&#44;` separates
/// too. A character reference [`decode_entities`] leaves as written, which a browser may still
/// decode into a separator (`&comma;`, `&#44` without `;`), makes the value count as local.
/// Named references without `;` are not such a case: browsers do not decode them before `=`
/// or an alphanumeric in attributes, and none of the legacy names stands for `,` or
/// whitespace, so `?a=1&b=2` stays a remote URL.
fn is_local_srcset(raw: &str) -> bool {
    static REF: OnceLock<Regex> = OnceLock::new();
    let re = REF.get_or_init(|| {
        Regex::new(r"&(?:#[0-9]+;?|#[xX][0-9a-fA-F]+;?|[a-zA-Z][a-zA-Z0-9]*;)").unwrap()
    });
    if re
        .find_iter(raw)
        .any(|m| decode_entities(m.as_str()) == m.as_str())
    {
        return true;
    }
    decode_entities(raw)
        .split(',')
        .filter_map(|c| c.split_ascii_whitespace().next())
        .any(is_local_decoded_url)
}

/// [`is_local_url`] for a URL whose entities are decoded already.
fn is_local_decoded_url(url: &str) -> bool {
    let lower = url.trim_matches(|c: char| c <= ' ').to_ascii_lowercase();
    !["http:", "https:", "data:", "cid:"]
        .iter()
        .any(|p| lower.starts_with(p))
}

fn decode_entities(s: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"&(#[0-9]+|#[xX][0-9a-fA-F]+|[a-zA-Z]+);").unwrap());
    re.replace_all(s, |c: &regex::Captures| {
        let e = &c[1];
        let decoded = match e {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => e.strip_prefix('#').and_then(|n| {
                let v = match n.strip_prefix(['x', 'X']) {
                    Some(h) => u32::from_str_radix(h, 16).ok()?,
                    None => n.parse().ok()?,
                };
                char::from_u32(v)
            }),
        };
        decoded.map_or_else(|| c[0].to_string(), |d| d.to_string())
    })
    .into_owned()
}

pub(crate) fn html_to_text(html: &str) -> String {
    crate::mail::parts::html_to_text(html).trim().to_string()
}

/// UTF-8 first, Windows-1252 as fallback.
pub(crate) fn decode_utf8_or_1252(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned(),
    }
}

pub(crate) fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    decode_utf8_or_1252(&out)
}

/// Parses a JavaScript double-quoted string literal at the start of `s`.
/// Returns the unescaped value and the rest after the closing quote.
fn parse_js_string(s: &str) -> Option<(String, &str)> {
    let mut chars = s.char_indices();
    if chars.next()?.1 != '"' {
        return None;
    }
    let mut out = String::new();
    let mut pending_high: Option<u16> = None;
    let push_unit = |out: &mut String, pending: &mut Option<u16>, unit: u16| {
        if let Some(high) = pending.take() {
            if (0xDC00..0xE000).contains(&unit) {
                let c = 0x10000 + (((high as u32) - 0xD800) << 10) + ((unit as u32) - 0xDC00);
                out.push(char::from_u32(c).unwrap_or('\u{FFFD}'));
                return;
            }
            out.push('\u{FFFD}');
        }
        if (0xD800..0xDC00).contains(&unit) {
            *pending = Some(unit);
        } else {
            out.push(char::from_u32(unit as u32).unwrap_or('\u{FFFD}'));
        }
    };
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => {
                if pending_high.is_some() {
                    out.push('\u{FFFD}');
                }
                return Some((out, &s[i + 1..]));
            }
            '\\' => {
                let (_, e) = chars.next()?;
                let unit = match e {
                    'n' => Some('\n' as u16),
                    'r' => Some('\r' as u16),
                    't' => Some('\t' as u16),
                    'b' => Some(8),
                    'f' => Some(12),
                    'v' => Some(11),
                    '0' => Some(0),
                    'u' | 'x' => {
                        let n = if e == 'u' { 4 } else { 2 };
                        let mut v = 0u32;
                        for _ in 0..n {
                            v = v * 16 + chars.next()?.1.to_digit(16)?;
                        }
                        Some(v as u16)
                    }
                    other => {
                        if pending_high.take().is_some() {
                            out.push('\u{FFFD}');
                        }
                        out.push(other);
                        None
                    }
                };
                if let Some(u) = unit {
                    push_unit(&mut out, &mut pending_high, u);
                }
            }
            c => {
                if pending_high.take().is_some() {
                    out.push('\u{FFFD}');
                }
                out.push(c);
            }
        }
    }
    None
}

mod thunderbird {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    #[derive(Default)]
    struct Identity {
        useremail: Option<String>,
        full_name: Option<String>,
        html_sig_text: Option<String>,
        html_sig_format: bool,
        attach_signature: bool,
        sig_file: Option<String>,
    }

    pub fn discover(root: &Path) -> Vec<Candidate> {
        let Some(ini) = read_capped(&root.join("profiles.ini"), MAX_CONFIG_FILE_BYTES) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for dir in profile_dirs(root, &decode_utf8_or_1252(&ini)) {
            let Some(prefs) = read_capped(&dir.join("prefs.js"), MAX_CONFIG_FILE_BYTES) else {
                continue;
            };
            let profile = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            out.extend(from_prefs(&profile, &decode_utf8_or_1252(&prefs)));
        }
        out
    }

    fn profile_dirs(root: &Path, ini: &str) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = Vec::new();
        let mut section_is_profile = false;
        let (mut path, mut relative): (Option<String>, bool) = (None, true);
        let flush = |path: &mut Option<String>, relative: &mut bool, dirs: &mut Vec<PathBuf>| {
            if let Some(p) = path.take() {
                let p = PathBuf::from(p);
                let full = if *relative { root.join(p) } else { p };
                if !dirs.contains(&full) {
                    dirs.push(full);
                }
            }
            *relative = true;
        };
        for line in ini.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                flush(&mut path, &mut relative, &mut dirs);
                section_is_profile = line.to_ascii_lowercase().starts_with("[profile");
            } else if section_is_profile {
                if let Some((k, v)) = line.split_once('=') {
                    match k.trim().to_ascii_lowercase().as_str() {
                        "path" => path = Some(v.trim().to_string()),
                        "isrelative" => relative = v.trim() != "0",
                        _ => {}
                    }
                }
            }
        }
        flush(&mut path, &mut relative, &mut dirs);
        dirs
    }

    fn from_prefs(profile: &str, prefs: &str) -> Vec<Candidate> {
        static LINE: OnceLock<Regex> = OnceLock::new();
        static LOOSE: OnceLock<Regex> = OnceLock::new();
        let line_re = LINE.get_or_init(|| {
            Regex::new(r#"^user_pref\("mail\.identity\.([^."]+)\.([^"]+)",\s*(.*)\);\s*$"#).unwrap()
        });
        let loose_re =
            LOOSE.get_or_init(|| Regex::new(r#"^user_pref\("mail\.identity\.([^."]+)\."#).unwrap());
        let mut ids: BTreeMap<String, Identity> = BTreeMap::new();
        let mut broken: BTreeSet<String> = BTreeSet::new();
        for line in prefs.lines() {
            let line = line.trim();
            let Some(caps) = line_re.captures(line) else {
                if let Some(c) = loose_re.captures(line) {
                    broken.insert(c[1].to_string());
                }
                continue;
            };
            let (id, key, value) = (&caps[1], &caps[2], caps[3].trim());
            let ident = ids.entry(id.to_string()).or_default();
            let is_string = matches!(key, "useremail" | "fullName" | "htmlSigText" | "sig_file");
            let is_bool = matches!(key, "htmlSigFormat" | "attach_signature");
            if is_string {
                match parse_js_string(value) {
                    Some((s, "")) => match key {
                        "useremail" => ident.useremail = Some(s),
                        "fullName" => ident.full_name = Some(s),
                        "htmlSigText" => ident.html_sig_text = Some(s),
                        _ => ident.sig_file = Some(s),
                    },
                    _ => {
                        broken.insert(id.to_string());
                    }
                }
            } else if is_bool {
                match value {
                    "true" => set_bool(ident, key, true),
                    "false" => set_bool(ident, key, false),
                    _ => {
                        broken.insert(id.to_string());
                    }
                }
            }
        }
        let mut out = Vec::new();
        for (id, ident) in ids {
            if broken.contains(&id) {
                continue;
            }
            if let Some(c) = candidate(profile, &id, ident) {
                out.push(c);
            }
        }
        out
    }

    fn set_bool(ident: &mut Identity, key: &str, v: bool) {
        if key == "htmlSigFormat" {
            ident.html_sig_format = v;
        } else {
            ident.attach_signature = v;
        }
    }

    fn candidate(profile: &str, id: &str, ident: Identity) -> Option<Candidate> {
        // (content, is html)
        let mut body: Option<(String, bool)> = None;
        if ident.attach_signature {
            if let Some(file) = ident.sig_file.as_deref().filter(|f| !f.is_empty()) {
                if let Some(bytes) = read_capped(Path::new(file), MAX_SIGNATURE_FILE_BYTES) {
                    let ext_html = Path::new(file)
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|e| matches!(e.to_ascii_lowercase().as_str(), "htm" | "html"))
                        .unwrap_or(false);
                    let content = decode_utf8_or_1252(&bytes);
                    if !content.trim().is_empty() {
                        body = Some((content, ext_html || ident.html_sig_format));
                    }
                }
            }
        }
        if body.is_none() {
            if let Some(t) = ident
                .html_sig_text
                .as_deref()
                .filter(|t| !t.trim().is_empty())
            {
                body = Some((t.to_string(), ident.html_sig_format));
            }
        }
        let (content, is_html) = body?;
        let address = ident.useremail.filter(|a| !a.trim().is_empty());
        let name = ident
            .full_name
            .filter(|n| !n.trim().is_empty())
            .or_else(|| address.clone())
            .unwrap_or_else(|| id.to_string());
        let (text, html, images, skipped_images) = if is_html {
            let mut set = ImageSet::default();
            for src in img_srcs(&content) {
                match classify_src(&src) {
                    SrcKind::Untouched => {}
                    SrcKind::Local(path) => {
                        // A missing file is reported as skipped by `add`.
                        set.add(&src, path);
                    }
                    SrcKind::Rejected(reason) => set.skip(&src, reason),
                }
            }
            (
                html_to_text(&content),
                Some(content),
                set.images,
                set.skipped,
            )
        } else {
            (
                crate::util::normalize_newlines(content.trim()),
                None,
                Vec::new(),
                Vec::new(),
            )
        };
        Some(Candidate {
            id: format!("tb:{profile}:{id}"),
            source: Source::Thunderbird,
            name,
            address,
            text,
            html,
            images,
            skipped_images,
        })
    }

    enum SrcKind {
        /// http(s), data, cid: stay in the HTML as they are.
        Untouched,
        Local(PathBuf),
        Rejected(SkipReason),
    }

    /// Only drive-absolute `file:///C:/...` URLs are local images; UNC shares and
    /// relative paths are rejected.
    fn classify_src(src: &str) -> SrcKind {
        let src = src.trim();
        let lower = src.to_ascii_lowercase();
        if ["http:", "https:", "data:", "cid:", "mailto:"]
            .iter()
            .any(|p| lower.starts_with(p))
        {
            return SrcKind::Untouched;
        }
        if !lower.starts_with("file:///") {
            return SrcKind::Rejected(if lower.starts_with("file:") {
                SkipReason::NotLocalDrive
            } else {
                SkipReason::RelativePath
            });
        }
        let decoded = percent_decode(&src["file:///".len()..]);
        let b = decoded.as_bytes();
        let drive_absolute = b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b[2] == b'/' || b[2] == b'\\');
        if !drive_absolute {
            return SrcKind::Rejected(SkipReason::NotLocalDrive);
        }
        if decoded.split(['/', '\\']).any(|c| c == "..") {
            return SrcKind::Rejected(SkipReason::ParentDirectory);
        }
        SrcKind::Local(PathBuf::from(decoded))
    }
}

mod outlook {
    use super::*;
    use std::path::Path;

    pub fn discover(root: &Path) -> Vec<Candidate> {
        let Ok(rd) = std::fs::read_dir(root) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for entry in rd.flatten() {
            let path = entry.path();
            let is_htm = path.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.eq_ignore_ascii_case("htm"))
                    .unwrap_or(false);
            if !is_htm {
                continue;
            }
            if let Some(c) = candidate(root, &path) {
                out.push(c);
            }
        }
        out
    }

    fn candidate(root: &Path, path: &Path) -> Option<Candidate> {
        let stem = path.file_stem()?.to_string_lossy().into_owned();
        let raw = read_capped(path, MAX_SIGNATURE_FILE_BYTES)?;
        let html = clean_html(&decode_html(&raw));
        if html.trim().is_empty() {
            return None;
        }
        let text = read_capped(&path.with_extension("txt"), MAX_SIGNATURE_FILE_BYTES)
            .map(|b| crate::util::normalize_newlines(decode_txt(&b).trim()))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| html_to_text(&html));
        if text.is_empty() && img_tags(&html).is_empty() {
            // Nothing visible: an empty template, not a signature.
            return None;
        }
        let address = {
            static RE: OnceLock<Regex> = OnceLock::new();
            let re = RE.get_or_init(|| Regex::new(r"\(([^()\s]+@[^()\s]+)\)\s*$").unwrap());
            re.captures(&stem).map(|c| c[1].to_string())
        };
        let mut set = ImageSet::default();
        for src in img_srcs(&html) {
            collect_image(root, &stem, &src, &mut set);
        }
        Some(Candidate {
            id: format!("ol:{stem}"),
            source: Source::Outlook,
            name: stem,
            address,
            text,
            html: Some(html),
            images: set.images,
            skipped_images: set.skipped,
        })
    }

    /// Charset from the HTML's `<meta>`; Windows-1252 by default.
    fn decode_html(bytes: &[u8]) -> String {
        let head = String::from_utf8_lossy(&bytes[..bytes.len().min(2048)]).to_lowercase();
        static RE: OnceLock<Regex> = OnceLock::new();
        let re = RE.get_or_init(|| Regex::new(r#"charset\s*=\s*["']?([a-z0-9_\-]+)"#).unwrap());
        let enc = re
            .captures(&head)
            .and_then(|c| encoding_rs::Encoding::for_label(c[1].as_bytes()))
            .unwrap_or(encoding_rs::WINDOWS_1252);
        enc.decode(bytes).0.into_owned()
    }

    fn decode_txt(bytes: &[u8]) -> String {
        if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
            return encoding_rs::UTF_16LE
                .decode_without_bom_handling(rest)
                .0
                .into_owned();
        }
        if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
            return encoding_rs::UTF_16BE
                .decode_without_bom_handling(rest)
                .0
                .into_owned();
        }
        if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
            return String::from_utf8_lossy(rest).into_owned();
        }
        encoding_rs::WINDOWS_1252.decode(bytes).0.into_owned()
    }

    /// Reduces Outlook's full HTML document to what a signature needs: the `<style>`
    /// blocks of the head, then the content of the body. Outlook-only conditional
    /// comments (`[if ... mso ...]`), namespaced tags (`<o:p>`, `<v:...>`), `<xml>` blocks
    /// and the document wrapper (`<html>`, `<head>`, `<meta>`, `<title>`) are dropped;
    /// `[if !mso]` content (meant for everyone but Outlook) is kept.
    fn clean_html(html: &str) -> String {
        static COND: OnceLock<Regex> = OnceLock::new();
        static NEGATED: OnceLock<Regex> = OnceLock::new();
        static STYLE: OnceLock<Regex> = OnceLock::new();
        static BODY: OnceLock<Regex> = OnceLock::new();
        static XML: OnceLock<Regex> = OnceLock::new();
        static JUNK: OnceLock<Regex> = OnceLock::new();
        let cond = COND.get_or_init(|| {
            Regex::new(r"(?is)<!--\[if\b([^\]]*\bmso\b[^\]]*)\]>(.*?)<!\[endif\]-->").unwrap()
        });
        let negated = NEGATED.get_or_init(|| Regex::new(r"(?i)!\s*mso\b").unwrap());
        let s = cond.replace_all(html, |c: &regex::Captures| {
            if negated.is_match(&c[1]) {
                let inner = &c[2];
                let inner = inner.strip_prefix("<!-->").unwrap_or(inner);
                inner.strip_suffix("<!--").unwrap_or(inner).to_string()
            } else {
                String::new()
            }
        });
        let xml = XML.get_or_init(|| Regex::new(r"(?is)<xml\b.*?</xml>").unwrap());
        let s = xml.replace_all(&s, "");
        let style = STYLE.get_or_init(|| Regex::new(r"(?is)<style\b.*?</style>").unwrap());
        let body = BODY.get_or_init(|| Regex::new(r"(?is)<body\b[^>]*>(.*)</body\s*>").unwrap());
        let (head, content) = match body.captures(&s) {
            Some(c) => {
                let m = c.get(1).unwrap();
                let start = c.get(0).unwrap().start();
                (s[..start].to_string(), m.as_str().to_string())
            }
            // No body tag: the styles of a head, if any, and everything else as is.
            None => match s.split_once("</head>") {
                Some((h, rest)) => (h.to_string(), rest.to_string()),
                None => (String::new(), s.to_string()),
            },
        };
        let styles: String = style
            .find_iter(&head)
            .map(|m| m.as_str())
            .collect::<Vec<_>>()
            .concat();
        let junk = JUNK.get_or_init(|| {
            Regex::new(
                r"(?is)<!DOCTYPE[^>]*>|</?(?:html|head|body|meta|title|link)\b[^>]*>|</?(?:o|v|w|st1):[a-z0-9]+\b[^>]*>",
            )
            .unwrap()
        });
        let content = junk.replace_all(&content, "");
        format!("{styles}{}", content.trim())
    }

    fn collect_image(root: &Path, stem: &str, src: &str, set: &mut ImageSet) {
        let lower = src.trim().to_ascii_lowercase();
        let remote = ["http:", "https:", "data:", "cid:", "mailto:"];
        if remote.iter().any(|p| lower.starts_with(p)) {
            return;
        }
        let decoded = percent_decode(src.trim()).replace('\\', "/");
        let escapes = decoded.starts_with('/')
            || decoded.split('/').any(|c| c == "..")
            || decoded.chars().nth(1) == Some(':')
            || lower.starts_with("file:");
        let rel = decoded.strip_prefix("./").unwrap_or(&decoded);
        let folder = [format!("{stem}-Dateien"), format!("{stem}_files")]
            .into_iter()
            .find(|f| {
                rel.len() > f.len()
                    && rel.is_char_boundary(f.len())
                    && rel[..f.len()].eq_ignore_ascii_case(f)
                    && rel.as_bytes()[f.len()] == b'/'
            });
        let (Some(folder), false) = (folder, escapes) else {
            set.skip(src, SkipReason::OutsideImageFolder);
            return;
        };
        let file_rel = &rel[folder.len() + 1..];
        let Ok(canon_root) = root.join(&folder).canonicalize() else {
            set.skip(src, SkipReason::ImageFolderNotFound);
            return;
        };
        match canon_root.join(file_rel).canonicalize() {
            Ok(p) if p.starts_with(&canon_root) => set.add(src, p),
            Ok(_) => set.skip(src, SkipReason::OutsideImageFolder),
            Err(_) => set.skip(src, SkipReason::FileNotFound),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::Path;

    fn write(dir: &Path, rel: &str, bytes: &[u8]) {
        let p = dir.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, bytes).unwrap();
    }

    fn cp1252(s: &str) -> Vec<u8> {
        encoding_rs::WINDOWS_1252.encode(s).0.into_owned()
    }

    fn utf16le_bom(s: &str) -> Vec<u8> {
        let mut v = vec![0xFF, 0xFE];
        for u in s.encode_utf16() {
            v.extend_from_slice(&u.to_le_bytes());
        }
        v
    }

    // Only the extension and size are checked, so a PNG header is enough.
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n0000";

    fn tb_root(tmp: &Path, prefs: &str) -> Roots {
        let root = tmp.join("Thunderbird");
        write(
            &root,
            "profiles.ini",
            b"[Profile0]\nName=default\nIsRelative=1\nPath=Profiles/abc.default\nDefault=1\n",
        );
        write(&root, "Profiles/abc.default/prefs.js", prefs.as_bytes());
        Roots {
            thunderbird: Some(root),
            outlook: None,
        }
    }

    #[test]
    fn rewrite_replaces_decoded_matches_and_keeps_the_rest() {
        let html = r#"<p><img src="a&amp;b.png" alt="x"> <IMG SRC='a&amp;b.png'><img src=c.png><img data-src="c.png" src="http://x/y.png"></p>"#;
        let out = rewrite_image_srcs(html, |r| match r {
            "a&b.png" => Some("cid:img1@mailbrain".to_string()),
            "c.png" => Some("cid:img2@mailbrain".to_string()),
            _ => None,
        });
        assert_eq!(
            out,
            r#"<p><img src="cid:img1@mailbrain" alt="x"> <IMG SRC='cid:img1@mailbrain'><img src="cid:img2@mailbrain"><img data-src="c.png" src="http://x/y.png"></p>"#
        );
    }

    #[test]
    fn missing_roots_give_empty_list() {
        assert!(discover(&Roots::default()).is_empty());
        let tmp = tempfile::tempdir().unwrap();
        let roots = Roots {
            thunderbird: Some(tmp.path().join("nope")),
            outlook: Some(tmp.path().join("nope2")),
        };
        assert!(discover(&roots).is_empty());
    }

    #[test]
    fn roots_derive_from_appdata() {
        let r = roots_from_appdata(Some("C:\\Users\\x\\AppData\\Roaming".into()));
        assert_eq!(
            r.thunderbird.unwrap(),
            PathBuf::from("C:\\Users\\x\\AppData\\Roaming").join("Thunderbird")
        );
        assert_eq!(
            r.outlook.unwrap(),
            PathBuf::from("C:\\Users\\x\\AppData\\Roaming")
                .join("Microsoft")
                .join("Signatures")
        );
        assert_eq!(roots_from_appdata(None), Roots::default());
    }

    #[test]
    fn js_string_escapes() {
        let (s, rest) = parse_js_string(r#""a\"b\\c\nd\u00fcé\ud83d\ude00\x41")"#).unwrap();
        assert_eq!(s, "a\"b\\c\ndüé😀A");
        assert_eq!(rest, ")");
        assert!(parse_js_string(r#""unterminated"#).is_none());
        assert!(parse_js_string("true").is_none());
    }

    #[test]
    fn thunderbird_html_identity_with_umlauts_and_escapes() {
        let tmp = tempfile::tempdir().unwrap();
        let prefs = concat!(
            "// comment\n",
            "user_pref(\"mail.identity.id1.useremail\", \"max@example.com\");\n",
            "user_pref(\"mail.identity.id1.fullName\", \"Max Müller\");\n",
            "user_pref(\"mail.identity.id1.htmlSigFormat\", true);\n",
            "user_pref(\"mail.identity.id1.htmlSigText\", \"<p>Gr\\u00fc\\u00dfe<br>Max M\u{fc}ller \\\"CEO\\\"</p>\");\n",
        );
        let roots = tb_root(tmp.path(), prefs);
        let found = discover(&roots);
        assert_eq!(found.len(), 1);
        let c = &found[0];
        assert_eq!(c.id, "tb:abc.default:id1");
        assert_eq!(c.source, Source::Thunderbird);
        assert_eq!(c.name, "Max Müller");
        assert_eq!(c.address.as_deref(), Some("max@example.com"));
        assert_eq!(
            c.html.as_deref(),
            Some("<p>Grüße<br>Max Müller \"CEO\"</p>")
        );
        assert!(c.text.contains("Grüße"));
        assert!(c.text.contains("Max Müller \"CEO\""));
        assert!(!c.text.contains('<'));
    }

    #[test]
    fn thunderbird_plain_file_and_skips() {
        let tmp = tempfile::tempdir().unwrap();
        let sig_dir = tmp.path().join("sigs");
        write(&sig_dir, "s.txt", &cp1252("Grüße\nOlli"));
        let prefs = format!(
            concat!(
                "user_pref(\"mail.identity.id1.htmlSigText\", \"Viele Gr\\u00fc\\u00dfe\\nMax\");\n",
                "user_pref(\"mail.identity.id2.attach_signature\", true);\n",
                "user_pref(\"mail.identity.id2.sig_file\", \"{}\");\n",
                "user_pref(\"mail.identity.id3.useremail\", \"none@example.com\");\n",
                "user_pref(\"mail.identity.id4.useremail\", \"broken@example.com\");\n",
                "user_pref(\"mail.identity.id4.htmlSigText\", \"unterminated);\n",
            ),
            sig_dir.join("s.txt").to_string_lossy().replace('\\', "\\\\")
        );
        let roots = tb_root(tmp.path(), &prefs);
        let found = discover(&roots);
        let ids: Vec<_> = found.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["tb:abc.default:id1", "tb:abc.default:id2"]);
        assert_eq!(found[0].text, "Viele Grüße\nMax");
        assert!(found[0].html.is_none());
        assert_eq!(found[1].text, "Grüße\nOlli");
        assert!(found[1].html.is_none());
    }

    #[test]
    fn thunderbird_html_file_keeps_html() {
        let tmp = tempfile::tempdir().unwrap();
        let sig = tmp.path().join("sig.html");
        fs::write(&sig, "<b>Fett</b> und <i>kursiv</i>").unwrap();
        let prefs = format!(
            "user_pref(\"mail.identity.id1.attach_signature\", true);\nuser_pref(\"mail.identity.id1.sig_file\", \"{}\");\n",
            sig.to_string_lossy().replace('\\', "\\\\")
        );
        let found = discover(&tb_root(tmp.path(), &prefs));
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].html.as_deref(),
            Some("<b>Fett</b> und <i>kursiv</i>")
        );
        assert!(found[0].text.contains("Fett"));
    }

    // Only drive-absolute paths (file:///C:/...) count as local images: Windows only.
    #[cfg(windows)]
    #[test]
    fn thunderbird_local_images_need_to_exist() {
        let tmp = tempfile::tempdir().unwrap();
        let img = tmp.path().join("pics").join("logo.png");
        write(tmp.path(), "pics/logo.png", PNG);
        let url = format!("file:///{}", img.to_string_lossy().replace('\\', "/"));
        let html = format!(
            "<img src=\\\"{url}\\\"><img src=\\\"file:///C:/definitely/missing.png\\\"><img src=\\\"https://example.com/a.png\\\"><img src=\\\"data:image/png;base64,AAAA\\\">"
        );
        let prefs = format!(
            "user_pref(\"mail.identity.id1.htmlSigFormat\", true);\nuser_pref(\"mail.identity.id1.htmlSigText\", \"{html}\");\n"
        );
        let found = discover(&tb_root(tmp.path(), &prefs));
        let c = &found[0];
        assert_eq!(c.images.len(), 1);
        assert_eq!(c.images[0].reference, url);
        assert_eq!(c.images[0].content_type, "image/png");
        assert_eq!(c.images[0].size, PNG.len() as u64);
        assert_eq!(
            c.skipped_images,
            vec![SkippedImage {
                label: "missing.png".into(),
                reason: SkipReason::FileNotFound
            }]
        );
        let html = c.html.as_ref().unwrap();
        assert!(html.contains("https://example.com/a.png"));
        assert!(html.contains("data:image/png;base64,AAAA"));
        let (bytes, ct) = load_image(c, &url).unwrap();
        assert_eq!(bytes, PNG);
        assert_eq!(ct, "image/png");
        assert!(load_image(c, "file:///C:/etc/passwd").is_err());
    }

    #[test]
    fn media_rules_are_dropped_and_other_styles_kept() {
        let html = concat!(
            "<style>#outlook a { padding:0; } @media only screen and (max-width:600px) ",
            "{ p, a { line-height:150%!important } .adapt-img { width:100%!important; ",
            "height:auto!important } } strong { font-weight:bolder!important; }</style>",
            "<p>Gruß</p>"
        );
        let out = fix_image_sizes(html);
        assert!(!out.contains("@media"), "{out}");
        assert!(!out.contains("adapt-img"), "{out}");
        assert!(out.contains("#outlook a { padding:0; }"), "{out}");
        assert!(
            out.contains("strong { font-weight:bolder!important; }"),
            "{out}"
        );
        assert!(out.contains("<p>Gruß</p>"), "{out}");
    }

    #[test]
    fn width_attribute_is_mirrored_into_the_style() {
        // The real Thunderbird case: width attribute, style without width.
        let out = fix_image_sizes(
            r#"<img src="https://x.at/l.png" alt="Logo" width="150" class="adapt-img" style="display:block;border:0;margin:0">"#,
        );
        assert!(
            out.contains(r#"style="display:block;border:0;margin:0;width:150px;height:auto;""#),
            "{out}"
        );
        assert!(out.contains(r#"width="150""#), "{out}");
        // No style attribute at all; self-closing tag; height given.
        let out = fix_image_sizes(r#"<img src="cid:a" width=80 height='40' />"#);
        assert_eq!(
            out,
            r#"<img src="cid:a" width=80 height='40' style="width:80px;height:40px;"/>"#
        );
        // A width already in the style wins; nothing changes.
        let tag = r#"<img src="cid:a" width="150" style="width: 120px">"#;
        assert_eq!(fix_image_sizes(tag), tag);
        // Percent or empty widths are left alone.
        let tag = r#"<img src="cid:a" width="50%">"#;
        assert_eq!(fix_image_sizes(tag), tag);
    }

    #[test]
    fn size_words_inside_other_attribute_values_are_ignored() {
        let tag = r#"<img src="cid:a" alt="a width=300 b">"#;
        assert_eq!(fix_image_sizes(tag), tag);
        assert_eq!(
            fix_image_sizes(r#"<img src="cid:a" title='a style="color:red"' width="80">"#),
            r#"<img src="cid:a" title='a style="color:red"' width="80" style="width:80px;height:auto;">"#
        );
    }

    #[test]
    fn a_src_inside_another_attribute_value_is_not_the_source() {
        let tag = r#"<img alt=' src=http://x' src='C:\a.png'>"#;
        assert_eq!(img_srcs(tag), vec![r"C:\a.png".to_string()]);
        assert_eq!(remove_local_images(&format!("<p>a{tag}b</p>")), "<p>ab</p>");
        assert_eq!(
            rewrite_image_srcs(tag, |s| (s == r"C:\a.png").then(|| "cid:1".to_string())),
            r#"<img alt=' src=http://x' src='cid:1'>"#
        );
    }

    #[test]
    fn data_src_is_still_no_source() {
        assert_eq!(
            img_srcs(r#"<img data-src="a.png" src="https://x/b.png">"#),
            vec!["https://x/b.png".to_string()]
        );
        assert!(img_srcs(r#"<img data-src="a.png">"#).is_empty());
    }

    #[test]
    fn a_quoted_gt_does_not_end_the_tag() {
        let tag = r#"<img alt="a>b" src="C:\x.png">"#;
        assert_eq!(img_srcs(tag), vec![r"C:\x.png".to_string()]);
        assert_eq!(remove_local_images(&format!("<p>a{tag}b</p>")), "<p>ab</p>");
        assert_eq!(
            fix_image_sizes(r#"<img alt="a>b" width="80">"#),
            r#"<img alt="a>b" width="80" style="width:80px;height:auto;">"#
        );
        assert_eq!(
            rewrite_image_srcs(tag, |s| (s == r"C:\x.png").then(|| "cid:1".to_string())),
            r#"<img alt="a>b" src="cid:1">"#
        );
    }

    #[test]
    fn an_unclosed_tag_runs_to_the_end_and_is_removed_only_when_local() {
        let html = r#"<p>a<img src="C:\x.png" alt="b>c"#;
        assert_eq!(remove_local_images(html), "<p>a");
        let html = r#"<p>a<img src="https://x/y.png" alt="b>c"#;
        assert_eq!(remove_local_images(html), html);
        // The other functions leave it as written.
        let html = r#"<p>a<img src="C:\x.png" width="80" alt="b>c"#;
        assert!(img_srcs(html).is_empty());
        assert_eq!(fix_image_sizes(html), html);
        assert_eq!(
            rewrite_image_srcs(html, |_| Some("cid:1".to_string())),
            html
        );
    }

    #[test]
    fn local_sources_in_odd_but_valid_markup_are_removed() {
        for tag in [
            r#"<IMG SRC="C:\a.png">"#,
            r#"<img Src='C:\a.png'>"#,
            r"<img src=C:\a.png>",
            r"<img src=Sig-Dateien/a.png/>",
            r#"<img src = "C:\a.png" >"#,
            "<img\tsrc\n=\n'C:\\a.png'>",
            r#"<img src="C:\a.png"/>"#,
            r#"<img src="C:\a.png" />"#,
            r#"<img/src="C:\a.png">"#,
            r#"<img alt="x"src="C:\a.png">"#,
            r#"<img src="C:\a.png" src="https://x/y.png">"#,
            r#"<img src="&#67;:\a.png">"#,
        ] {
            assert_eq!(remove_local_images(&format!("a{tag}b")), "ab", "{tag}");
        }
        // The first `src` decides, as in browsers.
        let tag = r#"<img src="https://x/y.png" src="C:\a.png">"#;
        assert_eq!(remove_local_images(tag), tag);
    }

    /// Runs `remove_local_images` on each input and fails with every mismatch at once.
    fn assert_removed(cases: &[(&str, &str)]) {
        let wrong: Vec<_> = cases
            .iter()
            .map(|(html, want)| (*html, remove_local_images(html), *want))
            .filter(|(_, got, want)| got != want)
            .collect();
        assert!(wrong.is_empty(), "(input, got, want): {wrong:#?}");
    }

    #[test]
    fn a_fake_img_inside_a_value_or_comment_does_not_hide_the_real_one() {
        assert_removed(&[
            (
                r#"x<a title='<img alt="'><img src="C:\a.png">y"#,
                r#"x<a title='<img alt="'>y"#,
            ),
            (
                r#"x<!-- <img alt=" --><img src="C:\a.png">y"#,
                r#"x<!-- <img alt=" -->y"#,
            ),
            // A local image inside a comment goes too.
            (r#"x<!-- <img src="C:\a.png"> -->y"#, "x<!--  -->y"),
        ]);
    }

    #[test]
    fn quotes_and_equals_signs_belong_to_attribute_names() {
        assert_removed(&[
            (r#"x<img a"='x b=' src="C:\a.png">y"#, "xy"),
            (r#"x<img "='x b=' src="C:\a.png">y"#, "xy"),
        ]);
    }

    #[test]
    fn local_srcset_candidates_and_image_tags_are_removed() {
        let remote =
            r#"<img src="https://x/a.png" srcset="https://x/b.png 2x, https://x/c.png 3x">"#;
        assert_removed(&[
            (
                r#"x<img src="https://x/a.png" srcset="C:\a.png 2x">y"#,
                r#"x<img src="https://x/a.png">y"#,
            ),
            (r#"x<img srcset="file:///C:/a.png">y"#, "xy"),
            (r#"x<image src="C:\a.png">y"#, "xy"),
            (r#"x<IMAGE SRC="C:\a.png">y"#, "xy"),
            // A leading NBSP makes a browser read a relative path.
            ("x<img src=\"\u{a0}https://x/a.png\">y", "xy"),
            (remote, remote),
            (
                r#"<imagemap src="C:\a.png">"#,
                r#"<imagemap src="C:\a.png">"#,
            ),
        ]);
    }

    #[test]
    fn a_local_srcset_beside_an_imported_src_loses_only_the_srcset() {
        assert_removed(&[
            (
                r#"<img src="cid:img1@mailbrain" srcset="Sig-Dateien/logo@2x.png 2x" alt="L">"#,
                r#"<img src="cid:img1@mailbrain" alt="L">"#,
            ),
            (r#"x<img srcset="C:\a.png 2x">y"#, "xy"),
            (
                r#"x<img src="C:\a.png" srcset="https://x/a.png 2x">y"#,
                "xy",
            ),
            // A local image inside a value before the srcset goes as well.
            (
                r#"x<img src="cid:a" alt="<img src=C:\b.png>" srcset="C:\c.png 2x">y"#,
                r#"x<img src="cid:a" alt="">y"#,
            ),
        ]);
    }

    #[test]
    fn encoded_srcset_separators_do_not_hide_a_local_candidate() {
        let remote = r#"<img srcset="https://x/a.png?a=1&amp;b=2 1x">"#;
        assert_removed(&[
            (
                r#"x<img srcset="https://x/a.png 1x&#44; C:\b.png 2x">y"#,
                "xy",
            ),
            (
                r#"x<img srcset="https://x/a.png 1x&comma; C:\b.png 2x">y"#,
                "xy",
            ),
            (
                r#"x<img srcset="https://x/a.png 1x&#44 C:\b.png 2x">y"#,
                "xy",
            ),
            (remote, remote),
        ]);
    }

    #[test]
    fn removal_does_not_join_text_into_a_new_local_image() {
        let out = remove_local_images(r#"<<img src="C:\a.png">img src="C:\b.png">"#);
        assert!(!out.to_ascii_lowercase().contains("<img"), "{out}");
        assert_removed(&[(r#"a<img src="C:\a.png">b<img src="C:\b.png">c"#, "abc")]);
    }

    #[test]
    fn outlook_signature_with_only_an_uppercase_img_tag_is_a_candidate() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Signatures");
        write(
            &root,
            "Bild.htm",
            b"<HTML><BODY><IMG SRC=\"https://example.com/x.png\"></BODY></HTML>",
        );
        let found = discover(&Roots {
            thunderbird: None,
            outlook: Some(root),
        });
        assert_eq!(
            found.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            vec!["Bild"]
        );
    }

    #[test]
    fn unresolved_local_images_are_removed_remote_ones_stay() {
        let html = concat!(
            "<p>a<img src=\"file:///C:/x/missing.png\" alt=x>",
            "<img src='Sig-Dateien/big.png'><img src=C:\\x\\y.png>",
            "<img src=\"https://example.com/a.png\"><img src=\"HTTP://example.com/b.png\">",
            "<img src=\"data:image/png;base64,AAAA\"><img src=\"cid:img1@mailbrain\">",
            "<img alt=\"no src\">b</p>"
        );
        assert_eq!(
            remove_local_images(html),
            concat!(
                "<p>a",
                "<img src=\"https://example.com/a.png\"><img src=\"HTTP://example.com/b.png\">",
                "<img src=\"data:image/png;base64,AAAA\"><img src=\"cid:img1@mailbrain\">",
                "<img alt=\"no src\">b</p>"
            )
        );
    }

    #[test]
    fn outlook_signature_without_text_and_images_is_not_a_candidate() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Signatures");
        let doc = "<html><head><style>p {margin:0}</style></head><body><p><o:p>&nbsp;</o:p></p></body></html>";
        write(&root, "Leer.htm", doc.as_bytes());
        write(
            &root,
            "Bild.htm",
            b"<html><body><img src=\"https://example.com/x.png\"></body></html>",
        );
        let found = discover(&Roots {
            thunderbird: None,
            outlook: Some(root),
        });
        assert_eq!(
            found.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
            vec!["Bild"]
        );
    }

    #[test]
    fn source_names_are_the_stored_values() {
        assert_eq!(Source::Thunderbird.as_str(), "thunderbird");
        assert_eq!(Source::Outlook.as_str(), "outlook");
    }

    #[test]
    fn outlook_document_without_body_keeps_head_styles() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Signatures");
        write(
            &root,
            "Kopf.htm",
            &cp1252("<head><style>p{}</style></head><p>Gr\u{fc}\u{df}</p>"),
        );
        let found = discover(&Roots {
            thunderbird: None,
            outlook: Some(root),
        });
        assert_eq!(
            found[0].html,
            Some("<style>p{}</style><p>Gr\u{fc}\u{df}</p>".into())
        );
    }

    #[test]
    fn outlook_document_is_reduced_to_styles_and_body_content() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Signatures");
        let doc = concat!(
            "<!DOCTYPE html PUBLIC \"-//W3C//DTD HTML 4.0//EN\">\r\n",
            "<html xmlns:v=\"urn:schemas-microsoft-com:vml\" xmlns:o=\"urn:schemas-microsoft-com:office:office\" lang=DE>\r\n",
            "<head><meta http-equiv=Content-Type content=\"text/html; charset=windows-1252\">",
            "<meta name=Generator content=\"Microsoft Word 15\"><title>Sig</title>",
            "<!--[if gte mso 9]><xml><o:OfficeDocumentSettings><o:AllowPNG/></o:OfficeDocumentSettings></xml><![endif]-->",
            "<style><!-- p.MsoNormal {margin:0cm} --></style>",
            "<!--[if gte mso 10]><style>table.MsoNormalTable{mso-style-name:x}</style><![endif]-->",
            "</head>\r\n<body lang=DE-AT style='word-wrap:break-word'><div class=WordSection1>",
            "<p class=MsoNormal>Gr\u{fc}\u{df}e<o:p></o:p></p>",
            "<!--[if !mso]><!-->visible<!--<![endif]-->",
            "<!--[if gte mso 9]>hidden<![endif]-->",
            "</div></body></html>"
        );
        write(&root, "Sig.htm", &cp1252(doc));
        let found = discover(&Roots {
            thunderbird: None,
            outlook: Some(root),
        });
        let html = found[0].html.clone().unwrap();
        assert!(html.starts_with("<style>"), "{html}");
        assert!(html.contains("p.MsoNormal"), "{html}");
        for gone in [
            "<html",
            "</html",
            "<head",
            "</head",
            "<body",
            "</body",
            "<meta",
            "<title",
            "<!DOCTYPE",
            "xmlns",
            "<o:",
            "</o:",
            "<xml",
            "OfficeDocumentSettings",
            "hidden",
            "[if",
            "table.MsoNormalTable",
        ] {
            assert!(!html.contains(gone), "{gone}: {html}");
        }
        assert!(
            html.contains("<p class=MsoNormal>Gr\u{fc}\u{df}e</p>"),
            "{html}"
        );
        assert!(html.contains("visible"), "{html}");
        assert!(html.find("<style>").unwrap() < html.find("<div class=WordSection1>").unwrap());
        let t = &found[0].text;
        assert!(
            t.contains("Gr\u{fc}\u{df}e") && t.contains("visible") && !t.contains("MsoNormal"),
            "{t}"
        );
    }

    fn outlook_fixture(tmp: &Path, files_suffix: &str) -> Roots {
        let root = tmp.join("Signatures");
        let stem = "Max Müller (max@example.com)";
        let html = concat!(
            "<html><head><meta http-equiv=Content-Type content=\"text/html; charset=windows-1252\">",
            "<!--[if gte mso 9]><xml><o:OfficeDocumentSettings/></xml><![endif]-->",
            "</head><body><p>Gr\u{fc}\u{df}e<o:p></o:p></p>",
            "<img src=\"Max%20M\u{fc}ller%20(max@example.com)FILES/image001.png\">",
            "<img src=\"Max%20M\u{fc}ller%20(max@example.com)FILES/big.png\">",
            "<img src=\"Max%20M\u{fc}ller%20(max@example.com)FILES/logo.bmp\">",
            "<img src=\"..\\secret.png\">",
            "<img src=\"Max%20M\u{fc}ller%20(max@example.com)FILES/../../secret.png\">",
            "<img src=\"https://example.com/x.png\">",
            "</body></html>"
        )
        .replace("FILES", files_suffix);
        write(&root, &format!("{stem}.htm"), &cp1252(&html));
        write(
            &root,
            &format!("{stem}.txt"),
            &utf16le_bom("Grüße\r\nMax Müller"),
        );
        let dir = format!("{stem}{files_suffix}");
        write(&root, &format!("{dir}/image001.png"), PNG);
        write(
            &root,
            &format!("{dir}/big.png"),
            &vec![0u8; 1024 * 1024 + 1],
        );
        write(&root, &format!("{dir}/logo.bmp"), b"BM00");
        write(&root, "secret.png", PNG);
        Roots {
            thunderbird: None,
            outlook: Some(root),
        }
    }

    #[test]
    fn outlook_signature_with_images_and_limits() {
        for suffix in ["-Dateien", "_files"] {
            let tmp = tempfile::tempdir().unwrap();
            let found = discover(&outlook_fixture(tmp.path(), suffix));
            assert_eq!(found.len(), 1);
            let c = &found[0];
            assert_eq!(c.id, "ol:Max Müller (max@example.com)");
            assert_eq!(c.source, Source::Outlook);
            assert_eq!(c.address.as_deref(), Some("max@example.com"));
            assert_eq!(c.text, "Grüße\nMax Müller");
            let html = c.html.as_ref().unwrap();
            assert!(html.contains("Grüße"));
            assert!(!html.contains("mso"));
            assert!(!html.contains("o:p"));
            assert!(html.contains("https://example.com/x.png"));
            assert_eq!(c.images.len(), 1);
            assert!(c.images[0].reference.ends_with("image001.png"));
            assert_eq!(c.images[0].content_type, "image/png");
            let skipped = c
                .skipped_images
                .iter()
                .map(|s| s.label.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            assert!(skipped.contains("big.png"), "{skipped}");
            assert!(skipped.contains("logo.bmp"), "{skipped}");
            assert!(skipped.contains("secret.png"), "{skipped}");
            assert_eq!(c.skipped_images.len(), 4, "{skipped}");
            let (bytes, _) = load_image(c, &c.images[0].reference).unwrap();
            assert_eq!(bytes, PNG);
        }
    }

    #[test]
    fn outlook_without_txt_uses_html_text_and_default_charset() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Signatures");
        write(&root, "Privat.htm", &cp1252("<p>Gr\u{fc}\u{df}e</p>"));
        let found = discover(&Roots {
            thunderbird: None,
            outlook: Some(root),
        });
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].text, "Grüße");
        assert_eq!(found[0].address, None);
    }

    #[test]
    fn thunderbird_sorts_before_outlook_then_by_name() {
        let tmp = tempfile::tempdir().unwrap();
        let mut roots = tb_root(
            tmp.path(),
            "user_pref(\"mail.identity.id1.fullName\", \"Zed\");\nuser_pref(\"mail.identity.id1.htmlSigText\", \"z\");\nuser_pref(\"mail.identity.id2.fullName\", \"Anna\");\nuser_pref(\"mail.identity.id2.htmlSigText\", \"a\");\n",
        );
        let ol = tmp.path().join("Signatures");
        write(&ol, "Aaa.htm", b"<p>x</p>");
        roots.outlook = Some(ol);
        let names: Vec<_> = discover(&roots).into_iter().map(|c| c.name).collect();
        assert_eq!(names, vec!["Anna", "Zed", "Aaa"]);
    }

    fn pref(id: &str, key: &str, value: &str) -> String {
        format!("user_pref(\"mail.identity.{id}.{key}\", {value});\n")
    }

    #[test]
    fn oversized_inputs_are_skipped_without_panic() {
        let mib = 1024 * 1024;
        // Outlook: oversized .htm -> no candidate; oversized .txt -> html text is used.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Signatures");
        write(&root, "Big.htm", &vec![b'a'; mib + 1]);
        write(&root, "Ok.htm", b"<p>Hallo</p>");
        write(&root, "Ok.txt", &vec![b'b'; mib + 1]);
        let found = discover(&Roots {
            thunderbird: None,
            outlook: Some(root),
        });
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].name, "Ok");
        assert_eq!(found[0].text, "Hallo");

        // Thunderbird: oversized sig_file is not read, no other text -> skipped.
        let sig = tmp.path().join("big.txt");
        fs::write(&sig, vec![b'c'; mib + 1]).unwrap();
        let prefs = pref("id1", "attach_signature", "true")
            + &pref(
                "id1",
                "sig_file",
                &format!("\"{}\"", sig.to_string_lossy().replace('\\', "\\\\")),
            );
        assert!(discover(&tb_root(tmp.path(), &prefs)).is_empty());

        // Oversized prefs.js and profiles.ini.
        let tmp2 = tempfile::tempdir().unwrap();
        let huge = "// ".to_string() + &"x".repeat(16 * mib);
        let roots = tb_root(tmp2.path(), &huge);
        assert!(discover(&roots).is_empty());
        let tmp3 = tempfile::tempdir().unwrap();
        let roots = tb_root(tmp3.path(), &(pref("id1", "htmlSigText", "\"x\"")));
        let ini = roots.thunderbird.as_ref().unwrap().join("profiles.ini");
        let mut big_ini = fs::read(&ini).unwrap();
        big_ini.extend(vec![b'#'; 16 * mib + 1]);
        fs::write(&ini, big_ini).unwrap();
        assert!(discover(&roots).is_empty());
    }

    #[test]
    fn load_image_rejects_oversized_file() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "a.png", &vec![0u8; 1024 * 1024 + 1]);
        let c = Candidate {
            id: "x".into(),
            source: Source::Outlook,
            name: "x".into(),
            address: None,
            text: String::new(),
            html: None,
            images: vec![LocalImage {
                reference: "a.png".into(),
                path: tmp.path().join("a.png"),
                content_type: "image/png",
                size: 1,
            }],
            skipped_images: vec![],
        };
        assert!(load_image(&c, "a.png").is_err());
    }

    #[test]
    fn rejected_sources_carry_their_reason() {
        let tmp = tempfile::tempdir().unwrap();
        let html = "<img src='logo.png'><img src='file://server/share/a.png'><img src='file:///C:/x/../a.png'>";
        let prefs = pref("id1", "htmlSigFormat", "true")
            + &pref("id1", "htmlSigText", &format!("\"{html}\""));
        let found = discover(&tb_root(tmp.path(), &prefs));
        let reasons: Vec<_> = found[0].skipped_images.iter().map(|s| s.reason).collect();
        assert_eq!(
            reasons,
            vec![
                SkipReason::RelativePath,
                SkipReason::NotLocalDrive,
                SkipReason::ParentDirectory
            ]
        );
    }

    // Only drive-absolute paths (file:///C:/...) count as local images: Windows only.
    #[cfg(windows)]
    #[test]
    fn thunderbird_file_urls_must_be_local_drive_paths() {
        let tmp = tempfile::tempdir().unwrap();
        write(tmp.path(), "pics/a..b.png", PNG);
        let good = format!(
            "file:///{}",
            tmp.path()
                .join("pics")
                .join("a..b.png")
                .to_string_lossy()
                .replace('\\', "/")
        );
        let html = format!(
            "<img src='{good}'><img src='file://server/share/a.png'><img src='file:////server/share/b.png'><img src='logo.png'><img src='file:///C:/x/../y.png'>"
        );
        let prefs = pref("id1", "htmlSigFormat", "true")
            + &pref("id1", "htmlSigText", &format!("\"{html}\""));
        let found = discover(&tb_root(tmp.path(), &prefs));
        let c = &found[0];
        assert_eq!(c.images.len(), 1, "{:?}", c.skipped_images);
        assert_eq!(c.images[0].reference, good);
        assert_eq!(c.skipped_images.len(), 4, "{:?}", c.skipped_images);
        assert!(c
            .skipped_images
            .iter()
            .any(|s| s.label.contains("server/share/a.png")));
        assert!(c
            .skipped_images
            .iter()
            .any(|s| s.label.contains("logo.png")));
    }

    #[test]
    fn img_src_extraction() {
        let html = r#"<img data-src="no.png" src="a&amp;b.png"><IMG alt=x src=plain.png width=3><img src='q.gif'><img src="&#65;&#x42;.png">"#;
        assert_eq!(
            img_srcs(html),
            vec!["a&b.png", "plain.png", "q.gif", "AB.png"]
        );
    }

    #[test]
    fn outlook_strips_all_mso_conditional_forms() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Signatures");
        let html = "<p>A</p><!--[if (gte mso 9)|(IE)]><xml>x</xml><![endif]--><!--[if mso]>y<![endif]--><!--[if gte mso 9]>z<![endif]--><p>B</p>";
        write(&root, "S.htm", html.as_bytes());
        let c = &discover(&Roots {
            thunderbird: None,
            outlook: Some(root),
        })[0];
        assert_eq!(c.html.as_deref(), Some("<p>A</p><p>B</p>"));
    }

    #[test]
    fn outlook_image_sources_cannot_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Signatures");
        let d = "S-Dateien";
        let srcs = [
            format!("{d}/%2e%2e/secret.png"),
            format!("{d}/%2E%2E%2Fsecret.png"),
            "\\\\server\\share\\a.png".to_string(),
            "//server/share/b.png".to_string(),
            "C:\\x\\c.png".to_string(),
            "/abs/d.png".to_string(),
            format!("{d}/ok.jpeg"),
            format!("{d}/ok.gif"),
            format!("{d}/OK2.JPG"),
        ];
        let html: String = srcs.iter().map(|s| format!("<img src=\"{s}\">")).collect();
        write(&root, "S.htm", html.as_bytes());
        write(&root, &format!("{d}/ok.jpeg"), PNG);
        write(&root, &format!("{d}/ok.gif"), PNG);
        write(&root, &format!("{d}/OK2.JPG"), PNG);
        write(&root, "secret.png", PNG);
        let c = &discover(&Roots {
            thunderbird: None,
            outlook: Some(root),
        })[0];
        let types: Vec<_> = c.images.iter().map(|i| i.content_type).collect();
        assert_eq!(types, vec!["image/jpeg", "image/gif", "image/jpeg"]);
        assert_eq!(c.skipped_images.len(), 6, "{:?}", c.skipped_images);
    }

    #[cfg(windows)]
    #[test]
    fn outlook_junction_out_of_image_folder_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Signatures");
        write(&root, "S.htm", b"<img src=\"S-Dateien/link/secret.png\">");
        write(&root, "S-Dateien/dummy.png", PNG);
        let outside = tmp.path().join("outside");
        write(&outside, "secret.png", PNG);
        let link = root.join("S-Dateien").join("link");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .output();
        if !matches!(made, Ok(ref o) if o.status.success()) {
            eprintln!("SKIPPED: could not create a junction in this environment");
            return;
        }
        let c = &discover(&Roots {
            thunderbird: None,
            outlook: Some(root),
        })[0];
        assert!(c.images.is_empty());
        assert_eq!(c.skipped_images.len(), 1);
    }

    #[test]
    fn broken_unicode_escape_skips_identity() {
        let prefs =
            pref("id1", "htmlSigText", r#""Gr\u12 x""#) + &pref("id2", "htmlSigText", "\"fine\"");
        let tmp = tempfile::tempdir().unwrap();
        let found = discover(&tb_root(tmp.path(), &prefs));
        let ids: Vec<_> = found.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["tb:abc.default:id2"]);
    }

    /// Prints only counts, never names, texts or addresses.
    #[test]
    #[ignore]
    fn real_machine_counts() {
        let found = discover(&default_roots());
        for (label, src) in [
            ("thunderbird", Source::Thunderbird),
            ("outlook", Source::Outlook),
        ] {
            let of: Vec<_> = found.iter().filter(|c| c.source == src).collect();
            let imgs: Vec<usize> = of.iter().map(|c| c.images.len()).collect();
            println!(
                "{label}: {} candidates, images per candidate {imgs:?}",
                of.len()
            );
        }
    }
}
