//! Per-mailbox writing style guides, one per register.

use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::Serialize;

use crate::style::Register;
use crate::{Error, Result};

/// Longest style guide text, in characters.
pub const STYLE_GUIDE_MAX_CHARS: usize = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GuideSource {
    Agent,
    Endpoint,
    Manual,
}

impl GuideSource {
    fn as_str(self) -> &'static str {
        match self {
            GuideSource::Agent => "agent",
            GuideSource::Endpoint => "endpoint",
            GuideSource::Manual => "manual",
        }
    }

    fn parse(s: &str) -> Option<GuideSource> {
        match s {
            "agent" => Some(GuideSource::Agent),
            "endpoint" => Some(GuideSource::Endpoint),
            "manual" => Some(GuideSource::Manual),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StyleGuide {
    pub account_id: i64,
    pub register: Register,
    pub text: String,
    pub source: GuideSource,
    pub model: Option<String>,
    pub sample_count: Option<u32>,
    pub generated_at: Option<i64>,
    pub edited_by_user: bool,
    pub updated_at: i64,
}

/// A generated guide to store.
#[derive(Debug, Clone, Copy)]
pub struct Generated<'a> {
    pub text: &'a str,
    pub source: GuideSource,
    pub model: Option<&'a str>,
    pub sample_count: Option<u32>,
}

/// A hand-edited guide the user agreed to have replaced, as it stood then. A later edit is not
/// covered: it keeps its mark and wins over the generated guide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmedEdit {
    pub text: String,
    pub updated_at: i64,
}

impl ConfirmedEdit {
    /// The permission for `g` when it is an edited guide.
    pub fn of(g: &StyleGuide) -> Option<ConfirmedEdit> {
        g.edited_by_user.then(|| ConfirmedEdit {
            text: g.text.clone(),
            updated_at: g.updated_at,
        })
    }

    /// Whether `g` is still the edit the user agreed to replace.
    pub fn covers(&self, g: &StyleGuide) -> bool {
        g.text == self.text && g.updated_at == self.updated_at
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved,
    /// The stored guide was edited by the user and was not overwritten.
    EditedByUser,
}

const COLUMNS: &str = "account_id, register, text, source, model, sample_count, generated_at, \
                       edited_by_user, updated_at";

fn bad(what: &str) -> Error {
    Error::Internal(format!("invalid {what} in style_guides"))
}

fn from_row(r: &Row) -> Result<StyleGuide> {
    let register: String = r.get(1)?;
    let source: String = r.get(3)?;
    Ok(StyleGuide {
        account_id: r.get(0)?,
        register: Register::parse(&register).ok_or_else(|| bad("register"))?,
        text: r.get(2)?,
        source: GuideSource::parse(&source).ok_or_else(|| bad("source"))?,
        model: r.get(4)?,
        sample_count: r.get(5)?,
        generated_at: r.get(6)?,
        edited_by_user: r.get::<_, i64>(7)? != 0,
        updated_at: r.get(8)?,
    })
}

pub fn get(c: &Connection, account_id: i64, register: Register) -> Result<Option<StyleGuide>> {
    let mut stmt = c.prepare(&format!(
        "SELECT {COLUMNS} FROM style_guides WHERE account_id = ?1 AND register = ?2"
    ))?;
    let mut rows = stmt.query(params![account_id, register.as_str()])?;
    rows.next()?.map(from_row).transpose()
}

/// All guides of the account, formal first.
pub fn list(c: &Connection, account_id: i64) -> Result<Vec<StyleGuide>> {
    let mut stmt = c.prepare(&format!(
        "SELECT {COLUMNS} FROM style_guides WHERE account_id = ?1 ORDER BY register"
    ))?;
    let mut rows = stmt.query([account_id])?;
    let mut out = Vec::new();
    while let Some(r) = rows.next()? {
        out.push(from_row(r)?);
    }
    Ok(out)
}

/// Trims the text and checks the limit on the trimmed text.
fn check_text(text: &str) -> Result<&str> {
    let text = text.trim();
    if text.chars().count() > STYLE_GUIDE_MAX_CHARS {
        return Err(Error::Invalid(format!(
            "style guide is longer than {STYLE_GUIDE_MAX_CHARS} characters"
        )));
    }
    Ok(text)
}

fn check_account(c: &Connection, account_id: i64) -> Result<()> {
    let found: Option<i64> = c
        .query_row("SELECT id FROM accounts WHERE id = ?1", [account_id], |r| {
            r.get(0)
        })
        .optional()?;
    found.map(|_| ()).ok_or(Error::NotFound)
}

/// Stores a generated guide (`edited_by_user = 0`, `generated_at = now`). An edited guide is
/// kept unless `overwrite_edited`.
pub fn save_generated(
    c: &Connection,
    account_id: i64,
    register: Register,
    g: &Generated,
    now: i64,
    overwrite_edited: bool,
) -> Result<SaveOutcome> {
    let text = check_text(g.text)?;
    check_account(c, account_id)?;
    if !overwrite_edited {
        if let Some(existing) = get(c, account_id, register)? {
            if existing.edited_by_user {
                return Ok(SaveOutcome::EditedByUser);
            }
        }
    }
    c.execute(
        "INSERT INTO style_guides (account_id, register, text, source, model, sample_count,
                                   generated_at, edited_by_user, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?7)
         ON CONFLICT (account_id, register) DO UPDATE SET
             text = excluded.text, source = excluded.source, model = excluded.model,
             sample_count = excluded.sample_count, generated_at = excluded.generated_at,
             edited_by_user = 0, updated_at = excluded.updated_at",
        params![
            account_id,
            register.as_str(),
            text,
            g.source.as_str(),
            g.model,
            g.sample_count,
            now
        ],
    )?;
    Ok(SaveOutcome::Saved)
}

/// The user's edit. Empty text deletes the guide; otherwise the guide is marked as edited and
/// keeps its source (`manual` for a new one).
pub fn save_manual(
    c: &Connection,
    account_id: i64,
    register: Register,
    text: &str,
    now: i64,
) -> Result<()> {
    let text = check_text(text)?;
    check_account(c, account_id)?;
    if text.is_empty() {
        c.execute(
            "DELETE FROM style_guides WHERE account_id = ?1 AND register = ?2",
            params![account_id, register.as_str()],
        )?;
        return Ok(());
    }
    c.execute(
        "INSERT INTO style_guides (account_id, register, text, source, edited_by_user, updated_at)
         VALUES (?1, ?2, ?3, 'manual', 1, ?4)
         ON CONFLICT (account_id, register) DO UPDATE SET
             text = excluded.text, edited_by_user = 1, updated_at = excluded.updated_at",
        params![account_id, register.as_str(), text, now],
    )?;
    Ok(())
}

/// Clears the edited flag so a generated guide may replace the text again.
pub fn clear_edited(c: &Connection, account_id: i64, register: Register) -> Result<()> {
    c.execute(
        "UPDATE style_guides SET edited_by_user = 0 WHERE account_id = ?1 AND register = ?2",
        params![account_id, register.as_str()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::new_account;
    use crate::db::{accounts, settings};
    use crate::Db;

    fn setup() -> (Db, i64) {
        let db = Db::open_in_memory().unwrap();
        let id = db
            .read(|c| accounts::insert(c, &new_account("a@x.de"), 1))
            .unwrap();
        (db, id)
    }

    fn generated(text: &str) -> Generated<'_> {
        Generated {
            text,
            source: GuideSource::Endpoint,
            model: Some("m1"),
            sample_count: Some(40),
        }
    }

    #[test]
    fn save_generated_then_get() {
        let (db, id) = setup();
        let out = db
            .write(|tx| save_generated(tx, id, Register::Formal, &generated("Kurz."), 100, false))
            .unwrap();
        assert_eq!(out, SaveOutcome::Saved);
        let g = db.read(|c| get(c, id, Register::Formal)).unwrap().unwrap();
        assert_eq!(g.text, "Kurz.");
        assert_eq!(g.source, GuideSource::Endpoint);
        assert_eq!(g.model.as_deref(), Some("m1"));
        assert_eq!(g.sample_count, Some(40));
        assert_eq!(g.generated_at, Some(100));
        assert!(!g.edited_by_user);
        assert!(db
            .read(|c| get(c, id, Register::Personal))
            .unwrap()
            .is_none());
    }

    #[test]
    fn manual_edit_blocks_generated_overwrite() {
        let (db, id) = setup();
        db.write(|tx| save_generated(tx, id, Register::Formal, &generated("Alt."), 100, false))
            .unwrap();
        db.write(|tx| save_manual(tx, id, Register::Formal, "Meins.", 200))
            .unwrap();
        let g = db.read(|c| get(c, id, Register::Formal)).unwrap().unwrap();
        assert!(g.edited_by_user);
        assert_eq!(g.source, GuideSource::Endpoint);
        let out = db
            .write(|tx| save_generated(tx, id, Register::Formal, &generated("Neu."), 300, false))
            .unwrap();
        assert_eq!(out, SaveOutcome::EditedByUser);
        let g = db.read(|c| get(c, id, Register::Formal)).unwrap().unwrap();
        assert_eq!(g.text, "Meins.");
        let out = db
            .write(|tx| save_generated(tx, id, Register::Formal, &generated("Neu."), 300, true))
            .unwrap();
        assert_eq!(out, SaveOutcome::Saved);
        let g = db.read(|c| get(c, id, Register::Formal)).unwrap().unwrap();
        assert_eq!(g.text, "Neu.");
        assert!(!g.edited_by_user);
    }

    #[test]
    fn clear_edited_allows_overwrite() {
        let (db, id) = setup();
        db.write(|tx| save_manual(tx, id, Register::Personal, "Meins.", 1))
            .unwrap();
        let g = db
            .read(|c| get(c, id, Register::Personal))
            .unwrap()
            .unwrap();
        assert_eq!(g.source, GuideSource::Manual);
        db.write(|tx| clear_edited(tx, id, Register::Personal))
            .unwrap();
        let out = db
            .write(|tx| save_generated(tx, id, Register::Personal, &generated("Neu."), 2, false))
            .unwrap();
        assert_eq!(out, SaveOutcome::Saved);
    }

    #[test]
    fn save_manual_empty_deletes() {
        let (db, id) = setup();
        db.write(|tx| save_manual(tx, id, Register::Formal, "Text", 1))
            .unwrap();
        db.write(|tx| save_manual(tx, id, Register::Formal, "", 2))
            .unwrap();
        assert!(db.read(|c| get(c, id, Register::Formal)).unwrap().is_none());
    }

    #[test]
    fn text_over_limit_is_refused() {
        let (db, id) = setup();
        let long = "x".repeat(STYLE_GUIDE_MAX_CHARS + 1);
        assert!(matches!(
            db.write(|tx| save_manual(tx, id, Register::Formal, &long, 1)),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            db.write(|tx| save_generated(tx, id, Register::Formal, &generated(&long), 1, true)),
            Err(Error::Invalid(_))
        ));
        let ok = "x".repeat(STYLE_GUIDE_MAX_CHARS);
        db.write(|tx| save_manual(tx, id, Register::Formal, &ok, 1))
            .unwrap();
    }

    #[test]
    fn saved_text_is_trimmed() {
        let (db, id) = setup();
        db.write(|tx| {
            save_manual(
                tx,
                id,
                Register::Formal,
                "  Anrede
 ",
                1,
            )
        })
        .unwrap();
        let g = db.read(|c| get(c, id, Register::Formal)).unwrap().unwrap();
        assert_eq!(g.text, "Anrede");
        db.write(|tx| {
            save_generated(
                tx,
                id,
                Register::Personal,
                &generated(
                    " Du.
",
                ),
                1,
                true,
            )
        })
        .unwrap();
        let g = db
            .read(|c| get(c, id, Register::Personal))
            .unwrap()
            .unwrap();
        assert_eq!(g.text, "Du.");
        let padded = format!(
            "  {}
 ",
            "x".repeat(STYLE_GUIDE_MAX_CHARS)
        );
        db.write(|tx| save_manual(tx, id, Register::Formal, &padded, 2))
            .unwrap();
        let g = db.read(|c| get(c, id, Register::Formal)).unwrap().unwrap();
        assert_eq!(g.text.chars().count(), STYLE_GUIDE_MAX_CHARS);
    }

    #[test]
    fn unknown_account_is_not_found() {
        let (db, _) = setup();
        assert!(matches!(
            db.write(|tx| save_manual(tx, 999, Register::Formal, "x", 1)),
            Err(Error::NotFound)
        ));
    }

    #[test]
    fn list_puts_formal_first() {
        let (db, id) = setup();
        db.write(|tx| save_manual(tx, id, Register::Personal, "p", 1))
            .unwrap();
        db.write(|tx| save_manual(tx, id, Register::Formal, "f", 1))
            .unwrap();
        let l = db.read(|c| list(c, id)).unwrap();
        let regs: Vec<_> = l.iter().map(|g| g.register).collect();
        assert_eq!(regs, vec![Register::Formal, Register::Personal]);
    }

    #[test]
    fn rows_go_with_the_account() {
        let (db, id) = setup();
        db.write(|tx| save_manual(tx, id, Register::Formal, "f", 1))
            .unwrap();
        db.write(|tx| settings::set_style_generator(tx, id, settings::Generator::Agent))
            .unwrap();
        db.write(|tx| accounts::delete(tx, id)).unwrap();
        assert!(db.read(|c| list(c, id)).unwrap().is_empty());
        let key: Option<String> = db
            .read(|c| {
                Ok(c.query_row(
                    "SELECT value FROM meta WHERE key = ?1",
                    [settings::style_generator_key(id)],
                    |r| r.get(0),
                )
                .optional()?)
            })
            .unwrap();
        assert!(key.is_none());
    }
}
