use super::{Store, now};
use aes_gcm::aead::{OsRng, rand_core::RngCore};
use anyhow::Result;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub(super) const SCHEMA: &str = "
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
        output_tokens INTEGER NOT NULL DEFAULT 0
    );
";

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
        owner: Option<&str>,
    ) -> Result<Option<CreatedKey>> {
        let mut bytes = [0; 32];
        OsRng
            .try_fill_bytes(&mut bytes)
            .map_err(|error| anyhow::anyhow!("generate API key: {error}"))?;
        let key = format!("inf_{}", URL_SAFE_NO_PAD.encode(bytes));
        Ok(self
            .insert_api_key(&key, name, expiry, owner)?
            .map(|id| CreatedKey { id, key }))
    }

    fn insert_api_key(
        &self,
        key: &str,
        name: &str,
        expiry: Option<i64>,
        owner: Option<&str>,
    ) -> Result<Option<Uuid>> {
        let id = Uuid::new_v4();
        let digest = Sha256::digest(key.as_bytes());
        let inserted = self.0.lock().unwrap().execute(
            "INSERT INTO api_keys(id,digest,prefix,name,created_at,expires_at,owner)
             SELECT ?1,?2,?3,?4,?5,?6,?7 WHERE ?7 IS NULL OR EXISTS(
               SELECT 1 FROM dashboard_users WHERE username=?7 AND disabled_at IS NULL)",
            params![
                id.to_string(),
                &digest[..],
                &key[..12],
                name,
                now() as i64,
                expiry,
                owner
            ],
        )?;
        Ok((inserted == 1).then_some(id))
    }

    #[cfg(test)]
    pub fn seed_api_key(&self, key: &str, expires_at: Option<i64>) -> Result<Uuid> {
        Ok(self
            .insert_api_key(key, "Fixture", expires_at, None)?
            .unwrap())
    }

    pub fn api_keys(&self, owner: Option<&str>) -> Result<Vec<ApiKey>> {
        let db = self.0.lock().unwrap();
        let mut query = db.prepare(
            "SELECT id,prefix,name,created_at,expires_at,revoked_at,last_used_at,requests,completed,failed,output_tokens,owner
             FROM api_keys WHERE (?1 IS NULL OR owner=?1) ORDER BY created_at DESC, rowid DESC",
        )?;
        let now = now() as i64;
        Ok(query
            .query_map([owner], |row| {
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
        Ok(self.0.lock().unwrap().query_row(
            "SELECT id FROM api_keys WHERE digest=? AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>?)",
            params![&digest[..], now() as i64],
            |row| row.get(0),
        ).optional()?)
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
            "UPDATE api_keys SET name=?, expires_at=? WHERE id=? AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>?) AND (?5 IS NULL OR owner=?5)",
            params![name, expiry, id.to_string(), now() as i64, owner],
        )? == 1)
    }

    pub fn revoke_api_key(&self, id: Uuid, owner: Option<&str>) -> Result<bool> {
        Ok(self.0.lock().unwrap().execute(
            "UPDATE api_keys SET revoked_at=coalesce(revoked_at, ?) WHERE id=? AND (?3 IS NULL OR owner=?3)",
            params![now() as i64, id.to_string(), owner],
        )? == 1)
    }
}
