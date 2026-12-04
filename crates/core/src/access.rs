//! What an agent may reach: its grants per mailbox.

use std::collections::BTreeMap;

use rusqlite::Connection;

use crate::db::access;
use crate::Result;

/// The mailboxes and levels a caller may use. Level 0 (no row) means the mailbox does not exist
/// for the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Grants {
    /// The app itself: every mailbox at full level.
    Unrestricted,
    /// An agent: only the mailboxes it was granted.
    Client {
        client_id: i64,
        levels: BTreeMap<i64, u8>,
    },
}

impl Grants {
    /// The client's grants; a revoked or unknown client gets none.
    pub fn load(c: &Connection, client_id: i64) -> Result<Grants> {
        let live: bool = c.query_row(
            "SELECT EXISTS (SELECT 1 FROM mcp_clients WHERE id = ?1 AND revoked_at IS NULL)",
            [client_id],
            |r| r.get(0),
        )?;
        let levels = if live {
            access::for_client(c, client_id)?
        } else {
            BTreeMap::new()
        };
        Ok(Grants::Client { client_id, levels })
    }

    /// No mailbox at all (a call without an authenticated client).
    pub fn none() -> Grants {
        Grants::Client {
            client_id: 0,
            levels: BTreeMap::new(),
        }
    }

    /// 0 = no access, 1 read, 2 drafts, 3 full.
    pub fn level(&self, account_id: i64) -> u8 {
        match self {
            Grants::Unrestricted => 3,
            Grants::Client { levels, .. } => levels.get(&account_id).copied().unwrap_or(0),
        }
    }

    pub fn sees(&self, account_id: i64) -> bool {
        self.level(account_id) >= 1
    }

    /// The granted account ids; `None` means all mailboxes.
    pub fn account_ids(&self) -> Option<Vec<i64>> {
        match self {
            Grants::Unrestricted => None,
            Grants::Client { levels, .. } => Some(levels.keys().copied().collect()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testutil::new_account;
    use crate::db::{accounts, clients, Db};

    #[test]
    fn unrestricted_sees_everything_at_three() {
        let g = Grants::Unrestricted;
        assert_eq!((g.level(1), g.level(999)), (3, 3));
        assert!(g.sees(42));
        assert_eq!(g.account_ids(), None);
    }

    #[test]
    fn client_without_rows_sees_nothing() {
        let db = Db::open_in_memory().unwrap();
        let acc = db
            .read(|c| accounts::insert(c, &new_account("a@example.com"), 1))
            .unwrap();
        let (cl, _) = db.read(|c| clients::create(c, "A", 1)).unwrap();
        let g = db.read(|c| Grants::load(c, cl.id)).unwrap();
        assert_eq!(g.level(acc), 0);
        assert!(!g.sees(acc));
        assert_eq!(g.account_ids(), Some(vec![]));
        db.read(|c| access::set(c, cl.id, acc, 2)).unwrap();
        let g = db.read(|c| Grants::load(c, cl.id)).unwrap();
        assert_eq!((g.level(acc), g.sees(acc)), (2, true));
        assert_eq!(g.account_ids(), Some(vec![acc]));
    }

    #[test]
    fn a_revoked_client_has_no_levels() {
        let db = Db::open_in_memory().unwrap();
        let acc = db
            .read(|c| accounts::insert(c, &new_account("a@example.com"), 1))
            .unwrap();
        let (cl, _) = db.read(|c| clients::create(c, "A", 1)).unwrap();
        db.read(|c| access::set(c, cl.id, acc, 3)).unwrap();
        db.read(|c| clients::revoke(c, cl.id, 2)).unwrap();
        let g = db.read(|c| Grants::load(c, cl.id)).unwrap();
        assert_eq!(g.account_ids(), Some(vec![]));
        assert_eq!(Grants::none().account_ids(), Some(vec![]));
    }
}
