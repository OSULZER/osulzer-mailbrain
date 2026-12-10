//! Storage of the spam filter: the switch per account, the moves the filter made and the
//! senders it must not judge. Addresses are compared lower-cased and trimmed.

use rusqlite::{params, Connection};

use crate::db::folders::{self, FolderRole};
use crate::db::queue::{MAX_ATTEMPTS, STAGE_SPAM};
use crate::{Error, Result};

fn norm(addr: &str) -> String {
    addr.trim().to_lowercase()
}

pub fn enabled(c: &Connection, account_id: i64) -> Result<bool> {
    let on: Option<bool> = rusqlite::OptionalExtension::optional(c.query_row(
        "SELECT spam_filter <> 0 FROM accounts WHERE id = ?1",
        [account_id],
        |r| r.get(0),
    ))?;
    Ok(on.unwrap_or(false))
}

/// Switching off also deletes the `spam` queue entries of the mails located in a folder of
/// the account.
pub fn set_enabled(c: &Connection, account_id: i64, on: bool) -> Result<()> {
    c.execute(
        "UPDATE accounts SET spam_filter = ?2 WHERE id = ?1",
        params![account_id, on],
    )?;
    if !on {
        c.execute(
            "DELETE FROM index_queue
             WHERE stage = ?2 AND object_type = 'message' AND object_id IN (
               SELECT l.message_id FROM message_locations l
               JOIN folders f ON f.id = l.folder_id WHERE f.account_id = ?1)",
            params![account_id, STAGE_SPAM],
        )?;
    }
    Ok(())
}

pub fn any_enabled(c: &Connection) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS (SELECT 1 FROM accounts WHERE spam_filter <> 0)",
        [],
        |r| r.get(0),
    )?)
}

pub struct NewMove<'a> {
    pub account_id: i64,
    pub message_id_header: Option<&'a str>,
    pub from_addr: &'a str,
    pub ts: i64,
    pub activity_id: i64,
}

pub fn record_move(c: &Connection, m: &NewMove) -> Result<i64> {
    c.execute(
        "INSERT INTO spam_moves (account_id, message_id_header, from_addr, ts, activity_id)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            m.account_id,
            m.message_id_header,
            norm(m.from_addr),
            m.ts,
            m.activity_id
        ],
    )?;
    Ok(c.last_insert_rowid())
}

pub fn moved_before(c: &Connection, account_id: i64, message_id_header: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS (SELECT 1 FROM spam_moves
                        WHERE account_id = ?1 AND message_id_header = ?2)",
        params![account_id, message_id_header],
        |r| r.get(0),
    )?)
}

/// Marks the moves matching `where_clause` as taken back and remembers their senders. An
/// empty sender (a mail without From) is never remembered: it would exempt every such mail.
fn take_back(c: &Connection, where_clause: &str, p: impl rusqlite::Params + Copy) -> Result<()> {
    c.execute(
        &format!(
            "INSERT OR IGNORE INTO spam_known_senders (account_id, addr)
             SELECT account_id, from_addr FROM spam_moves
             WHERE ({where_clause}) AND from_addr <> ''"
        ),
        p,
    )?;
    c.execute(
        &format!("UPDATE spam_moves SET taken_back = 1 WHERE {where_clause}"),
        p,
    )?;
    Ok(())
}

/// The user's "Not spam" on the filter's activity row: the only way a sender is learnt (a
/// Message-ID seen again proves nothing, anyone can reuse it).
pub fn take_back_by_activity(c: &Connection, activity_id: i64) -> Result<()> {
    take_back(c, "activity_id = ?1", params![activity_id])
}

/// The address is known when the user took a mail of it back, it is an own account address, or
/// the user wrote to it (To/Cc of a mail in the Sent folder of any account). An empty address
/// is never known.
pub fn is_known_sender(c: &Connection, account_id: i64, addr: &str) -> Result<bool> {
    let addr = norm(addr);
    if addr.is_empty() {
        return Ok(false);
    }
    let found: bool = c.query_row(
        "SELECT EXISTS (SELECT 1 FROM spam_known_senders WHERE account_id = ?1 AND addr = ?2)
             OR EXISTS (SELECT 1 FROM accounts WHERE lower(trim(address)) = ?2)",
        params![account_id, addr],
        |r| r.get(0),
    )?;
    if found {
        return Ok(true);
    }
    let account_ids: Vec<i64> = c
        .prepare("SELECT id FROM accounts")?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    for id in account_ids {
        let Some((sent, _)) = folders::role_folder(c, id, FolderRole::Sent)? else {
            continue;
        };
        let hit: bool = c.query_row(
            "SELECT EXISTS (
               SELECT 1 FROM message_locations l JOIN messages m ON m.id = l.message_id
               WHERE l.folder_id = ?1 AND (
                 EXISTS (SELECT 1 FROM json_each(m.to_json) j
                         WHERE lower(trim(json_extract(j.value, '$.addr'))) = ?2)
                 OR EXISTS (SELECT 1 FROM json_each(m.cc_json) j
                            WHERE lower(trim(json_extract(j.value, '$.addr'))) = ?2)))",
            params![sent.id, addr],
            |r| r.get(0),
        )?;
        if hit {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The `spam` queue entries with attempts left of mails located in a folder of the account:
/// mails the filter has not judged yet and will still try.
pub fn waiting(c: &Connection, account_id: i64) -> Result<u32> {
    Ok(c.query_row(
        "SELECT COUNT(*) FROM index_queue q
         WHERE q.stage = ?2 AND q.object_type = 'message' AND q.attempts < ?3 AND EXISTS (
           SELECT 1 FROM message_locations l JOIN folders f ON f.id = l.folder_id
           WHERE l.message_id = q.object_id AND f.account_id = ?1)",
        params![account_id, STAGE_SPAM, MAX_ATTEMPTS],
        |r| r.get(0),
    )?)
}

/// Per account, the number of moves with `ts >= since` that were not taken back.
pub fn moved_since(c: &Connection, since: i64) -> Result<Vec<(i64, u32)>> {
    let mut stmt = c.prepare(
        "SELECT account_id, COUNT(*) FROM spam_moves WHERE ts >= ?1 AND taken_back = 0
         GROUP BY account_id ORDER BY account_id",
    )?;
    let rows = stmt
        .query_map([since], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows)
}

pub const THRESHOLD_RANGE: std::ops::RangeInclusive<u8> = 50..=100;

/// Score from which the filter moves a mail of the account; 80 unless set.
pub fn threshold(c: &Connection, account_id: i64) -> Result<u8> {
    let v: Option<u8> = rusqlite::OptionalExtension::optional(c.query_row(
        "SELECT spam_threshold FROM accounts WHERE id = ?1",
        [account_id],
        |r| r.get(0),
    ))?;
    Ok(v.unwrap_or(80))
}

pub fn set_threshold(c: &Connection, account_id: i64, value: u8) -> Result<()> {
    if !THRESHOLD_RANGE.contains(&value) {
        return Err(Error::Invalid(format!("spam threshold: {value}")));
    }
    c.execute(
        "UPDATE accounts SET spam_threshold = ?2 WHERE id = ?1",
        params![account_id, value],
    )?;
    Ok(())
}

/// Ratings kept per mailbox.
pub const RATINGS_KEPT: u32 = 100;

pub struct NewRating<'a> {
    pub account_id: i64,
    pub ts: i64,
    pub from_addr: &'a str,
    pub subject: Option<&'a str>,
    pub score: Option<u8>,
    pub reason: &'a str,
}

/// Stores the rating and drops the mailbox's rows beyond the newest `RATINGS_KEPT`.
pub fn add_rating(c: &Connection, r: &NewRating) -> Result<i64> {
    c.execute(
        "INSERT INTO spam_ratings (account_id, ts, from_addr, subject, score, reason)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            r.account_id,
            r.ts,
            r.from_addr,
            r.subject,
            r.score,
            r.reason
        ],
    )?;
    let id = c.last_insert_rowid();
    c.execute(
        "DELETE FROM spam_ratings WHERE account_id = ?1 AND id NOT IN (
           SELECT id FROM spam_ratings WHERE account_id = ?1 ORDER BY id DESC LIMIT ?2)",
        params![r.account_id, RATINGS_KEPT],
    )?;
    Ok(id)
}

pub fn mark_rating_moved(c: &Connection, rating_id: i64) -> Result<()> {
    c.execute(
        "UPDATE spam_ratings SET moved = 1 WHERE id = ?1",
        [rating_id],
    )?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Rating {
    pub id: i64,
    pub ts: i64,
    pub from_addr: String,
    pub subject: Option<String>,
    pub score: Option<u8>,
    pub moved: bool,
    pub reason: String,
}

/// The mailbox's ratings, newest first.
pub fn ratings(c: &Connection, account_id: i64) -> Result<Vec<Rating>> {
    let mut stmt = c.prepare(
        "SELECT id, ts, from_addr, subject, score, moved <> 0, reason FROM spam_ratings
         WHERE account_id = ?1 ORDER BY id DESC",
    )?;
    let rows = stmt
        .query_map([account_id], |r| {
            Ok(Rating {
                id: r.get(0)?,
                ts: r.get(1)?,
                from_addr: r.get(2)?,
                subject: r.get(3)?,
                score: r.get(4)?,
                moved: r.get(5)?,
                reason: r.get(6)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::{add_msg, add_sent, new_account};
    use crate::db::{accounts, queue};
    use crate::Db;

    fn two_accounts(db: &Db) -> (i64, i64) {
        db.write(|c| {
            Ok((
                accounts::insert(c, &new_account("Me@X.de"), 1)?,
                accounts::insert(c, &new_account("other@y.de"), 1)?,
            ))
        })
        .unwrap()
    }

    fn mv<'a>(
        account_id: i64,
        header: &'a str,
        from: &'a str,
        ts: i64,
        activity: i64,
    ) -> NewMove<'a> {
        NewMove {
            account_id,
            message_id_header: Some(header),
            from_addr: from,
            ts,
            activity_id: activity,
        }
    }

    #[test]
    fn filter_is_off_by_default_and_switches() {
        let db = Db::open_in_memory().unwrap();
        let (a, b) = two_accounts(&db);
        db.write(|c| {
            assert!(!enabled(c, a)? && !any_enabled(c)?);
            set_enabled(c, a, true)?;
            assert!(enabled(c, a)? && !enabled(c, b)? && any_enabled(c)?);
            set_enabled(c, a, false)?;
            assert!(!enabled(c, a)? && !any_enabled(c)?);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn switching_off_removes_only_that_accounts_spam_queue_rows() {
        let db = Db::open_in_memory().unwrap();
        let (a, b) = two_accounts(&db);
        db.write(|c| {
            let fa = folders::upsert(c, a, "INBOX", None)?;
            let fb = folders::upsert(c, b, "INBOX", None)?;
            let ma = add_msg(c, "ka", 1, fa, 1);
            let mb = add_msg(c, "kb", 1, fb, 1);
            for m in [ma, mb] {
                queue::enqueue(c, "message", m, queue::STAGE_SPAM)?;
                queue::enqueue(c, "message", m, queue::STAGE_TEXT)?;
            }
            set_enabled(c, a, true)?;
            set_enabled(c, b, true)?;
            set_enabled(c, a, false)?;
            let rows = |c: &Connection| -> Result<Vec<(i64, String)>> {
                Ok(
                    c.prepare("SELECT object_id, stage FROM index_queue ORDER BY id")?
                        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                        .collect::<std::result::Result<_, _>>()?,
                )
            };
            let left = rows(c)?;
            assert_eq!(left.len(), 3);
            assert!(!left.contains(&(ma, "spam".to_string())));
            assert!(left.contains(&(ma, "text".to_string())));
            assert!(left.contains(&(mb, "spam".to_string())));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_move_is_remembered_per_account() {
        let db = Db::open_in_memory().unwrap();
        let (a, b) = two_accounts(&db);
        db.write(|c| {
            assert!(!moved_before(c, a, "<1@x>")?);
            record_move(c, &mv(a, "<1@x>", "Spam@Bad.com ", 10, 5))?;
            assert!(moved_before(c, a, "<1@x>")?);
            assert!(!moved_before(c, b, "<1@x>")?);
            assert!(!moved_before(c, a, "<2@x>")?);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn taking_back_marks_the_move_and_makes_the_sender_known() {
        let db = Db::open_in_memory().unwrap();
        let (a, b) = two_accounts(&db);
        db.write(|c| {
            record_move(c, &mv(a, "<1@x>", "One@Bad.com", 10, 5))?;
            record_move(c, &mv(a, "<2@x>", "two@bad.com", 10, 6))?;
            assert!(!is_known_sender(c, a, "one@bad.com")?);
            take_back_by_activity(c, 5)?;
            assert!(is_known_sender(c, a, " ONE@bad.com")?);
            assert!(!is_known_sender(c, a, "two@bad.com")?);
            assert!(!is_known_sender(c, b, "one@bad.com")?);
            let back: Vec<i64> = c
                .prepare("SELECT activity_id FROM spam_moves WHERE taken_back = 1")?
                .query_map([], |r| r.get(0))?
                .collect::<std::result::Result<_, _>>()?;
            assert_eq!(back, vec![5]);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn an_empty_sender_is_never_learnt_or_known() {
        let db = Db::open_in_memory().unwrap();
        let (a, _) = two_accounts(&db);
        db.write(|c| {
            record_move(c, &mv(a, "<1@x>", "", 10, 5))?;
            record_move(c, &mv(a, "<2@x>", "  ", 10, 6))?;
            take_back_by_activity(c, 5)?;
            take_back_by_activity(c, 6)?;
            let learnt: i64 =
                c.query_row("SELECT COUNT(*) FROM spam_known_senders", [], |r| r.get(0))?;
            assert_eq!(learnt, 0);
            // The moves themselves are still marked as taken back.
            let back: i64 = c.query_row(
                "SELECT COUNT(*) FROM spam_moves WHERE taken_back = 1",
                [],
                |r| r.get(0),
            )?;
            assert_eq!(back, 2);
            // Even a stored empty address (from an older build) does not count.
            c.execute(
                "INSERT INTO spam_known_senders (account_id, addr) VALUES (?1, '')",
                [a],
            )?;
            assert!(!is_known_sender(c, a, "")?);
            assert!(!is_known_sender(c, a, "   ")?);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn known_senders_are_own_addresses_and_sent_recipients() {
        let db = Db::open_in_memory().unwrap();
        let (a, _) = two_accounts(&db);
        db.write(|c| {
            let sent = folders::upsert(c, a, "Sent", Some(FolderRole::Sent))?;
            let inbox = folders::upsert(c, a, "INBOX", None)?;
            add_sent(
                c,
                "s1",
                1,
                sent,
                1,
                &["Friend@Good.de"],
                &["cc@good.de"],
                "x",
                None,
            );
            add_sent(c, "i1", 1, inbox, 1, &["inboxonly@good.de"], &[], "x", None);
            assert!(is_known_sender(c, a, "me@x.de")?);
            assert!(is_known_sender(c, a, "OTHER@y.de")?);
            assert!(is_known_sender(c, a, "friend@good.de")?);
            assert!(is_known_sender(c, a, "CC@good.de")?);
            assert!(!is_known_sender(c, a, "stranger@bad.com")?);
            assert!(!is_known_sender(c, a, "inboxonly@good.de")?);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn waiting_counts_the_spam_entries_of_the_accounts_mails() {
        let db = Db::open_in_memory().unwrap();
        let (a, b) = two_accounts(&db);
        db.write(|c| {
            let inbox = folders::upsert(c, a, "INBOX", None)?;
            let archive = folders::upsert(c, a, "Archiv", None)?;
            let other = folders::upsert(c, b, "INBOX", None)?;
            assert_eq!(waiting(c, a)?, 0);
            // In two folders of the account: counted once.
            let both = add_msg(c, "k1", 1, inbox, 1);
            c.execute(
                "INSERT INTO message_locations (message_id, folder_id, uid) VALUES (?1, ?2, 9)",
                params![both, archive],
            )?;
            // Runs out of attempts below.
            let failed = add_msg(c, "k2", 1, inbox, 2);
            // Only a text stage entry: not counted.
            let text_only = add_msg(c, "k3", 1, inbox, 3);
            let elsewhere = add_msg(c, "k4", 1, other, 1);
            for m in [both, failed, elsewhere] {
                queue::enqueue(c, "message", m, STAGE_SPAM)?;
            }
            queue::enqueue(c, "message", text_only, queue::STAGE_TEXT)?;
            for _ in 0..queue::MAX_ATTEMPTS - 1 {
                queue::fail(c, "message", failed, STAGE_SPAM, "x", 1)?;
            }
            // One attempt left: still waiting.
            assert_eq!(waiting(c, a)?, 2);
            // Out of attempts: never tried again, so no longer waiting.
            queue::fail(c, "message", failed, STAGE_SPAM, "x", 1)?;
            assert_eq!(waiting(c, a)?, 1);
            assert_eq!(waiting(c, b)?, 1);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn moved_since_skips_taken_back_and_older_moves() {
        let db = Db::open_in_memory().unwrap();
        let (a, b) = two_accounts(&db);
        db.write(|c| {
            record_move(c, &mv(a, "<1@x>", "a@bad.com", 100, 1))?;
            record_move(c, &mv(a, "<2@x>", "a@bad.com", 200, 2))?;
            record_move(c, &mv(a, "<3@x>", "a@bad.com", 300, 3))?;
            record_move(c, &mv(b, "<4@x>", "a@bad.com", 50, 4))?;
            take_back_by_activity(c, 3)?;
            assert_eq!(moved_since(c, 100)?, vec![(a, 2)]);
            assert_eq!(moved_since(c, 201)?, vec![]);
            assert_eq!(moved_since(c, 0)?, vec![(a, 2), (b, 1)]);
            Ok(())
        })
        .unwrap();
    }

    fn rate(account_id: i64, n: i64) -> NewRating<'static> {
        NewRating {
            account_id,
            ts: n,
            from_addr: "a@bad.com",
            subject: Some("Hi"),
            score: Some(90),
            reason: "looks like spam",
        }
    }

    #[test]
    fn threshold_defaults_to_80_and_refuses_values_outside_50_to_100() {
        let db = Db::open_in_memory().unwrap();
        let (a, b) = two_accounts(&db);
        db.write(|c| {
            assert_eq!(threshold(c, a)?, 80);
            set_threshold(c, a, 55)?;
            assert_eq!((threshold(c, a)?, threshold(c, b)?), (55, 80));
            set_threshold(c, a, 50)?;
            set_threshold(c, a, 100)?;
            for bad in [45u8, 49, 101, 0, 255] {
                assert!(matches!(set_threshold(c, a, bad), Err(Error::Invalid(_))));
            }
            assert_eq!(threshold(c, a)?, 100);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn ratings_keep_the_newest_100_per_mailbox() {
        let db = Db::open_in_memory().unwrap();
        let (a, b) = two_accounts(&db);
        db.write(|c| {
            for n in 0..3 {
                add_rating(c, &rate(b, n))?;
            }
            for n in 0..105 {
                add_rating(c, &rate(a, n))?;
            }
            let ra = ratings(c, a)?;
            assert_eq!(ra.len(), RATINGS_KEPT as usize);
            assert_eq!(ra.first().unwrap().ts, 104);
            assert_eq!(ra.last().unwrap().ts, 5);
            assert_eq!(ratings(c, b)?.len(), 3);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_rating_can_be_marked_moved_and_keeps_an_unusable_score_empty() {
        let db = Db::open_in_memory().unwrap();
        let (a, _) = two_accounts(&db);
        db.write(|c| {
            let first = add_rating(c, &rate(a, 1))?;
            let none = add_rating(
                c,
                &NewRating {
                    account_id: a,
                    ts: 2,
                    from_addr: "x@y.de",
                    subject: None,
                    score: None,
                    reason: "",
                },
            )?;
            mark_rating_moved(c, first)?;
            let r = ratings(c, a)?;
            assert_eq!(r[0].id, none);
            assert_eq!(
                (r[0].score, r[0].subject.clone(), r[0].moved),
                (None, None, false)
            );
            assert_eq!(r[1].id, first);
            assert_eq!((r[1].score, r[1].moved), (Some(90), true));
            assert_eq!(r[1].reason, "looks like spam");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn ratings_vanish_with_the_account() {
        let db = Db::open_in_memory().unwrap();
        let (a, b) = two_accounts(&db);
        db.write(|c| {
            add_rating(c, &rate(a, 1))?;
            add_rating(c, &rate(b, 1))?;
            accounts::delete(c, a)?;
            assert!(ratings(c, a)?.is_empty());
            assert_eq!(ratings(c, b)?.len(), 1);
            Ok(())
        })
        .unwrap();
    }
}
