use super::{Store, now};
use anyhow::Result;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::Serialize;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS dashboard_users (
        username TEXT PRIMARY KEY, password_hash TEXT NOT NULL,
        created_at INTEGER NOT NULL, disabled_at INTEGER
    );
    CREATE TABLE IF NOT EXISTS dashboard_invites (
        digest BLOB PRIMARY KEY, id TEXT NOT NULL UNIQUE,
        created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
        redeemed_by TEXT REFERENCES dashboard_users(username), revoked_at INTEGER
    );
";

#[derive(Serialize)]
pub(crate) struct Account {
    username: String,
    created_at: i64,
    disabled_at: Option<i64>,
}

#[derive(Serialize)]
pub(crate) struct Invite {
    id: String,
    created_at: i64,
    expires_at: i64,
    redeemed_by: Option<String>,
    revoked_at: Option<i64>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Redemption {
    Created,
    Unavailable,
    UsernameTaken,
}

impl Store {
    pub fn account_hash(&self, username: &str) -> Result<Option<String>> {
        Ok(self.0.lock().unwrap().query_row(
            "SELECT password_hash FROM dashboard_users WHERE username=? AND disabled_at IS NULL",
            [username], |row| row.get(0),
        ).optional()?)
    }

    pub fn account_enabled(&self, username: &str) -> Result<bool> {
        Ok(self.0.lock().unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM dashboard_users WHERE username=? AND disabled_at IS NULL)",
            [username],
            |row| row.get(0),
        )?)
    }

    pub fn accounts(&self) -> Result<Vec<Account>> {
        let db = self.0.lock().unwrap();
        let mut query = db.prepare(
            "SELECT username,created_at,disabled_at FROM dashboard_users ORDER BY username",
        )?;
        Ok(query
            .query_map([], |row| {
                Ok(Account {
                    username: row.get(0)?,
                    created_at: row.get(1)?,
                    disabled_at: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn invites(&self) -> Result<Vec<Invite>> {
        let db = self.0.lock().unwrap();
        let mut query = db.prepare(
            "SELECT id,created_at,expires_at,redeemed_by,revoked_at FROM dashboard_invites
             ORDER BY created_at DESC, rowid DESC",
        )?;
        Ok(query
            .query_map([], |row| {
                Ok(Invite {
                    id: row.get(0)?,
                    created_at: row.get(1)?,
                    expires_at: row.get(2)?,
                    redeemed_by: row.get(3)?,
                    revoked_at: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn create_invite(&self, digest: &[u8], id: &str, expires_at: i64) -> Result<()> {
        self.0.lock().unwrap().execute(
            "INSERT INTO dashboard_invites(digest,id,created_at,expires_at) VALUES (?,?,?,?)",
            params![digest, id, now() as i64, expires_at],
        )?;
        Ok(())
    }

    pub fn revoke_invite(&self, id: &str) -> Result<bool> {
        Ok(self.0.lock().unwrap().execute(
            "UPDATE dashboard_invites SET revoked_at=coalesce(revoked_at,?) WHERE id=? AND redeemed_by IS NULL",
            params![now() as i64,id],
        )? == 1)
    }

    pub fn redeem_invite(&self, digest: &[u8], username: &str, hash: &str) -> Result<Redemption> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now() as i64;
        let available: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM dashboard_invites WHERE digest=? AND expires_at>?
             AND redeemed_by IS NULL AND revoked_at IS NULL)",
            params![digest, now],
            |row| row.get(0),
        )?;
        if !available {
            return Ok(Redemption::Unavailable);
        }
        let created = tx.execute(
            "INSERT INTO dashboard_users(username,password_hash,created_at) VALUES (?,?,?)
             ON CONFLICT(username) DO NOTHING",
            params![username, hash, now],
        )?;
        if created == 0 {
            return Ok(Redemption::UsernameTaken);
        }
        tx.execute(
            "UPDATE dashboard_invites SET redeemed_by=? WHERE digest=?",
            params![username, digest],
        )?;
        tx.commit()?;
        Ok(Redemption::Created)
    }

    pub fn disable_account(&self, username: &str) -> Result<bool> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now() as i64;
        let found = tx.execute(
            "UPDATE dashboard_users SET disabled_at=coalesce(disabled_at,?) WHERE username=?",
            params![now, username],
        )? == 1;
        if found {
            tx.execute(
                "UPDATE api_keys SET revoked_at=coalesce(revoked_at,?) WHERE owner=?",
                params![now, username],
            )?;
        }
        tx.commit()?;
        Ok(found)
    }
}
