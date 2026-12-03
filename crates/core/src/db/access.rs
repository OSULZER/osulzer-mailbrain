//! Permission level per agent (MCP client) and mailbox. No row = no access.

use std::collections::BTreeMap;

use rusqlite::{params, Connection};

use crate::{Error, Result};

/// Level 0 removes the grant, 1 to 3 set it. Unknown client or account is `NotFound`.
pub fn set(c: &Connection, client_id: i64, account_id: i64, level: u8) -> Result<()> {
    if level > 3 {
        return Err(Error::Invalid(format!("permission level: {level}")));
    }
    let exists = |table: &str, id: i64| -> Result<bool> {
        Ok(c.query_row(
            &format!("SELECT EXISTS (SELECT 1 FROM {table} WHERE id = ?1)"),
            [id],
            |r| r.get(0),
        )?)
    };
    if !exists("mcp_clients", client_id)? || !exists("accounts", account_id)? {
        return Err(Error::NotFound);
    }
    if level == 0 {
        c.execute(
            "DELETE FROM client_account_access WHERE client_id = ?1 AND account_id = ?2",
            params![client_id, account_id],
        )?;
    } else {
        c.execute(
            "INSERT INTO client_account_access (client_id, account_id, level) VALUES (?1, ?2, ?3)
             ON CONFLICT (client_id, account_id) DO UPDATE SET level = excluded.level",
            params![client_id, account_id, level],
        )?;
    }
    Ok(())
}

/// The client's grants, account id to level.
pub fn for_client(c: &Connection, client_id: i64) -> Result<BTreeMap<i64, u8>> {
    let mut stmt =
        c.prepare("SELECT account_id, level FROM client_account_access WHERE client_id = ?1")?;
    let rows = stmt.query_map([client_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

/// `(client_id, level)` of every non-revoked client with a grant on the account.
pub fn for_account(c: &Connection, account_id: i64) -> Result<Vec<(i64, u8)>> {
    let mut stmt = c.prepare(
        "SELECT a.client_id, a.level FROM client_account_access a
         JOIN mcp_clients m ON m.id = a.client_id
         WHERE a.account_id = ?1 AND m.revoked_at IS NULL ORDER BY a.client_id",
    )?;
    let rows = stmt.query_map([account_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::new_account;
    use crate::db::{accounts, clients, Db};

    fn setup() -> (Db, i64, i64) {
        let db = Db::open_in_memory().unwrap();
        let acc = db
            .read(|c| accounts::insert(c, &new_account("a@example.com"), 1))
            .unwrap();
        let (cl, _) = db.read(|c| clients::create(c, "A", 1)).unwrap();
        (db, cl.id, acc)
    }

    #[test]
    fn set_zero_removes_and_three_upserts() {
        let (db, cl, acc) = setup();
        db.read(|c| set(c, cl, acc, 1)).unwrap();
        db.read(|c| set(c, cl, acc, 3)).unwrap();
        assert_eq!(
            db.read(|c| for_client(c, cl)).unwrap(),
            BTreeMap::from([(acc, 3)])
        );
        assert_eq!(db.read(|c| for_account(c, acc)).unwrap(), vec![(cl, 3)]);
        db.read(|c| set(c, cl, acc, 0)).unwrap();
        assert!(db.read(|c| for_client(c, cl)).unwrap().is_empty());
        db.read(|c| set(c, cl, acc, 0)).unwrap();
    }

    #[test]
    fn level_four_is_invalid() {
        let (db, cl, acc) = setup();
        let r = db.read(|c| set(c, cl, acc, 4));
        assert!(matches!(r, Err(Error::Invalid(_))));
        assert!(db.read(|c| for_client(c, cl)).unwrap().is_empty());
    }

    #[test]
    fn unknown_account_is_not_found() {
        let (db, cl, acc) = setup();
        assert!(matches!(
            db.read(|c| set(c, cl, 999, 1)),
            Err(Error::NotFound)
        ));
        assert!(matches!(
            db.read(|c| set(c, 999, acc, 1)),
            Err(Error::NotFound)
        ));
    }

    #[test]
    fn grants_follow_the_client_id_not_the_name() {
        let (db, cl, acc) = setup();
        db.read(|c| set(c, cl, acc, 2)).unwrap();
        db.read(|c| clients::revoke(c, cl, 5)).unwrap();
        assert!(db.read(|c| for_account(c, acc)).unwrap().is_empty());
        let (again, _) = db.read(|c| clients::create(c, "A", 6)).unwrap();
        assert_ne!(again.id, cl);
        assert!(db.read(|c| for_client(c, again.id)).unwrap().is_empty());
    }

    #[test]
    fn deleting_an_account_removes_its_grants() {
        let (db, cl, acc) = setup();
        db.read(|c| set(c, cl, acc, 2)).unwrap();
        db.read(|c| Ok(c.execute("DELETE FROM accounts WHERE id = ?1", [acc])?))
            .unwrap();
        assert!(db.read(|c| for_client(c, cl)).unwrap().is_empty());
        let acc2 = db
            .read(|c| accounts::insert(c, &new_account("b@example.com"), 2))
            .unwrap();
        assert!(!db.read(|c| for_client(c, cl)).unwrap().contains_key(&acc2));
    }
}
