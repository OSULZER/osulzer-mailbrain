//! A signature read from a file each time a mail is composed, like Thunderbird's "attach the
//! signature from a file". Edit the file and every new draft uses the new version.
//!
//! `.html` / `.htm` are HTML (the `<body>` content is used); any other file is plain text.
//! Local images in the signature file's folder (`file:` URLs or relative paths, no `..`) are
//! sent inline; `http(s):`, `data:` and `cid:` images stay as they are. Same limits as imported
//! signatures: the file at most 1 MiB, PNG/JPEG/GIF images at most 1 MiB each, 3 MiB together.

use std::path::{Path, PathBuf};

use crate::actions::compose::{InlineImage, SignatureParts};
use crate::db::signatures::{MAX_IMAGES_TOTAL_BYTES, MAX_IMAGE_BYTES};
use crate::signature_import::{
    content_type_for, decode_utf8_or_1252, html_to_text, img_srcs, percent_decode, read_capped,
    remove_local_images, rewrite_image_srcs, MAX_SIGNATURE_FILE_BYTES,
};

/// The longest path accepted.
pub const PATH_MAX_CHARS: usize = 1000;

/// `~/…` with the home folder, trimmed. `None` for an empty or relative path.
pub fn expand(path: &str) -> Option<PathBuf> {
    let path = path.trim();
    if path.is_empty() || path.chars().count() > PATH_MAX_CHARS || path.contains('\0') {
        return None;
    }
    let p = match path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        Some(rest) => {
            let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
            PathBuf::from(home).join(rest)
        }
        None => PathBuf::from(path),
    };
    p.is_absolute().then_some(p)
}

fn unreadable(path: &str) -> crate::Error {
    crate::Error::Invalid(format!("signature file cannot be read: {path}"))
}

fn is_html(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "htm" | "html"))
}

/// The content of `<body>` when there is one, else the whole text.
fn body_of(html: &str) -> &str {
    let lower = html.to_ascii_lowercase();
    let Some(open) = lower.find("<body") else {
        return html;
    };
    let Some(gt) = lower[open..].find('>') else {
        return html;
    };
    let start = open + gt + 1;
    let end = lower[start..]
        .find("</body")
        .map_or(html.len(), |e| start + e);
    &html[start..end]
}

/// Where a local `src` points: a `file:` URL or a path relative to the signature's folder.
/// `None` for remote sources, for paths with `..`, for files that do not exist and for files
/// outside the signature's folder.
fn local_image(src: &str, dir: &Path) -> Option<PathBuf> {
    let src = src.trim();
    let lower = src.to_ascii_lowercase();
    if ["http:", "https:", "data:", "cid:", "mailto:"]
        .iter()
        .any(|p| lower.starts_with(p))
    {
        return None;
    }
    let path = if lower.starts_with("file://") {
        let rest = percent_decode(&src["file://".len()..]);
        // file:///C:/x -> C:/x on Windows; file:///Users/x -> /Users/x elsewhere.
        let rest = match rest.strip_prefix('/') {
            Some(r) if r.as_bytes().get(1) == Some(&b':') => r.to_string(),
            _ => rest,
        };
        PathBuf::from(rest)
    } else {
        dir.join(percent_decode(src))
    };
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    // Only images in the signature's own folder (or below it) are sent, also through links:
    // a signature file that others can edit must not pull other local images into mail.
    let real = path.canonicalize().ok()?;
    real.starts_with(dir.canonicalize().ok()?).then_some(real)
}

/// Reads the signature file. An unreadable or oversized file is `Error::Invalid`; images that
/// cannot be used are left out of the HTML.
pub fn load(path: &str) -> crate::Result<SignatureParts> {
    let p = expand(path).ok_or_else(|| unreadable(path))?;
    let bytes = read_capped(&p, MAX_SIGNATURE_FILE_BYTES).ok_or_else(|| unreadable(path))?;
    let content = decode_utf8_or_1252(&bytes);
    if content.trim().is_empty() {
        return Err(unreadable(path));
    }
    if !is_html(&p) {
        return Ok(SignatureParts {
            text: crate::util::normalize_newlines(content.trim()),
            html: None,
            images: Vec::new(),
        });
    }
    let body = body_of(&content);
    let dir = p.parent().unwrap_or(Path::new("/"));
    let mut images: Vec<InlineImage> = Vec::new();
    // src as written (entity-decoded) -> cid
    let mut cids: Vec<(String, String)> = Vec::new();
    let mut total = 0usize;
    for src in img_srcs(body) {
        if cids.iter().any(|(s, _)| *s == src) {
            continue;
        }
        let Some(file) = local_image(&src, dir) else {
            continue;
        };
        let Some(content_type) = content_type_for(&file) else {
            continue;
        };
        let Some(data) = read_capped(&file, MAX_IMAGE_BYTES as u64) else {
            continue;
        };
        if total + data.len() > MAX_IMAGES_TOTAL_BYTES {
            continue;
        }
        total += data.len();
        let cid = format!("sigfile-{}@mailbrain", images.len() + 1);
        cids.push((src, cid.clone()));
        images.push(InlineImage {
            cid,
            content_type: content_type.to_string(),
            data,
        });
    }
    let html = rewrite_image_srcs(body, |src| {
        cids.iter()
            .find(|(s, _)| s == src)
            .map(|(_, cid)| format!("cid:{cid}"))
    });
    let html = remove_local_images(&html);
    Ok(SignatureParts {
        text: html_to_text(&html),
        html: Some(html.trim().to_string()),
        images,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0, 1, 2, 3];

    fn tmp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn plain_text_file() {
        let d = tmp();
        let f = d.path().join("sig.txt");
        std::fs::write(&f, "Markus\r\nWiedermayer & Friends\n\n").unwrap();
        let s = load(f.to_str().unwrap()).unwrap();
        assert_eq!(s.text, "Markus\nWiedermayer & Friends");
        assert_eq!(s.html, None);
    }

    #[test]
    fn html_file_with_relative_and_file_url_images() {
        let d = tmp();
        std::fs::create_dir(d.path().join("img")).unwrap();
        std::fs::write(d.path().join("img/logo.png"), PNG).unwrap();
        std::fs::write(d.path().join("b.gif"), b"GIF89a").unwrap();
        let gif_url = format!("file://{}", d.path().join("b.gif").display());
        let f = d.path().join("sig.html");
        std::fs::write(
            &f,
            format!(
                "<html><head><style>p{{}}</style></head><body><p><b>Markus</b></p>\
                 <img src=\"img/logo.png\"><img src=\"img/logo.png\"><img src=\"{gif_url}\">\
                 <img src=\"https://x.at/a.png\"><img src=\"fehlt.png\"><img src=\"../x.png\">\
                 </body></html>"
            ),
        )
        .unwrap();
        let s = load(f.to_str().unwrap()).unwrap();
        let html = s.html.unwrap();
        assert_eq!(
            html,
            "<p><b>Markus</b></p><img src=\"cid:sigfile-1@mailbrain\"><img src=\"cid:sigfile-1@mailbrain\">\
             <img src=\"cid:sigfile-2@mailbrain\"><img src=\"https://x.at/a.png\">"
        );
        assert_eq!(s.images.len(), 2);
        assert_eq!(s.images[0].content_type, "image/png");
        assert_eq!(s.images[0].data, PNG);
        assert_eq!(s.images[1].content_type, "image/gif");
        assert_eq!(s.text, "**Markus**");
    }

    #[test]
    fn images_outside_the_signature_folder_are_left_out() {
        let d = tmp();
        let folder = d.path().join("sig");
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(d.path().join("geheim.png"), PNG).unwrap();
        let url = format!("file://{}", d.path().join("geheim.png").display());
        let f = folder.join("sig.html");
        std::fs::write(&f, format!("<p>x</p><img src=\"{url}\">")).unwrap();
        let s = load(f.to_str().unwrap()).unwrap();
        assert!(s.images.is_empty());
        assert_eq!(s.html.as_deref(), Some("<p>x</p>"));
    }

    #[test]
    fn missing_empty_relative_or_oversized_files_are_refused() {
        let d = tmp();
        let empty = d.path().join("leer.txt");
        std::fs::write(&empty, "  \n").unwrap();
        let big = d.path().join("gross.html");
        std::fs::write(&big, vec![b'a'; 1024 * 1024 + 1]).unwrap();
        for p in [
            d.path().join("fehlt.html").to_str().unwrap(),
            empty.to_str().unwrap(),
            big.to_str().unwrap(),
            "relativ/sig.html",
            "",
        ] {
            assert!(matches!(load(p), Err(crate::Error::Invalid(_))), "{p}");
        }
    }

    #[test]
    fn home_is_expanded() {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
        if let Some(h) = home {
            assert_eq!(
                expand("~/sig.html"),
                Some(PathBuf::from(h).join("sig.html"))
            );
        }
        assert_eq!(expand("sig.html"), None);
    }
}
