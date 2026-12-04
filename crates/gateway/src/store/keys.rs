use super::{Store, now};
use aes_gcm::aead::{OsRng, rand_core::RngCore};
use anyhow::Result;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

const CODEX_LIFETIME: i64 = 30 * 24 * 60 * 60;
const INACTIVE_AT: &str = "(coalesce(last_used_at, created_at) + 86400)";
const REVOKE: &str = "UPDATE api_keys SET revoked_at=coalesce(revoked_at, ?1)
                       WHERE id=?2 AND (?3 IS NULL OR owner=?3)";
pub(super) const ACTIVE: &str = "revoked_at IS NULL
    AND (expires_at IS NULL OR expires_at>?1)
    AND (revoke_on_inactive=0 OR coalesce(last_used_at, created_at) + 86400>?1)";

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS api_keys (
        id TEXT PRIMARY KEY,
        digest BLOB NOT NULL UNIQUE,
        prefix TEXT NOT NULL,
        name TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        expires_at INTEGER,
        revoked_at INTEGER,
        last_used_at INTEGER,
        requests INTEGER NOT NULL DEFAULT 0,
        completed INTEGER NOT NULL DEFAULT 0,
        failed INTEGER NOT NULL DEFAULT 0,
        output_tokens INTEGER NOT NULL DEFAULT 0,
        revoke_on_inactive INTEGER NOT NULL DEFAULT 0,
        kind TEXT NOT NULL DEFAULT 'standard' CHECK(kind IN ('standard','codex'))
    );
";

pub(super) fn upgrade(db: &Connection) -> Result<()> {
    db.execute_batch(SCHEMA)?;
    for (name, definition) in [
        ("owner", "TEXT REFERENCES dashboard_users(username)"),
        ("revoke_on_inactive", "INTEGER NOT NULL DEFAULT 0"),
        (
            "kind",
            "TEXT NOT NULL DEFAULT 'standard' CHECK(kind IN ('standard','codex'))",
        ),
    ] {
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('api_keys') WHERE name=?1)",
            [name],
            |row| row.get(0),
        )?;
        if !exists {
            db.execute(
                &format!("ALTER TABLE api_keys ADD COLUMN {name} {definition}"),
                [],
            )?;
        }
    }
    db.execute(
        "CREATE INDEX IF NOT EXISTS api_keys_owner ON api_keys(owner)",
        [],
    )?;
    Ok(())
}

pub(super) fn revoke_inactive(db: &Connection, now: i64) -> Result<()> {
    db.execute(
        &format!(
            "UPDATE api_keys SET revoked_at={INACTIVE_AT}
         WHERE revoke_on_inactive=1 AND revoked_at IS NULL AND {INACTIVE_AT}<=?1
           AND (expires_at IS NULL OR {INACTIVE_AT}<expires_at)"
        ),
        [now],
    )?;
    Ok(())
}

enum KeyLifetime {
    Standard {
        expiry: Option<i64>,
        revoke_on_inactive: bool,
    },
    Codex,
}

#[derive(Serialize)]
pub struct ApiKey {
    id: String,
    prefix: String,
    name: String,
    owner: Option<String>,
    created_at: i64,
    expires_at: Option<i64>,
    revoked_at: Option<i64>,
    last_used_at: Option<i64>,
    revoke_on_inactive: bool,
    kind: String,
    status: &'static str,
    requests: i64,
    completed: i64,
    failed: i64,
    output_tokens: i64,
}

#[derive(Serialize)]
pub struct CreatedKey {
    pub id: Uuid,
    pub key: String,
}

impl Store {
    pub fn create_api_key(
        &self,
        name: &str,
        expiry: Option<i64>,
        revoke_on_inactive: bool,
        owner: Option<&str>,
    ) -> Result<Option<CreatedKey>> {
        self.generate_api_key(
            name,
            KeyLifetime::Standard {
                expiry,
                revoke_on_inactive,
            },
            owner,
        )
    }

    pub fn create_quick_start_key(
        &self,
        name: &str,
        owner: Option<&str>,
    ) -> Result<Option<CreatedKey>> {
        self.generate_api_key(name, KeyLifetime::Codex, owner)
    }

    fn generate_api_key(
        &self,
        name: &str,
        lifetime: KeyLifetime,
        owner: Option<&str>,
    ) -> Result<Option<CreatedKey>> {
        let mut bytes = [0; 32];
        OsRng
            .try_fill_bytes(&mut bytes)
            .map_err(|error| anyhow::anyhow!("generate API key: {error}"))?;
        let key = format!("inf_{}", URL_SAFE_NO_PAD.encode(bytes));
        Ok(self
            .insert_api_key(&key, name, lifetime, owner)?
            .map(|id| CreatedKey { id, key }))
    }

    fn insert_api_key(
        &self,
        key: &str,
        name: &str,
        lifetime: KeyLifetime,
        owner: Option<&str>,
    ) -> Result<Option<Uuid>> {
        let now = now() as i64;
        let (expiry, revoke_on_inactive, kind) = match lifetime {
            KeyLifetime::Standard {
                expiry,
                revoke_on_inactive,
            } => (expiry, revoke_on_inactive, "standard"),
            KeyLifetime::Codex => (Some(now + CODEX_LIFETIME), true, "codex"),
        };
        let id = Uuid::new_v4();
        let digest = Sha256::digest(key.as_bytes());
        let inserted = self.0.lock().unwrap().execute(
            "INSERT INTO api_keys(id,digest,prefix,name,created_at,expires_at,owner,revoke_on_inactive,kind)
             SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9 WHERE ?7 IS NULL OR EXISTS(
               SELECT 1 FROM dashboard_users WHERE username=?7 AND disabled_at IS NULL)",
            params![
                id.to_string(),
                &digest[..],
                &key[..12],
                name,
                now,
                expiry,
                owner,
                revoke_on_inactive,
                kind
            ],
        )?;
        Ok((inserted == 1).then_some(id))
    }

    #[cfg(test)]
    pub fn seed_api_key(&self, key: &str, expires_at: Option<i64>) -> Result<Uuid> {
        Ok(self
            .insert_api_key(
                key,
                "Fixture",
                KeyLifetime::Standard {
                    expiry: expires_at,
                    revoke_on_inactive: false,
                },
                None,
            )?
            .unwrap())
    }

    pub fn api_keys(&self, owner: Option<&str>) -> Result<Vec<ApiKey>> {
        let db = self.0.lock().unwrap();
        let now = now() as i64;
        let mut query = db.prepare(&format!(
            "SELECT id,prefix,name,created_at,expires_at,
             coalesce(revoked_at, CASE WHEN revoke_on_inactive=1 AND {INACTIVE_AT}<=?2
               AND (expires_at IS NULL OR {INACTIVE_AT}<expires_at) THEN {INACTIVE_AT} END),
             last_used_at,requests,completed,failed,output_tokens,owner,revoke_on_inactive,kind
             FROM api_keys WHERE (?1 IS NULL OR owner=?1) ORDER BY created_at DESC, rowid DESC",
        ))?;
        Ok(query
            .query_map(params![owner, now], |row| {
                let expires_at: Option<i64> = row.get(4)?;
                let revoked_at: Option<i64> = row.get(5)?;
                let status = if revoked_at.is_some() {
                    "revoked"
                } else if expires_at.is_some_and(|value| value <= now) {
                    "expired"
                } else {
                    "active"
                };
                Ok(ApiKey {
                    id: row.get(0)?,
                    prefix: row.get(1)?,
                    name: row.get(2)?,
                    owner: row.get(11)?,
                    created_at: row.get(3)?,
                    expires_at,
                    revoked_at,
                    last_used_at: row.get(6)?,
                    status,
                    revoke_on_inactive: row.get(12)?,
                    kind: row.get(13)?,
                    requests: row.get(7)?,
                    completed: row.get(8)?,
                    failed: row.get(9)?,
                    output_tokens: row.get(10)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn authenticate_api_key(&self, key: &str) -> Result<Option<String>> {
        let Some(secret) = key.strip_prefix("inf_") else {
            return Ok(None);
        };
        if secret.len() != 43
            || !secret
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
        {
            return Ok(None);
        }
        let digest = Sha256::digest(key.as_bytes());
        Ok(self
            .0
            .lock()
            .unwrap()
            .query_row(
                &format!("SELECT id FROM api_keys WHERE digest=?2 AND {ACTIVE}"),
                params![now() as i64, &digest[..]],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn key_owner(&self, id: Uuid, scope: Option<&str>) -> Result<Option<Option<String>>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .query_row(
                "SELECT owner FROM api_keys WHERE id=? AND (?2 IS NULL OR owner=?2)",
                params![id.to_string(), scope],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn edit_api_key(
        &self,
        id: Uuid,
        name: &str,
        expiry: Option<i64>,
        owner: Option<&str>,
    ) -> Result<bool> {
        Ok(self.0.lock().unwrap().execute(
            &format!(
                "UPDATE api_keys SET name=?2, expires_at=?3
                      WHERE id=?4 AND {ACTIVE} AND kind='standard' AND (?5 IS NULL OR owner=?5)"
            ),
            params![now() as i64, name, expiry, id.to_string(), owner],
        )? == 1)
    }

    pub fn revoke_api_key(&self, id: Uuid, owner: Option<&str>) -> Result<bool> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .execute(REVOKE, params![now() as i64, id.to_string(), owner])?
            == 1)
    }

    pub fn revoke_api_keys(&self, ids: &[Uuid], owner: Option<&str>) -> Result<bool> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let revoked_at = now() as i64;
        {
            let mut revoke = tx.prepare(REVOKE)?;
            for id in ids {
                if revoke.execute(params![revoked_at, id.to_string(), owner])? != 1 {
                    return Ok(false);
                }
            }
        }
        tx.commit()?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::TestDir;

    #[test]
    fn codex_and_opted_in_keys_revoke_after_inactivity() {
        let dir = TestDir::new();
        let db_path = dir.0.join("keys.sqlite");
        let store = Store::open(&db_path).unwrap();
        let create = |name, expiry, inactive| {
            store
                .create_api_key(name, expiry, inactive, None)
                .unwrap()
                .unwrap()
        };
        let quick = store
            .create_quick_start_key("Codex quick start", None)
            .unwrap()
            .unwrap();
        let idle = create("Idle", None, true);
        let used = create("Used", None, true);
        let standard = create("Standard", None, false);
        let at = now() as i64;
        let expired = create("Expired first", Some(at - 60), true);
        {
            let db = store.0.lock().unwrap();
            let (created, expires): (i64, i64) = db
                .query_row(
                    "SELECT created_at,expires_at FROM api_keys WHERE id=?",
                    [quick.id.to_string()],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(expires - created, CODEX_LIFETIME);
            for id in [quick.id, idle.id, used.id, standard.id] {
                db.execute(
                    "UPDATE api_keys SET created_at=?1 WHERE id=?2",
                    params![at - 86400, id.to_string()],
                )
                .unwrap();
            }
            db.execute(
                "UPDATE api_keys SET last_used_at=?1 WHERE id=?2",
                params![at - 120, used.id.to_string()],
            )
            .unwrap();
        }
        let auth = |key: &CreatedKey| store.authenticate_api_key(&key.key).unwrap();
        assert_eq!(auth(&quick), None);
        assert_eq!(auth(&idle), None);
        assert_eq!(auth(&expired), None);
        assert!(auth(&standard).is_some());
        assert!(
            store
                .admit_request(Uuid::new_v4(), &auth(&used).unwrap(), None)
                .unwrap()
        );
        assert!(
            !store
                .admit_request(Uuid::new_v4(), &quick.id.to_string(), None)
                .unwrap()
        );
        assert!(
            !store
                .edit_api_key(idle.id, "Reactivate", None, None)
                .unwrap()
        );
        let keys = store.api_keys(None).unwrap();
        let get = |key: &CreatedKey| {
            keys.iter()
                .find(|row| row.id == key.id.to_string())
                .unwrap()
        };
        assert_eq!(
            (get(&quick).kind.as_str(), get(&quick).status),
            ("codex", "revoked")
        );
        assert_eq!(
            (get(&idle).status, get(&idle).revoked_at),
            ("revoked", Some(at))
        );
        assert_eq!(get(&expired).status, "expired");
        assert!(get(&used).last_used_at.unwrap() >= at);
        store.expire().unwrap();
        drop(store);
        let store = Store::open(&db_path).unwrap();
        let revocations = store
            .0
            .lock()
            .unwrap()
            .query_row(
                "SELECT count(*) FROM api_keys WHERE revoked_at=?1",
                [at],
                |row| row.get::<_, i64>(0),
            )
            .unwrap();
        assert_eq!(revocations, 2);
    }

    #[test]
    fn codex_key_policy_cannot_be_edited_and_absolute_expiry_wins() {
        let dir = TestDir::new();
        let store = Store::open(&dir.0.join("keys.sqlite")).unwrap();
        let quick = store
            .create_quick_start_key("Codex quick start", None)
            .unwrap()
            .unwrap();
        assert!(!store.edit_api_key(quick.id, "Extend", None, None).unwrap());
        assert!(
            store
                .admit_request(Uuid::new_v4(), &quick.id.to_string(), None)
                .unwrap()
        );
        let at = now() as i64;
        store
            .0
            .lock()
            .unwrap()
            .execute(
                "UPDATE api_keys SET expires_at=?1 WHERE id=?2",
                params![at, quick.id.to_string()],
            )
            .unwrap();
        assert!(store.authenticate_api_key(&quick.key).unwrap().is_none());
        assert!(
            !store
                .admit_request(Uuid::new_v4(), &quick.id.to_string(), None)
                .unwrap()
        );
        assert_eq!(store.api_keys(None).unwrap()[0].status, "expired");
    }
}
