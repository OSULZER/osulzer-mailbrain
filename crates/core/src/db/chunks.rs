//! Text chunks per message and per attachment (the FTS index follows by trigger) and vector tombstones.

use rusqlite::{params, Connection};

use crate::Result;

#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    pub id: i64,
    pub message_id: i64,
    /// `None` for body chunks.
    pub attachment_id: Option<i64>,
    pub seq: i64,
    pub context: String,
    pub text: String,
}

/// Replaces all body chunks of the message (attachment chunks stay) with `texts` (`seq` 0..n, same `context`).
/// Deleting the old rows leaves vector tombstones by trigger.
pub fn replace_for_message(
    c: &Connection,
    message_id: i64,
    context: &str,
    texts: &[String],
) -> Result<()> {
    c.execute(
        "DELETE FROM chunks WHERE message_id = ?1 AND attachment_id IS NULL",
        [message_id],
    )?;
    let mut stmt =
        c.prepare("INSERT INTO chunks (message_id, seq, context, text) VALUES (?1, ?2, ?3, ?4)")?;
    for (seq, text) in texts.iter().enumerate() {
        stmt.execute(params![message_id, seq as i64, context, text])?;
    }
    Ok(())
}

fn read_chunk(r: &rusqlite::Row<'_>) -> rusqlite::Result<Chunk> {
    Ok(Chunk {
        id: r.get(0)?,
        message_id: r.get(1)?,
        attachment_id: r.get(2)?,
        seq: r.get(3)?,
        context: r.get(4)?,
        text: r.get(5)?,
    })
}

/// Body chunks of the message (not those of its attachments).
pub fn for_message(c: &Connection, message_id: i64) -> Result<Vec<Chunk>> {
    let mut stmt = c.prepare(
        "SELECT id, message_id, attachment_id, seq, context, text FROM chunks
         WHERE message_id = ?1 AND attachment_id IS NULL ORDER BY seq",
    )?;
    let rows = stmt
        .query_map([message_id], read_chunk)?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows)
}

/// Replaces all chunks of the attachment with `texts` (`seq` 0..n, same `context`).
pub fn replace_for_attachment(
    c: &Connection,
    attachment_id: i64,
    message_id: i64,
    context: &str,
    texts: &[String],
) -> Result<()> {
    c.execute(
        "DELETE FROM chunks WHERE attachment_id = ?1",
        [attachment_id],
    )?;
    let mut stmt = c.prepare(
        "INSERT INTO chunks (message_id, attachment_id, seq, context, text)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    for (seq, text) in texts.iter().enumerate() {
        stmt.execute(params![
            message_id,
            attachment_id,
            seq as i64,
            context,
            text
        ])?;
    }
    Ok(())
}

pub fn for_attachment(c: &Connection, attachment_id: i64) -> Result<Vec<Chunk>> {
    let mut stmt = c.prepare(
        "SELECT id, message_id, attachment_id, seq, context, text FROM chunks
         WHERE attachment_id = ?1 ORDER BY seq",
    )?;
    let rows = stmt
        .query_map([attachment_id], read_chunk)?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows)
}

/// Up to `limit` chunk ids whose vectors still have to be deleted (not removed here).
pub fn take_tombstones(c: &Connection, limit: u32) -> Result<Vec<i64>> {
    let mut stmt =
        c.prepare("SELECT chunk_id FROM vector_tombstones ORDER BY chunk_id LIMIT ?1")?;
    let ids = stmt
        .query_map([limit], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(ids)
}

pub fn clear_tombstones(c: &Connection, ids: &[i64]) -> Result<()> {
    let mut stmt = c.prepare("DELETE FROM vector_tombstones WHERE chunk_id = ?1")?;
    for id in ids {
        stmt.execute([id])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::{add_msg, new_account};
    use crate::db::{accounts, folders};
    use crate::Db;

    fn setup() -> (Db, i64) {
        let db = Db::open_in_memory().unwrap();
        let m = db
            .write(|c| {
                let a = accounts::insert(c, &new_account("a@x.de"), 1)?;
                let f = folders::upsert(c, a, "INBOX", None)?;
                Ok(add_msg(c, "k", 1, f, 1))
            })
            .unwrap();
        (db, m)
    }

    fn texts(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn replace_writes_sequence_and_tombstones_old_ids() {
        let (db, m) = setup();
        db.write(|c| replace_for_message(c, m, "Betreff: A", &texts(&["eins", "zwei"])))
            .unwrap();
        let first = db.read(|c| for_message(c, m)).unwrap();
        assert_eq!(
            first
                .iter()
                .map(|c| (c.seq, c.context.as_str(), c.text.as_str()))
                .collect::<Vec<_>>(),
            vec![(0, "Betreff: A", "eins"), (1, "Betreff: A", "zwei")]
        );
        assert!(first.iter().all(|c| c.message_id == m));
        assert!(db.read(|c| take_tombstones(c, 10)).unwrap().is_empty());

        db.write(|c| replace_for_message(c, m, "Betreff: B", &texts(&["drei"])))
            .unwrap();
        let second = db.read(|c| for_message(c, m)).unwrap();
        assert_eq!(second.len(), 1);
        assert_eq!((second[0].seq, second[0].text.as_str()), (0, "drei"));
        assert!(second[0].id > first[1].id);
        let mut tombs = db.read(|c| take_tombstones(c, 10)).unwrap();
        tombs.sort();
        assert_eq!(tombs, vec![first[0].id, first[1].id]);
    }

    #[test]
    fn tombstones_are_taken_in_batches_and_cleared() {
        let (db, m) = setup();
        db.write(|c| {
            replace_for_message(c, m, "c", &texts(&["a", "b", "c"]))?;
            replace_for_message(c, m, "c", &[])
        })
        .unwrap();
        let batch = db.read(|c| take_tombstones(c, 2)).unwrap();
        assert_eq!(batch.len(), 2);
        // taking does not remove
        assert_eq!(db.read(|c| take_tombstones(c, 2)).unwrap(), batch);
        db.write(|c| clear_tombstones(c, &batch)).unwrap();
        let rest = db.read(|c| take_tombstones(c, 2)).unwrap();
        assert_eq!(rest.len(), 1);
        assert!(!batch.contains(&rest[0]));
        db.write(|c| clear_tombstones(c, &rest)).unwrap();
        assert!(db.read(|c| take_tombstones(c, 2)).unwrap().is_empty());
    }
}
