//! MCP clients: one token per agent. Only the SHA-256 hex of a token is stored.

use rusqlite::{Connection, OptionalExtension};

use crate::util::sha256_hex;
use crate::{Error, Result};

/// A client row. There is deliberately no token field: the clear token exists
/// only as the return value of `create`.
#[derive(serde::Serialize, Clone, Debug, PartialEq)]
pub struct Client {
    pub id: i64,
    pub name: String,
    pub created_at: i64,
    pub last_used_at: Option<i64>,
    pub revoked_at: Option<i64>,
}

const NAME_MAX: usize = 60;
const TOUCH_INTERVAL_SECS: i64 = 60;

fn hash_token(token: &str) -> String {
    sha256_hex(token.as_bytes())
}

/// Unpadded base64url; 32 bytes give exactly 43 chars.
fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..=chunk.len() {
            out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

fn from_row(r: &rusqlite::Row) -> rusqlite::Result<Client> {
    Ok(Client {
        id: r.get(0)?,
        name: r.get(1)?,
        created_at: r.get(2)?,
        last_used_at: r.get(3)?,
        revoked_at: r.get(4)?,
    })
}

const COLUMNS: &str = "id, name, created_at, last_used_at, revoked_at";

/// Returns the client and the clear token (`mb_` + 43 base64url chars from 32
/// random bytes). Only the SHA-256 hex of the token is stored.
pub fn create(c: &Connection, name: &str, now: i64) -> Result<(Client, String)> {
    let name = name.trim();
    let len = name.chars().count();
    if len == 0 || len > NAME_MAX {
        return Err(Error::Invalid(format!(
            "client name must be 1 to {NAME_MAX} characters"
        )));
    }
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| Error::Internal(format!("random source: {e}")))?;
    let token = format!("mb_{}", base64url(&bytes));
    c.execute(
        "INSERT INTO mcp_clients (name, token_hash, created_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![name, hash_token(&token), now],
    )?;
    let client = Client {
        id: c.last_insert_rowid(),
        name: name.to_string(),
        created_at: now,
        last_used_at: None,
        revoked_at: None,
    };
    Ok((client, token))
}

pub fn list(c: &Connection) -> Result<Vec<Client>> {
    let mut stmt = c.prepare(&format!("SELECT {COLUMNS} FROM mcp_clients ORDER BY id"))?;
    let rows = stmt.query_map([], from_row)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// Unknown id is `NotFound`; revoking twice keeps the first timestamp.
pub fn revoke(c: &Connection, id: i64, now: i64) -> Result<()> {
    let n = c.execute(
        "UPDATE mcp_clients SET revoked_at = COALESCE(revoked_at, ?2) WHERE id = ?1",
        rusqlite::params![id, now],
    )?;
    if n == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// The non-revoked client owning the token.
pub fn authenticate(c: &Connection, token: &str) -> Result<Option<Client>> {
    Ok(c.query_row(
        &format!("SELECT {COLUMNS} FROM mcp_clients WHERE token_hash = ?1 AND revoked_at IS NULL"),
        [hash_token(token)],
        from_row,
    )
    .optional()?)
}

/// True when `touch` would record a use: `last_used_at` unset or at least 60 s old.
/// Callers skip the write (and the writer lock) otherwise.
pub fn touch_due(client: &Client, now: i64) -> bool {
    client
        .last_used_at
        .is_none_or(|t| t <= now - TOUCH_INTERVAL_SECS)
}

/// Sets `last_used_at` when it is unset or at least 60 s old.
pub fn touch(c: &Connection, id: i64, now: i64) -> Result<()> {
    c.execute(
        "UPDATE mcp_clients SET last_used_at = ?2
         WHERE id = ?1 AND (last_used_at IS NULL OR last_used_at <= ?2 - ?3)",
        rusqlite::params![id, now, TOUCH_INTERVAL_SECS],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    fn db() -> Db {
        Db::open_in_memory().unwrap()
    }

    #[test]
    fn create_returns_a_token_once_and_stores_only_its_hash() {
        let db = db();
        db.write(|tx| {
            let (client, token) = create(tx, "  Claude Desktop ", 100)?;
            assert_eq!(client.name, "Claude Desktop");
            assert_eq!(
                (client.created_at, client.last_used_at, client.revoked_at),
                (100, None, None)
            );
            assert!(token.starts_with("mb_"));
            assert_eq!(token.len(), 46);
            assert!(token[3..]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'));
            let row: (String, String) = tx.query_row(
                "SELECT name, token_hash FROM mcp_clients WHERE id = ?1",
                [client.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            assert!(!row.0.contains(&token) && !row.1.contains(&token));
            assert_eq!(row.1.len(), 64);
            let (_, other) = create(tx, "b", 100)?;
            assert_ne!(token, other);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn authenticate_accepts_the_token_and_rejects_others() {
        let db = db();
        db.write(|tx| {
            let (client, token) = create(tx, "a", 1)?;
            assert_eq!(authenticate(tx, &token)?, Some(client));
            assert_eq!(authenticate(tx, "mb_wrong")?, None);
            assert_eq!(authenticate(tx, "")?, None);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn revoked_client_is_rejected() {
        let db = db();
        db.write(|tx| {
            let (client, token) = create(tx, "a", 1)?;
            revoke(tx, client.id, 5)?;
            assert_eq!(authenticate(tx, &token)?, None);
            let listed = list(tx)?;
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].revoked_at, Some(5));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn revoke_unknown_is_not_found() {
        let db = db();
        let err = db.write(|tx| revoke(tx, 42, 1)).unwrap_err();
        assert!(matches!(err, Error::NotFound));
    }

    #[test]
    fn empty_or_too_long_name_is_invalid() {
        let db = db();
        db.write(|tx| {
            for name in ["", "   ", &"x".repeat(61)] {
                assert!(matches!(create(tx, name, 1), Err(Error::Invalid(_))));
            }
            assert!(create(tx, &"x".repeat(60), 1).is_ok());
            assert!(create(tx, &"ä".repeat(60), 1).is_ok());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn touch_updates_at_most_once_per_minute() {
        let db = db();
        db.write(|tx| {
            let (client, _) = create(tx, "a", 1)?;
            let last = |tx: &Connection| list(tx).unwrap()[0].last_used_at;
            touch(tx, client.id, 1000)?;
            assert_eq!(last(tx), Some(1000));
            touch(tx, client.id, 1030)?;
            assert_eq!(last(tx), Some(1000));
            touch(tx, client.id, 1060)?;
            assert_eq!(last(tx), Some(1060));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn client_debug_output_has_no_token() {
        let db = db();
        db.write(|tx| {
            let (client, token) = create(tx, "a", 1)?;
            let dbg = format!("{client:?}");
            assert!(!dbg.contains(&token[3..]));
            assert!(!dbg.to_lowercase().contains("token"));
            let json = serde_json::to_string(&client).unwrap();
            assert!(!json.contains("token") && !json.contains(&token[3..]));
            Ok(())
        })
        .unwrap();
    }
}
