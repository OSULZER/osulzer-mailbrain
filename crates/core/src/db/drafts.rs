//! Drafts created through the agent interface. The mail itself lives on the server (Drafts
//! folder); this table keeps the parts, the location and the id agents use.

use rusqlite::{params, Connection, OptionalExtension};

use crate::i18n::Lang;
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDraft {
    pub account_id: i64,
    pub folder_id: Option<i64>,
    pub uid: Option<u32>,
    pub message_id_header: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub text: String,
    pub signature_id: Option<i64>,
    pub in_reply_to: Option<i64>,
    /// The forwarded original; `None` for other drafts (or once the original is gone).
    pub forward_of: Option<i64>,
    /// Whether the original's attachments go with the forward.
    pub forward_attachments: bool,
    /// The draft is a forward (kept when the original is deleted and `forward_of` cleared).
    pub is_forward: bool,
    /// The language the draft was composed in; `None` for drafts from before it was stored.
    pub mail_language: Option<Lang>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    pub id: i64,
    pub account_id: i64,
    pub folder_id: Option<i64>,
    pub uid: Option<u32>,
    pub message_id_header: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub subject: String,
    pub text: String,
    pub signature_id: Option<i64>,
    pub in_reply_to: Option<i64>,
    pub forward_of: Option<i64>,
    pub forward_attachments: bool,
    pub is_forward: bool,
    /// The language the draft was composed in; `None` for drafts from before it was stored.
    pub mail_language: Option<Lang>,
    pub created_at: i64,
    pub sent_at: Option<i64>,
}

fn json_list(v: &[String]) -> Result<String> {
    serde_json::to_string(v).map_err(|e| Error::Invalid(format!("recipients: {e}")))
}

fn parse_list(s: &str) -> Result<Vec<String>> {
    serde_json::from_str(s).map_err(|e| Error::Invalid(format!("recipients: {e}")))
}

pub fn insert(c: &Connection, d: &NewDraft, now: i64) -> Result<i64> {
    c.execute(
        "INSERT INTO drafts (account_id, folder_id, uid, message_id_header, to_json, cc_json,
                             bcc_json, subject, text, signature_id, in_reply_to, created_at,
                             forward_of, forward_attachments, is_forward, mail_language)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            d.account_id,
            d.folder_id,
            d.uid,
            d.message_id_header,
            json_list(&d.to)?,
            json_list(&d.cc)?,
            json_list(&d.bcc)?,
            d.subject,
            d.text,
            d.signature_id,
            d.in_reply_to,
            now,
            d.forward_of,
            d.forward_attachments,
            d.is_forward,
            d.mail_language.map(Lang::as_str)
        ],
    )?;
    Ok(c.last_insert_rowid())
}

pub fn get(c: &Connection, id: i64) -> Result<Draft> {
    let (mut d, lists) = c
        .query_row(
            "SELECT id, account_id, folder_id, uid, message_id_header, to_json, cc_json, bcc_json,
                    subject, text, signature_id, in_reply_to, created_at, sent_at,
                    forward_of, forward_attachments, is_forward, mail_language
             FROM drafts WHERE id = ?1",
            [id],
            |r| {
                Ok((
                    Draft {
                        id: r.get(0)?,
                        account_id: r.get(1)?,
                        folder_id: r.get(2)?,
                        uid: r.get(3)?,
                        message_id_header: r.get(4)?,
                        to: vec![],
                        cc: vec![],
                        bcc: vec![],
                        subject: r.get(8)?,
                        text: r.get(9)?,
                        signature_id: r.get(10)?,
                        in_reply_to: r.get(11)?,
                        forward_of: r.get(14)?,
                        forward_attachments: r.get(15)?,
                        is_forward: r.get(16)?,
                        mail_language: r
                            .get::<_, Option<String>>(17)?
                            .and_then(|l| Lang::parse(&l)),
                        created_at: r.get(12)?,
                        sent_at: r.get(13)?,
                    },
                    [
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, String>(7)?,
                    ],
                ))
            },
        )
        .optional()?
        .ok_or(Error::NotFound)?;
    let [to, cc, bcc] = lists;
    d.to = parse_list(&to)?;
    d.cc = parse_list(&cc)?;
    d.bcc = parse_list(&bcc)?;
    Ok(d)
}

/// Records where the draft lies on the server after the APPEND.
pub fn set_location(c: &Connection, id: i64, folder_id: i64, uid: u32) -> Result<()> {
    let n = c.execute(
        "UPDATE drafts SET folder_id = ?1, uid = ?2 WHERE id = ?3",
        params![folder_id, uid, id],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

pub fn mark_sent(c: &Connection, id: i64, now: i64) -> Result<()> {
    let n = c.execute(
        "UPDATE drafts SET sent_at = ?1 WHERE id = ?2",
        params![now, id],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::new_account;
    use crate::db::{accounts, folders, Db};

    fn new(account_id: i64) -> NewDraft {
        NewDraft {
            account_id,
            folder_id: None,
            uid: None,
            message_id_header: "<u@x.de>".into(),
            to: vec!["a@y.de".into()],
            cc: vec![],
            bcc: vec!["b@y.de".into(), "c@y.de".into()],
            subject: "Hallo".into(),
            text: "Text".into(),
            signature_id: None,
            in_reply_to: None,
            forward_of: None,
            forward_attachments: false,
            is_forward: false,
            mail_language: Some(Lang::En),
        }
    }

    #[test]
    fn insert_get_set_location_mark_sent() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let acc = accounts::insert(c, &new_account("a@x.de"), 1)?;
            let f = folders::upsert(c, acc, "Drafts", None)?;
            let id = insert(c, &new(acc), 100)?;
            let d = get(c, id)?;
            assert_eq!((d.account_id, d.created_at, d.sent_at), (acc, 100, None));
            assert_eq!(d.to, vec!["a@y.de"]);
            assert!(d.cc.is_empty());
            assert_eq!(d.bcc, vec!["b@y.de", "c@y.de"]);
            assert_eq!((d.subject.as_str(), d.text.as_str()), ("Hallo", "Text"));
            assert_eq!(d.message_id_header, "<u@x.de>");
            assert_eq!(d.mail_language, Some(Lang::En));
            assert_eq!(
                (d.folder_id, d.uid, d.signature_id, d.in_reply_to),
                (None, None, None, None)
            );
            set_location(c, id, f, 42)?;
            let d = get(c, id)?;
            assert_eq!((d.folder_id, d.uid), (Some(f), Some(42)));
            mark_sent(c, id, 200)?;
            assert_eq!(get(c, id)?.sent_at, Some(200));
            for r in [set_location(c, 999, f, 1), mark_sent(c, 999, 1)] {
                assert!(matches!(r, Err(crate::Error::NotFound)));
            }
            assert!(matches!(get(c, 999), Err(crate::Error::NotFound)));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn ids_are_not_reused_and_folder_delete_keeps_the_draft() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let acc = accounts::insert(c, &new_account("a@x.de"), 1)?;
            let f = folders::upsert(c, acc, "Drafts", None)?;
            let first = insert(c, &new(acc), 1)?;
            set_location(c, first, f, 7)?;
            c.execute("DELETE FROM folders WHERE id = ?1", [f])?;
            assert_eq!(get(c, first)?.folder_id, None);
            c.execute("DELETE FROM drafts WHERE id = ?1", [first])?;
            assert!(insert(c, &new(acc), 2)? > first);
            accounts::delete(c, acc)?;
            let n: i64 = c.query_row("SELECT COUNT(*) FROM drafts", [], |r| r.get(0))?;
            assert_eq!(n, 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn forward_fields_round_trip_and_original_delete_nulls_them() {
        let db = Db::open_in_memory().unwrap();
        db.write(|c| {
            let acc = accounts::insert(c, &new_account("a@x.de"), 1)?;
            let f = folders::upsert(c, acc, "INBOX", None)?;
            let m = crate::db::testutil::add_msg(c, "k", 1, f, 1);
            let mut nd = new(acc);
            nd.forward_of = Some(m);
            nd.forward_attachments = true;
            nd.is_forward = true;
            let id = insert(c, &nd, 1)?;
            let d = get(c, id)?;
            assert_eq!(
                (d.forward_of, d.forward_attachments, d.is_forward),
                (Some(m), true, true)
            );
            c.execute("DELETE FROM messages WHERE id = ?1", [m])?;
            let d = get(c, id)?;
            assert_eq!(
                (d.forward_of, d.forward_attachments, d.is_forward),
                (None, true, true)
            );
            assert!(!get(c, insert(c, &new(acc), 1)?)?.is_forward);
            Ok(())
        })
        .unwrap();
    }
}
