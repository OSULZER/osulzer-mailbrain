//! Importing signatures found in Thunderbird and classic Outlook.

use std::collections::HashMap;

use mailbrain_core::db::signatures::{self, MAX_IMAGES_TOTAL_BYTES, MAX_IMAGE_BYTES};
use mailbrain_core::db::{accounts, settings};
use mailbrain_core::i18n::message::{Code, UiMessage};
use mailbrain_core::i18n::{system_lang, Lang, UiLanguage};
use mailbrain_core::signature_import::{
    default_roots, discover, fix_image_sizes, load_image, remove_local_images, rewrite_image_srcs,
    Candidate, Roots, SkipReason, SkippedImage,
};
use mailbrain_core::util::unix_now;
use mailbrain_core::{Db, Error};
use serde::Serialize;
use tauri::State;

use super::signatures::{check_signature, SIGNATURE_NAME_MAX};
use super::{account_settings, AccountSettings};
use crate::commands::AppState;
use crate::commands::{blocking_msg, user_error};

/// Text of an imported signature that consists of images only. It is stored signature text,
/// not a dictionary text, so it follows the UI language at import time.
fn placeholder_text(lang: Lang) -> &'static str {
    match lang {
        Lang::De => "(Signatur mit Bild)",
        Lang::En => "(signature with image)",
    }
}
/// How much of an importable signature's text the list shows.
const PREVIEW_CHARS: usize = 500;

/// A signature found in Thunderbird or Outlook, as the app lists it. No file paths: the
/// import looks the signature up again by `id`.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct CandidateView {
    pub id: String,
    /// `thunderbird` or `outlook`.
    pub source: &'static str,
    pub name: String,
    pub address: Option<String>,
    /// The first 500 characters of the text.
    pub text_preview: String,
    pub has_html: bool,
    pub image_count: usize,
    /// Images that are not imported, each with the reason as a message.
    pub skipped_images: Vec<SkippedImageView>,
}

fn skip_reason(reason: SkipReason) -> UiMessage {
    let mb = |bytes: usize| bytes / (1024 * 1024);
    match reason {
        SkipReason::UnsupportedType => UiMessage::new(Code::SkipUnsupportedType),
        SkipReason::FileNotFound => UiMessage::new(Code::SkipFileNotFound),
        SkipReason::NotAFile => UiMessage::new(Code::SkipNotAFile),
        SkipReason::TooLarge => {
            UiMessage::new(Code::SkipTooLarge).with("max_mb", mb(MAX_IMAGE_BYTES))
        }
        SkipReason::TotalTooLarge => {
            UiMessage::new(Code::SkipTotalTooLarge).with("max_mb", mb(MAX_IMAGES_TOTAL_BYTES))
        }
        SkipReason::OutsideImageFolder => UiMessage::new(Code::SkipOutsideImageFolder),
        SkipReason::ImageFolderNotFound => UiMessage::new(Code::SkipImageFolderNotFound),
        SkipReason::NotLocalDrive => UiMessage::new(Code::SkipNotLocalDrive),
        SkipReason::RelativePath => UiMessage::new(Code::SkipRelativePath),
        SkipReason::ParentDirectory => UiMessage::new(Code::SkipParentDirectory),
    }
}

/// An image that is not imported: its file name (only the last path part of the label) and why.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct SkippedImageView {
    pub file: String,
    pub reason: UiMessage,
}

fn skipped_view(s: &SkippedImage) -> SkippedImageView {
    let name = s.label.rsplit(['/', '\\']).next().unwrap_or(&s.label);
    let name = if name.is_empty() { &s.label } else { name };
    SkippedImageView {
        file: name.to_string(),
        reason: skip_reason(s.reason),
    }
}

fn candidate_view(c: &Candidate) -> CandidateView {
    CandidateView {
        id: c.id.clone(),
        source: c.source.as_str(),
        name: c.name.clone(),
        address: c.address.clone(),
        text_preview: c.text.chars().take(PREVIEW_CHARS).collect(),
        has_html: c.html.is_some(),
        image_count: c.images.len(),
        skipped_images: c.skipped_images.iter().map(skipped_view).collect(),
    }
}

fn candidate_views(roots: &Roots) -> Vec<CandidateView> {
    discover(roots).iter().map(candidate_view).collect()
}

/// One image to store with an imported signature.
struct ImportImage {
    cid: String,
    content_type: &'static str,
    data: Vec<u8>,
}

/// Creates the signature and all its images in one transaction: any failing image
/// (size, type) leaves nothing behind.
fn store_imported(
    db: &Db,
    account_id: i64,
    name: &str,
    text: &str,
    html: Option<&str>,
    images: &[ImportImage],
    source: &'static str,
) -> Result<AccountSettings, UiMessage> {
    let (name, html) = check_signature(name, text, html)?;
    let total: usize = images.iter().map(|i| i.data.len()).sum();
    if total > MAX_IMAGES_TOTAL_BYTES || images.iter().any(|i| i.data.len() > MAX_IMAGE_BYTES) {
        return Err(UiMessage::new(Code::ImageTooBig)
            .with("image_mb", MAX_IMAGE_BYTES / (1024 * 1024))
            .with("total_mb", MAX_IMAGES_TOTAL_BYTES / (1024 * 1024)));
    }
    db.write(|tx| {
        accounts::get(tx, account_id)?;
        let id = signatures::create(tx, account_id, &name, text, html.as_deref(), unix_now())?;
        signatures::set_source(tx, id, source)?;
        for i in images {
            signatures::add_image(tx, id, &i.cid, i.content_type, &i.data)?;
        }
        Ok(())
    })
    .map_err(|e| match e {
        Error::Invalid(_) => UiMessage::new(Code::ImportFailed),
        other => user_error(&other),
    })?;
    account_settings(db, account_id)
}

/// What `import_signature` stores for a found signature.
struct PreparedImport {
    name: String,
    text: String,
    html: Option<String>,
    images: Vec<ImportImage>,
}

/// Reads the images of the candidate, points the HTML at `cid:` parts and removes local
/// images that could not be imported (missing, too big, wrong type), so no local path
/// stays in the stored HTML.
fn prepare_import(
    c: &Candidate,
    name: Option<&str>,
    lang: Lang,
) -> Result<PreparedImport, UiMessage> {
    let name = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => n.to_string(),
        None => c.name.trim().chars().take(SIGNATURE_NAME_MAX).collect(),
    };
    let mut images = Vec::new();
    let mut cids: HashMap<&str, String> = HashMap::new();
    for (n, img) in c.images.iter().enumerate() {
        let (data, content_type) =
            load_image(c, &img.reference).map_err(|_| UiMessage::new(Code::ImageUnreadable))?;
        let cid = format!("img{}@mailbrain", n + 1);
        cids.insert(&img.reference, cid.clone());
        images.push(ImportImage {
            cid,
            content_type,
            data,
        });
    }
    let html = c.html.as_deref().map(|h| {
        fix_image_sizes(&remove_local_images(&rewrite_image_srcs(h, |reference| {
            cids.get(reference).map(|cid| format!("cid:{cid}"))
        })))
    });
    // An image-only signature has no text; the text part of a mail needs something.
    let text = if c.text.trim().is_empty() {
        placeholder_text(lang).to_string()
    } else {
        c.text.clone()
    };
    Ok(PreparedImport {
        name,
        text,
        html,
        images,
    })
}

/// Imports a found signature: looks it up again by id (nothing from the caller names a
/// file) and stores what `prepare_import` made of it.
fn import_signature_body(
    db: &Db,
    roots: &Roots,
    account_id: i64,
    candidate_id: &str,
    name: Option<&str>,
) -> Result<AccountSettings, UiMessage> {
    let c = discover(roots)
        .into_iter()
        .find(|c| c.id == candidate_id)
        .ok_or_else(|| UiMessage::new(Code::CandidateGone))?;
    let lang = db
        .read(settings::get_ui_language)
        .unwrap_or(UiLanguage::System)
        .effective(system_lang());
    let p = prepare_import(&c, name, lang)?;
    store_imported(
        db,
        account_id,
        &p.name,
        &p.text,
        p.html.as_deref(),
        &p.images,
        c.source.as_str(),
    )
}

/// Signatures found in Thunderbird and classic Outlook (read-only; nothing is stored).
#[tauri::command]
pub async fn list_signature_candidates() -> Result<Vec<CandidateView>, UiMessage> {
    blocking_msg(|| Ok(candidate_views(&default_roots()))).await
}

/// Imports one of the found signatures (by the id from `list_signature_candidates`).
#[tauri::command]
pub async fn import_signature(
    account_id: i64,
    candidate_id: String,
    name: Option<String>,
    state: State<'_, AppState>,
) -> Result<AccountSettings, UiMessage> {
    let db = state.db.clone();
    blocking_msg(move || {
        import_signature_body(
            &db,
            &default_roots(),
            account_id,
            &candidate_id,
            name.as_deref(),
        )
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::super::signatures::create_signature_body;
    use super::super::test_support::*;
    use super::*;

    #[test]
    fn skipped_view_names_the_file_and_carries_a_coded_reason() {
        let s = SkippedImage {
            label: "C:/sig/logo.bmp".into(),
            reason: SkipReason::UnsupportedType,
        };
        assert_eq!(
            skipped_view(&s),
            SkippedImageView {
                file: "logo.bmp".into(),
                reason: UiMessage::new(Code::SkipUnsupportedType),
            }
        );
        let s = SkippedImage {
            label: "dir/".into(),
            reason: SkipReason::NotAFile,
        };
        assert_eq!(skipped_view(&s).file, "dir/");
        let big = SkippedImage {
            label: "a.png".into(),
            reason: SkipReason::TotalTooLarge,
        };
        assert_eq!(
            skipped_view(&big).reason,
            UiMessage::new(Code::SkipTotalTooLarge).with("max_mb", 3)
        );
        let json = serde_json::to_value(skipped_view(&big)).unwrap();
        assert_eq!(json["file"], "a.png");
        assert_eq!(json["reason"]["code"], "skip_total_too_large");
    }

    #[test]
    fn every_skip_reason_has_its_own_code() {
        let all = [
            SkipReason::UnsupportedType,
            SkipReason::FileNotFound,
            SkipReason::NotAFile,
            SkipReason::TooLarge,
            SkipReason::TotalTooLarge,
            SkipReason::OutsideImageFolder,
            SkipReason::ImageFolderNotFound,
            SkipReason::NotLocalDrive,
            SkipReason::RelativePath,
            SkipReason::ParentDirectory,
        ];
        let codes: std::collections::HashSet<_> =
            all.iter().map(|r| skip_reason(*r).code.as_str()).collect();
        assert_eq!(codes.len(), all.len());
    }

    const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 1, 2, 3];

    /// An Outlook signatures folder with one signature "Sig (a@firma.at)" whose HTML uses
    /// `logo&b.png` twice (once entity-encoded, once single-quoted) and a missing image.
    fn outlook_root(dir: &std::path::Path, txt: &str) -> Roots {
        let root = dir.join("Signatures");
        let files = root.join("Sig (a@firma.at)-Dateien");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::write(files.join("logo&b.png"), PNG).unwrap();
        std::fs::write(files.join("big.png"), vec![0; MAX_IMAGE_BYTES + 1]).unwrap();
        std::fs::write(
            root.join("Sig (a@firma.at).htm"),
            "<meta charset=\"utf-8\"><p>Gruss</p>\
             <img src=\"Sig (a@firma.at)-Dateien/logo&amp;b.png\">\
             <img src='Sig (a@firma.at)-Dateien/logo&amp;b.png'>\
             <img src=\"Sig (a@firma.at)-Dateien/missing.png\">             <img src=\"Sig (a@firma.at)-Dateien/big.png\">             <img src=\"https://example.com/x.png\">",
        )
        .unwrap();
        std::fs::write(root.join("Sig (a@firma.at).txt"), txt).unwrap();
        Roots {
            thunderbird: None,
            outlook: Some(root),
        }
    }

    const CANDIDATE: &str = "ol:Sig (a@firma.at)";

    #[test]
    fn candidate_views_have_no_paths_and_a_short_preview() {
        let tmp = tempfile::tempdir().unwrap();
        let roots = outlook_root(tmp.path(), &"x".repeat(900));
        let views = candidate_views(&roots);
        assert_eq!(views.len(), 1);
        let v = &views[0];
        assert_eq!(v.id, CANDIDATE);
        assert_eq!(v.source, "outlook");
        assert_eq!(v.address.as_deref(), Some("a@firma.at"));
        assert_eq!(v.text_preview.chars().count(), 500);
        assert!(v.has_html);
        assert_eq!(v.image_count, 1);
        assert_eq!(
            v.skipped_images,
            vec![
                SkippedImageView {
                    file: "missing.png".into(),
                    reason: UiMessage::new(Code::SkipFileNotFound),
                },
                SkippedImageView {
                    file: "big.png".into(),
                    reason: UiMessage::new(Code::SkipTooLarge).with("max_mb", 1),
                },
            ]
        );
        let json = serde_json::to_string(&views).unwrap();
        let dir = tmp
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(!json.contains(&dir), "{json}");
        assert!(!json.contains("path"), "{json}");
    }

    #[test]
    fn import_rewrites_sources_and_stores_one_image() {
        let tmp = tempfile::tempdir().unwrap();
        let roots = outlook_root(tmp.path(), "Gruss");
        let (db, id) = setup();
        let s = import_signature_body(&db, &roots, id, CANDIDATE, None).unwrap();
        assert_eq!(s.signatures.len(), 1);
        let sig = &s.signatures[0];
        assert_eq!(
            (sig.name.as_str(), sig.image_count),
            ("Sig (a@firma.at)", 1)
        );
        assert!(sig.is_default);
        let html = sig.html.clone().unwrap();
        assert_eq!(html.matches("cid:img1@mailbrain").count(), 2, "{html}");
        assert!(!html.contains("logo"), "{html}");
        // Local images that could not be imported (missing, too big) leave no path behind;
        // remote images stay.
        assert!(
            !html.contains("missing.png") && !html.contains("big.png"),
            "{html}"
        );
        assert!(!html.contains("Dateien"), "{html}");
        assert!(html.contains("https://example.com/x.png"), "{html}");
        let imgs = db
            .read(|c| mailbrain_core::db::signatures::images(c, sig.id))
            .unwrap();
        assert_eq!(imgs.len(), 1);
        assert_eq!(imgs[0].cid, "img1@mailbrain");
        assert_eq!(imgs[0].data, PNG);
        // a given name wins and is validated
        let s = import_signature_body(&db, &roots, id, CANDIDATE, Some("  Mein Name ")).unwrap();
        assert_eq!(s.signatures[1].name, "Mein Name");
        assert_eq!(
            import_signature_body(&db, &roots, id, CANDIDATE, Some(&"n".repeat(61))).unwrap_err(),
            UiMessage::new(Code::NameTooLong)
        );
    }

    #[test]
    fn import_of_a_vanished_candidate_or_account_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let roots = outlook_root(tmp.path(), "Gruss");
        let (db, id) = setup();
        assert_eq!(
            import_signature_body(&db, &roots, id, "ol:other", None).unwrap_err(),
            UiMessage::new(Code::CandidateGone)
        );
        assert_eq!(
            import_signature_body(&db, &roots, 999, CANDIDATE, None).unwrap_err(),
            UiMessage::new(Code::NotFound)
        );
        assert!(account_settings(&db, id).unwrap().signatures.is_empty());
    }

    fn image_too_big() -> UiMessage {
        UiMessage::new(Code::ImageTooBig)
            .with("image_mb", 1)
            .with("total_mb", 3)
    }

    #[test]
    fn a_failing_image_stores_nothing() {
        let (db, id) = setup();
        let ok = ImportImage {
            cid: "img1@mailbrain".into(),
            content_type: "image/png",
            data: PNG.to_vec(),
        };
        let big = ImportImage {
            cid: "img2@mailbrain".into(),
            content_type: "image/png",
            data: vec![0; MAX_IMAGE_BYTES + 1],
        };
        assert_eq!(
            store_imported(&db, id, "Sig", "Text", None, &[ok, big], "thunderbird").unwrap_err(),
            image_too_big()
        );
        assert!(account_settings(&db, id).unwrap().signatures.is_empty());
        let n: i64 = db
            .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM signature_images", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn only_size_errors_get_the_size_message() {
        let (db, id) = setup();
        let bad_cid = ImportImage {
            cid: "a b".into(),
            content_type: "image/png",
            data: PNG.to_vec(),
        };
        assert_eq!(
            store_imported(&db, id, "Sig", "Text", None, &[bad_cid], "thunderbird").unwrap_err(),
            UiMessage::new(Code::ImportFailed)
        );
        let many = (0..4)
            .map(|i| ImportImage {
                cid: format!("i{i}"),
                content_type: "image/png",
                data: vec![0; MAX_IMAGE_BYTES],
            })
            .collect::<Vec<_>>();
        assert_eq!(
            store_imported(&db, id, "Sig", "Text", None, &many, "thunderbird").unwrap_err(),
            image_too_big()
        );
        assert!(account_settings(&db, id).unwrap().signatures.is_empty());
    }

    /// Counts only (no names, addresses or contents): would every signature found on this
    /// machine pass the checks of an import? Run with `--ignored --nocapture`.
    #[test]
    #[ignore = "reads the real Thunderbird and Outlook folders"]
    fn real_candidates_pass_the_import_checks() {
        for (n, c) in discover(&default_roots()).iter().enumerate() {
            let source = candidate_view(c).source;
            match prepare_import(c, None, Lang::De) {
                Err(e) => println!("#{n} {source}: prepare failed: {e:?}"),
                Ok(p) => println!(
                    "#{n} {source}: html_chars={:?} img_tags={} text_chars={} images={} validation={}",
                    p.html.as_ref().map(|h| h.chars().count()),
                    p.html.as_ref().map_or(0, |h| h.matches("<img").count()),
                    p.text.chars().count(),
                    p.images.len(),
                    match check_signature(&p.name, &p.text, p.html.as_deref()) {
                        Ok(_) => "ok".to_string(),
                        Err(e) => format!("FAIL ({e:?})"),
                    }
                ),
            }
        }
    }

    #[test]
    fn an_image_only_signature_gets_a_placeholder_text() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Signatures");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            root.join("Bild.htm"),
            "<html><body><img src=\"https://example.com/x.png\"></body></html>",
        )
        .unwrap();
        let roots = Roots {
            thunderbird: None,
            outlook: Some(root),
        };
        let (db, id) = setup();
        db.write(|c| settings::set_ui_language(c, UiLanguage::De))
            .unwrap();
        let s = import_signature_body(&db, &roots, id, "ol:Bild", None).unwrap();
        assert_eq!(s.signatures[0].text, "(Signatur mit Bild)");
        db.write(|c| settings::set_ui_language(c, UiLanguage::En))
            .unwrap();
        let s = import_signature_body(&db, &roots, id, "ol:Bild", None).unwrap();
        assert_eq!(s.signatures[1].text, "(signature with image)");
        assert!(s.signatures[0]
            .html
            .as_ref()
            .unwrap()
            .contains("https://example.com/x.png"));
    }

    #[test]
    fn imported_signature_records_its_source() {
        let tmp = tempfile::tempdir().unwrap();
        let roots = outlook_root(tmp.path(), "Gruss");
        let (db, id) = setup();
        let s = import_signature_body(&db, &roots, id, CANDIDATE, None).unwrap();
        assert_eq!(s.signatures[0].source.as_deref(), Some("outlook"));
        let json = serde_json::to_value(&s).unwrap();
        assert_eq!(json["signatures"][0]["source"], "outlook");
        let tb = store_imported(&db, id, "TB", "t", None, &[], "thunderbird").unwrap();
        assert_eq!(tb.signatures[1].source.as_deref(), Some("thunderbird"));
        assert_eq!(
            serde_json::to_value(&tb).unwrap()["signatures"][1]["source"],
            "thunderbird"
        );
        let own = create_signature_body(&db, id, "Eigene", "t", None).unwrap();
        let json = serde_json::to_value(&own).unwrap();
        assert!(json["signatures"][2]["source"].is_null());
        assert_eq!(json["signatures"][2]["name"], "Eigene");
    }
}
