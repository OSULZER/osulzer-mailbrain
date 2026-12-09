//! Outgoing signatures per account (plain text and optional HTML). One default per account.

use rusqlite::{params, Connection, OptionalExtension, Row};

use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Signature {
    pub id: i64,
    pub account_id: i64,
    pub name: String,
    pub text: String,
    pub html: Option<String>,
    pub is_default: bool,
    pub created_at: i64,
    /// Where an imported signature came from (`thunderbird` or `outlook`); `None` for own ones.
    pub source: Option<String>,
    /// A file the signature is read from at compose time (see `signature_file`); `None`: the
    /// stored text and HTML.
    pub file_path: Option<String>,
}

const COLUMNS: &str = "id, account_id, name, text, html, is_default, created_at, source, file_path";

fn from_row(r: &Row) -> rusqlite::Result<Signature> {
    Ok(Signature {
        id: r.get(0)?,
        account_id: r.get(1)?,
        name: r.get(2)?,
        text: r.get(3)?,
        html: r.get(4)?,
        is_default: r.get(5)?,
        created_at: r.get(6)?,
        source: r.get(7)?,
        file_path: r.get(8)?,
    })
}

pub fn list(c: &Connection, account_id: i64) -> Result<Vec<Signature>> {
    let sql = format!("SELECT {COLUMNS} FROM signatures WHERE account_id = ?1 ORDER BY id");
    let mut stmt = c.prepare(&sql)?;
    let rows = stmt.query_map([account_id], from_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn get(c: &Connection, id: i64) -> Result<Signature> {
    let sql = format!("SELECT {COLUMNS} FROM signatures WHERE id = ?1");
    c.query_row(&sql, [id], from_row)
        .optional()?
        .ok_or(Error::NotFound)
}

pub fn default_for(c: &Connection, account_id: i64) -> Result<Option<Signature>> {
    let sql = format!("SELECT {COLUMNS} FROM signatures WHERE account_id = ?1 AND is_default = 1");
    Ok(c.query_row(&sql, [account_id], from_row).optional()?)
}

/// The first signature of an account becomes its default.
pub fn create(
    c: &Connection,
    account_id: i64,
    name: &str,
    text: &str,
    html: Option<&str>,
    now: i64,
) -> Result<i64> {
    c.execute(
        "INSERT INTO signatures (account_id, name, text, html, is_default, created_at)
         VALUES (?1, ?2, ?3, ?4,
                 NOT EXISTS (SELECT 1 FROM signatures WHERE account_id = ?1), ?5)",
        params![account_id, name, text, html, now],
    )?;
    Ok(c.last_insert_rowid())
}

pub fn update(c: &Connection, id: i64, name: &str, text: &str, html: Option<&str>) -> Result<()> {
    let n = c.execute(
        "UPDATE signatures SET name = ?1, text = ?2, html = ?3 WHERE id = ?4",
        params![name, text, html, id],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Records where an imported signature came from.
/// `None` clears the file: the stored text and HTML are used again.
pub fn set_file_path(c: &Connection, id: i64, path: Option<&str>) -> Result<()> {
    let n = c.execute(
        "UPDATE signatures SET file_path = ?1 WHERE id = ?2",
        params![path, id],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

pub fn set_source(c: &Connection, id: i64, source: &str) -> Result<()> {
    let n = c.execute(
        "UPDATE signatures SET source = ?1 WHERE id = ?2",
        params![source, id],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Call inside `Db::write` (multi-statement). Deleting the default makes the oldest remaining signature of the account the default.
pub fn delete(c: &Connection, id: i64) -> Result<()> {
    let (account_id, was_default): (i64, bool) = c
        .query_row(
            "SELECT account_id, is_default FROM signatures WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    c.execute("DELETE FROM signatures WHERE id = ?1", [id])?;
    if was_default {
        c.execute(
            "UPDATE signatures SET is_default = 1 WHERE id =
               (SELECT id FROM signatures WHERE account_id = ?1 ORDER BY created_at, id LIMIT 1)",
            [account_id],
        )?;
    }
    Ok(())
}

/// Call inside `Db::write` (multi-statement). Makes `id` the default of `account_id`; the signature must belong to that account.
pub fn set_default(c: &Connection, account_id: i64, id: i64) -> Result<()> {
    let owned: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM signatures WHERE id = ?1 AND account_id = ?2)",
        params![id, account_id],
        |r| r.get(0),
    )?;
    if !owned {
        return Err(Error::NotFound);
    }
    c.execute(
        "UPDATE signatures SET is_default = 0 WHERE account_id = ?1 AND is_default = 1",
        [account_id],
    )?;
    c.execute("UPDATE signatures SET is_default = 1 WHERE id = ?1", [id])?;
    Ok(())
}

/// Largest single signature image.
pub const MAX_IMAGE_BYTES: usize = 1024 * 1024;
/// Largest sum of all images of one signature.
pub const MAX_IMAGES_TOTAL_BYTES: usize = 3 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureImage {
    pub id: i64,
    pub signature_id: i64,
    pub cid: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

/// Stores an inline image of a signature. Call inside `Db::write` (size check and insert).
/// The cid must be a valid Content-ID (same rule as `compose`).
/// Only png/jpeg/gif; at most 1 MiB per image and 3 MiB per signature, else `Error::Invalid`.
pub fn add_image(
    c: &Connection,
    signature_id: i64,
    cid: &str,
    content_type: &str,
    data: &[u8],
) -> Result<i64> {
    if !crate::actions::compose::valid_cid(cid) {
        return Err(Error::Invalid("invalid image content id".into()));
    }
    if !matches!(content_type, "image/png" | "image/jpeg" | "image/gif") {
        return Err(Error::Invalid(format!(
            "unsupported image type: {content_type}"
        )));
    }
    if data.len() > MAX_IMAGE_BYTES {
        return Err(Error::Invalid("signature image larger than 1 MiB".into()));
    }
    let used: i64 = c.query_row(
        "SELECT COALESCE(SUM(LENGTH(data)), 0) FROM signature_images WHERE signature_id = ?1",
        [signature_id],
        |r| r.get(0),
    )?;
    if used as usize + data.len() > MAX_IMAGES_TOTAL_BYTES {
        return Err(Error::Invalid(
            "signature images larger than 3 MiB in total".into(),
        ));
    }
    c.execute(
        "INSERT INTO signature_images (signature_id, cid, content_type, data)
         VALUES (?1, ?2, ?3, ?4)",
        params![signature_id, cid, content_type, data],
    )?;
    Ok(c.last_insert_rowid())
}

/// How many inline images a signature has.
pub fn image_count(c: &Connection, signature_id: i64) -> Result<i64> {
    Ok(c.query_row(
        "SELECT COUNT(*) FROM signature_images WHERE signature_id = ?1",
        [signature_id],
        |r| r.get(0),
    )?)
}

/// The images of a signature in insert order.
pub fn images(c: &Connection, signature_id: i64) -> Result<Vec<SignatureImage>> {
    let mut stmt = c.prepare(
        "SELECT id, signature_id, cid, content_type, data FROM signature_images
         WHERE signature_id = ?1 ORDER BY id",
    )?;
    let rows = stmt.query_map([signature_id], |r| {
        Ok(SignatureImage {
            id: r.get(0)?,
            signature_id: r.get(1)?,
            cid: r.get(2)?,
            content_type: r.get(3)?,
            data: r.get(4)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::new_account;
    use crate::db::{accounts, Db};

    fn two_accounts(db: &Db) -> (i64, i64) {
        db.write(|c| {
            Ok((
                accounts::insert(c, &new_account("a@x.de"), 1)?,
                accounts::insert(c, &new_account("b@x.de"), 1)?,
            ))
        })
        .unwrap()
    }

    #[test]
    fn first_signature_becomes_default_later_ones_do_not() {
        let db = Db::open_in_memory().unwrap();
        let (a, b) = two_accounts(&db);
        db.write(|c| {
            let s1 = create(c, a, "Kurz", "Gruss", None, 10)?;
            let s2 = create(
                c,
                a,
                "Lang",
                "Mit freundlichen Grüßen",
                Some("<b>x</b>"),
                11,
            )?;
            let other = create(c, b, "B", "b", None, 12)?;
            let all = list(c, a)?;
            assert_eq!(all.iter().map(|s| s.id).collect::<Vec<_>>(), vec![s1, s2]);
            assert!(all[0].is_default && !all[1].is_default);
            assert_eq!(all[1].html.as_deref(), Some("<b>x</b>"));
            assert_eq!((all[0].html.clone(), all[0].created_at), (None, 10));
            assert_eq!(default_for(c, a)?.unwrap().id, s1);
            assert_eq!(default_for(c, b)?.unwrap().id, other);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn set_default_moves_the_flag_and_checks_the_account() {
        let db = Db::open_in_memory().unwrap();
        let (a, b) = two_accounts(&db);
        db.write(|c| {
            let s1 = create(c, a, "1", "t", None, 1)?;
            let s2 = create(c, a, "2", "t", None, 2)?;
            let foreign = create(c, b, "f", "t", None, 3)?;
            set_default(c, a, s2)?;
            assert_eq!(default_for(c, a)?.unwrap().id, s2);
            assert!(!get(c, s1)?.is_default);
            assert!(matches!(
                set_default(c, a, foreign),
                Err(crate::Error::NotFound)
            ));
            assert_eq!(default_for(c, a)?.unwrap().id, s2);
            assert!(get(c, foreign)?.is_default);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn deleting_the_default_promotes_the_oldest_remaining() {
        let db = Db::open_in_memory().unwrap();
        let (a, _) = two_accounts(&db);
        db.write(|c| {
            let s1 = create(c, a, "1", "t", None, 1)?;
            let s2 = create(c, a, "2", "t", None, 2)?;
            let s3 = create(c, a, "3", "t", None, 3)?;
            delete(c, s2)?; // not the default: default stays
            assert_eq!(default_for(c, a)?.unwrap().id, s1);
            delete(c, s1)?;
            assert_eq!(default_for(c, a)?.unwrap().id, s3);
            delete(c, s3)?;
            assert!(default_for(c, a)?.is_none());
            assert!(list(c, a)?.is_empty());
            assert!(matches!(delete(c, s3), Err(crate::Error::NotFound)));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn update_and_get() {
        let db = Db::open_in_memory().unwrap();
        let (a, _) = two_accounts(&db);
        db.write(|c| {
            let s = create(c, a, "alt", "alt", Some("<p>alt</p>"), 1)?;
            update(c, s, "neu", "neuer Text", None)?;
            let got = get(c, s)?;
            assert_eq!(
                (
                    got.name.as_str(),
                    got.text.as_str(),
                    got.html,
                    got.is_default
                ),
                ("neu", "neuer Text", None, true)
            );
            assert!(matches!(
                update(c, 999, "x", "y", None),
                Err(crate::Error::NotFound)
            ));
            assert!(matches!(get(c, 999), Err(crate::Error::NotFound)));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn source_is_null_for_created_and_set_by_set_source() {
        let db = Db::open_in_memory().unwrap();
        let (a, _) = two_accounts(&db);
        db.write(|c| {
            let s = create(c, a, "1", "t", None, 1)?;
            assert_eq!(get(c, s)?.source, None);
            set_source(c, s, "outlook")?;
            assert_eq!(get(c, s)?.source.as_deref(), Some("outlook"));
            update(c, s, "neu", "t2", None)?;
            assert_eq!(get(c, s)?.source.as_deref(), Some("outlook"));
            assert!(matches!(
                set_source(c, 999, "outlook"),
                Err(crate::Error::NotFound)
            ));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn deleting_the_account_cascades() {
        let db = Db::open_in_memory().unwrap();
        let (a, _) = two_accounts(&db);
        db.write(|c| {
            create(c, a, "1", "t", None, 1)?;
            accounts::delete(c, a)?;
            let n: i64 = c.query_row("SELECT COUNT(*) FROM signatures", [], |r| r.get(0))?;
            assert_eq!(n, 0);
            Ok(())
        })
        .unwrap();
    }

    const MIB: usize = 1024 * 1024;

    #[test]
    fn image_round_trip_in_insert_order() {
        let db = Db::open_in_memory().unwrap();
        let (a, _) = two_accounts(&db);
        db.write(|c| {
            let s = create(c, a, "1", "t", None, 1)?;
            let other = create(c, a, "2", "t", None, 2)?;
            add_image(c, s, "logo", "image/png", &[1, 2, 3])?;
            add_image(c, s, "foto", "image/jpeg", &[0, 255])?;
            add_image(c, other, "logo", "image/gif", &[9])?;
            let got = images(c, s)?;
            assert_eq!(
                got.iter()
                    .map(|i| (i.cid.as_str(), i.content_type.as_str(), i.data.clone()))
                    .collect::<Vec<_>>(),
                vec![
                    ("logo", "image/png", vec![1, 2, 3]),
                    ("foto", "image/jpeg", vec![0, 255])
                ]
            );
            assert!(got.iter().all(|i| i.signature_id == s));
            assert_eq!(images(c, other)?.len(), 1);
            // the same cid twice in one signature is refused
            assert!(add_image(c, s, "logo", "image/png", &[1]).is_err());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn deleting_a_signature_or_account_removes_its_images() {
        let db = Db::open_in_memory().unwrap();
        let (a, _) = two_accounts(&db);
        db.write(|c| {
            let s1 = create(c, a, "1", "t", None, 1)?;
            let s2 = create(c, a, "2", "t", None, 2)?;
            add_image(c, s1, "x", "image/png", &[1])?;
            add_image(c, s2, "x", "image/png", &[1])?;
            let n = |c: &Connection| -> i64 {
                c.query_row("SELECT COUNT(*) FROM signature_images", [], |r| r.get(0))
                    .unwrap()
            };
            assert_eq!(n(c), 2);
            delete(c, s1)?;
            assert_eq!(n(c), 1);
            accounts::delete(c, a)?;
            assert_eq!(n(c), 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn image_size_limits_are_enforced_at_insert() {
        let db = Db::open_in_memory().unwrap();
        let (a, _) = two_accounts(&db);
        db.write(|c| {
            let s = create(c, a, "1", "t", None, 1)?;
            assert!(matches!(
                add_image(c, s, "big", "image/png", &vec![0; MIB + 1]),
                Err(crate::Error::Invalid(_))
            ));
            for i in 0..3 {
                add_image(c, s, &format!("i{i}"), "image/png", &vec![0; MIB])?;
            }
            assert!(matches!(
                add_image(c, s, "more", "image/png", &[1]),
                Err(crate::Error::Invalid(_))
            ));
            assert_eq!(images(c, s)?.len(), 3);
            // the total is per signature
            let s2 = create(c, a, "2", "t", None, 2)?;
            add_image(c, s2, "i0", "image/png", &vec![0; MIB])?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn other_content_types_and_missing_signatures_are_refused() {
        let db = Db::open_in_memory().unwrap();
        let (a, _) = two_accounts(&db);
        db.write(|c| {
            let s = create(c, a, "1", "t", None, 1)?;
            for ct in ["image/svg+xml", "text/html", "IMAGE/PNG", ""] {
                assert!(
                    matches!(
                        add_image(c, s, "x", ct, &[1]),
                        Err(crate::Error::Invalid(_))
                    ),
                    "{ct}"
                );
            }
            assert!(add_image(c, 999, "x", "image/png", &[1]).is_err());
            assert!(images(c, s)?.is_empty());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn add_image_validates_the_cid_like_compose() {
        let db = Db::open_in_memory().unwrap();
        let (a, _) = two_accounts(&db);
        db.write(|c| {
            let s = create(c, a, "1", "t", None, 1)?;
            for cid in ["", "a b", "a>b", "a<b", "a\r\nX: y"] {
                assert!(
                    matches!(
                        add_image(c, s, cid, "image/png", &[1]),
                        Err(crate::Error::Invalid(_))
                    ),
                    "{cid:?}"
                );
            }
            add_image(c, s, "img1@mailbrain", "image/png", &[1])?;
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn the_table_refuses_oversized_data_even_without_add_image() {
        let db = Db::open_in_memory().unwrap();
        let (a, _) = two_accounts(&db);
        db.write(|c| {
            let s = create(c, a, "1", "t", None, 1)?;
            let raw = |data: Vec<u8>| {
                c.execute(
                    "INSERT INTO signature_images (signature_id, cid, content_type, data)
                     VALUES (?1, 'x', 'image/png', ?2)",
                    params![s, data],
                )
            };
            assert!(raw(vec![0; MIB + 1]).is_err());
            assert!(raw(vec![0; MIB]).is_ok());
            Ok(())
        })
        .unwrap();
    }
}
