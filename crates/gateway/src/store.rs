pub(crate) mod accounts;
pub(crate) mod benchmarks;
mod checkpoints;
pub(crate) mod costs;
mod keys;
pub(crate) mod readiness;
pub(crate) mod timelines;
mod workers;
pub use workers::{WorkerDetail, WorkerPage, WorkerRecord};

use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, OsRng, rand_core::RngCore},
};
use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    path::Path,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub struct Store(Mutex<Connection>);

#[derive(Serialize)]
pub struct RequestTiming {
    id: String,
    api_key_name: Option<String>,
    started: i64,
    first_output_ms: Option<i64>,
    recovery_ms: Option<i64>,
    recoveries: u32,
    outcome: Option<String>,
    timing: Option<crate::request_timing::RequestTiming>,
}

#[derive(Serialize)]
pub struct RequestPage {
    pub requests: Vec<RequestTiming>,
    pub page: u32,
    pub total: u32,
    pub snapshot: i64,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let mut db = Connection::open(path)?;
        db.execute_batch(
            "
            PRAGMA journal_mode=WAL;
            PRAGMA synchronous=FULL;
            PRAGMA secure_delete=ON;
            CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS request_timings(
              id TEXT PRIMARY KEY, started INTEGER NOT NULL, first_output_ms INTEGER,
              recovery_ms INTEGER, recoveries INTEGER NOT NULL DEFAULT 0, outcome TEXT
            );
            CREATE INDEX IF NOT EXISTS request_timings_started ON request_timings(started DESC);
        ",
        )?;
        db.execute_batch(workers::SCHEMA)?;
        db.execute_batch(benchmarks::SCHEMA)?;
        let upgrade = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        upgrade.execute_batch(accounts::SCHEMA)?;
        upgrade.execute_batch(keys::SCHEMA)?;
        let key_owner: bool = upgrade.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('api_keys') WHERE name='owner')",
            [],
            |row| row.get(0),
        )?;
        if !key_owner {
            upgrade.execute(
                "ALTER TABLE api_keys ADD COLUMN owner TEXT REFERENCES dashboard_users(username)",
                [],
            )?;
        }
        upgrade.execute(
            "CREATE INDEX IF NOT EXISTS api_keys_owner ON api_keys(owner)",
            [],
        )?;
        let key_column: bool = upgrade.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('request_timings') WHERE name='api_key_id')",
            [], |row| row.get(0),
        )?;
        if !key_column {
            upgrade.execute(
                "ALTER TABLE request_timings ADD COLUMN api_key_id TEXT REFERENCES api_keys(id)",
                [],
            )?;
        }
        upgrade.execute(
            "UPDATE settings SET value='900' WHERE key='idle_secs' AND value='300'
             AND NOT EXISTS(SELECT 1 FROM settings WHERE key='idle_default_900_migrated')",
            [],
        )?;
        upgrade.execute(
            "INSERT OR IGNORE INTO settings VALUES ('idle_default_900_migrated','true')",
            [],
        )?;
        upgrade.execute(
            "CREATE INDEX IF NOT EXISTS request_timings_key ON request_timings(api_key_id)",
            [],
        )?;
        upgrade.execute_batch(
            "CREATE TABLE IF NOT EXISTS request_telemetry(
                id TEXT PRIMARY KEY REFERENCES request_timings(id), numeric_json TEXT NOT NULL
            );",
        )?;
        upgrade.execute_batch(timelines::SCHEMA)?;
        upgrade.execute_batch(readiness::SCHEMA)?;
        readiness::record_failed_probes(&upgrade, None)?;
        upgrade.execute_batch(costs::SCHEMA)?;
        upgrade.execute_batch(checkpoints::SCHEMA)?;
        upgrade.commit()?;
        let legacy: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name IN ('requests', 'frames') AND type='table')",
            [], |row| row.get(0),
        )?;
        if legacy {
            db.execute_batch(
                "BEGIN IMMEDIATE; DROP TABLE IF EXISTS frames; DROP TABLE IF EXISTS requests; COMMIT;
                 PRAGMA wal_checkpoint(TRUNCATE);",
            )?;
        }
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE api_keys SET failed=failed+pending.count
             FROM (SELECT api_key_id, count(*) AS count FROM request_timings
              WHERE outcome IS NULL AND api_key_id IS NOT NULL GROUP BY api_key_id) AS pending
             WHERE api_keys.id=pending.api_key_id",
            [],
        )?;
        timelines::close_interrupted(&tx)?;
        costs::recover(&tx)?;
        tx.execute(
            "UPDATE request_timings SET outcome='Gateway restarted' WHERE outcome IS NULL",
            [],
        )?;
        tx.execute(
            "UPDATE benchmark_runs SET status='interrupted', reason='Gateway restarted', ended_ms=?
             WHERE ended_ms IS NULL",
            [benchmarks::utc_ms()],
        )?;
        tx.commit()?;
        Ok(Self(Mutex::new(db)))
    }

    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let db = self.0.lock().unwrap();
        let mut stmt = db.prepare("SELECT value FROM settings WHERE key=?")?;
        let mut rows = stmt.query([key])?;
        rows.next()?
            .map(|row| {
                let encoded: String = row.get(0)?;
                Ok(serde_json::from_str(&encoded)?)
            })
            .transpose()
    }

    pub fn put(&self, key: &str, value: &impl Serialize) -> Result<()> {
        let db = self.0.lock().unwrap();
        db.execute(
            "INSERT INTO settings VALUES (?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, serde_json::to_string(value)?],
        )?;
        Ok(())
    }

    pub fn clear(&self, key: &str) -> Result<()> {
        self.0
            .lock()
            .unwrap()
            .execute("DELETE FROM settings WHERE key=?", [key])?;
        Ok(())
    }

    #[cfg(test)]
    pub fn begin(&self, id: Uuid) -> Result<()> {
        self.0.lock().unwrap().execute(
            "INSERT INTO request_timings(id,started) VALUES (?,?)",
            params![id.to_string(), now() as i64],
        )?;
        Ok(())
    }

    pub fn admit_request(&self, id: Uuid, key_id: &str) -> Result<bool> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let now = now() as i64;
        if tx.execute(
            "UPDATE api_keys SET last_used_at=?1, requests=requests+1
             WHERE id=?2 AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at>?1)",
            params![now, key_id],
        )? == 0
        {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO request_timings(id,started,api_key_id) VALUES (?,?,?)",
            params![id.to_string(), now, key_id],
        )?;
        costs::admit(&tx, &id.to_string(), key_id)?;
        timelines::insert(
            &tx,
            &id.to_string(),
            timelines::utc_ms(),
            timelines::TimelineEvent::new(timelines::TimelineKind::Admitted),
        )?;
        tx.commit()?;
        Ok(true)
    }

    #[cfg(test)]
    pub fn timings(
        &self,
        page: u32,
        snapshot: Option<i64>,
        owner: Option<&str>,
    ) -> Result<RequestPage> {
        self.find_timings(page, snapshot, owner, None)
    }

    pub fn find_timings(
        &self,
        page: u32,
        snapshot: Option<i64>,
        owner: Option<&str>,
        id: Option<Uuid>,
    ) -> Result<RequestPage> {
        const PAGE_SIZE: u32 = 10;
        let db = self.0.lock().unwrap();
        let scope = if owner.is_some() {
            "r.api_key_id IN (SELECT id FROM api_keys WHERE owner=?1)"
        } else {
            "?1 IS NULL"
        };
        let newest: i64 = db.query_row(
            &format!("SELECT coalesce(max(r.rowid), 0) FROM request_timings r WHERE {scope}"),
            [owner],
            |row| row.get(0),
        )?;
        let snapshot = snapshot.unwrap_or(newest).clamp(0, newest);
        let total: u32 = db.query_row(
            &format!("SELECT count(*) FROM request_timings r WHERE ({scope}) AND r.rowid<=?2 AND (?3 IS NULL OR r.id=?3)"),
            params![owner, snapshot, id.map(|id| id.to_string())],
            |row| row.get(0),
        )?;
        let page = page.clamp(1, total.div_ceil(PAGE_SIZE).max(1));
        let mut query = db.prepare(
            &format!("SELECT r.id, r.started, first_output_ms, recovery_ms, recoveries, outcome, numeric_json, k.name
             FROM request_timings r LEFT JOIN request_telemetry t ON t.id=r.id
             LEFT JOIN api_keys k ON k.id=r.api_key_id
             WHERE ({scope}) AND r.rowid<=?2 AND (?5 IS NULL OR r.id=?5)
             ORDER BY r.started DESC, r.rowid DESC LIMIT ?3 OFFSET ?4"),
        )?;
        let requests = query
            .query_map(
                params![
                    owner,
                    snapshot,
                    PAGE_SIZE,
                    (page - 1) * PAGE_SIZE,
                    id.map(|id| id.to_string())
                ],
                |row| {
                    Ok(RequestTiming {
                        id: row.get(0)?,
                        api_key_name: row.get(7)?,
                        started: row.get(1)?,
                        first_output_ms: row.get(2)?,
                        recovery_ms: row.get(3)?,
                        recoveries: row.get(4)?,
                        outcome: row.get(5)?,
                        timing: row
                            .get::<_, Option<String>>(6)?
                            .map(|encoded| {
                                serde_json::from_str(&encoded).map_err(|error| {
                                    rusqlite::Error::FromSqlConversionFailure(
                                        6,
                                        rusqlite::types::Type::Text,
                                        Box::new(error),
                                    )
                                })
                            })
                            .transpose()?,
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(RequestPage {
            requests,
            page,
            total,
            snapshot,
        })
    }

    #[cfg(test)]
    pub fn end(&self, id: Uuid, outcome: &str, output_tokens: u64) -> Result<()> {
        self.end_with_timing(id, outcome, output_tokens, None)
    }

    pub fn end_with_timing(
        &self,
        id: Uuid,
        outcome: &str,
        output_tokens: u64,
        timing: Option<&crate::request_timing::RequestTiming>,
    ) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let key_id: Option<Option<String>> = tx.query_row(
            "UPDATE request_timings SET outcome=? WHERE id=? AND outcome IS NULL RETURNING api_key_id",
            params![outcome, id.to_string()],
            |row| row.get(0),
        ).optional()?;
        if key_id.is_some() {
            costs::terminal(&tx, &id.to_string(), outcome == "Completed")?;
            let code = match outcome {
                "Completed" => "completed",
                "Incomplete" => "incomplete",
                "Cancelled" => "client_cancelled",
                _ => "inference_failed",
            };
            timelines::insert(
                &tx,
                &id.to_string(),
                timelines::utc_ms(),
                timelines::TimelineEvent::new(timelines::TimelineKind::Terminal).code(code),
            )?;
        }
        if key_id.is_some()
            && let Some(timing) = timing
        {
            tx.execute(
                "INSERT INTO request_telemetry VALUES (?,?)",
                params![id.to_string(), serde_json::to_string(timing)?],
            )?;
            tx.execute(
                "UPDATE request_timings SET first_output_ms=coalesce(first_output_ms,?),
                  recovery_ms=?, recoveries=? WHERE id=?",
                params![
                    timing
                        .first_useful_output_ms
                        .map(i64::try_from)
                        .transpose()?,
                    timing.recovery_ms.map(i64::try_from).transpose()?,
                    timing.recoveries,
                    id.to_string()
                ],
            )?;
        }
        if let Some(Some(key_id)) = key_id {
            tx.execute(
                "UPDATE api_keys SET completed=completed+?, failed=failed+?, output_tokens=output_tokens+? WHERE id=?",
                params![outcome == "Completed", outcome == "Failed", i64::try_from(output_tokens)?, key_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn expire(&self) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let cutoff = now().saturating_sub(86_400) as i64;
        checkpoints::expire(&tx)?;
        tx.execute(
            "DELETE FROM request_telemetry WHERE id IN (
                SELECT id FROM request_timings WHERE started<=? AND outcome IS NOT NULL
            )",
            [cutoff],
        )?;
        tx.execute(
            "DELETE FROM request_timings WHERE started<=? AND outcome IS NOT NULL",
            [cutoff],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn seal(&self, key: &[u8; 32], name: &str, value: &impl Serialize) -> Result<()> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let mut nonce = [0u8; 12];
        OsRng.fill_bytes(&mut nonce);
        let cipher =
            Aes256Gcm::new_from_slice(key).map_err(|_| anyhow!("invalid config encryption key"))?;
        let plain = zeroize::Zeroizing::new(serde_json::to_vec(value)?);
        let encrypted = cipher
            .encrypt(Nonce::from_slice(&nonce), plain.as_slice())
            .map_err(|_| anyhow!("could not encrypt provider credentials"))?;
        self.put(
            name,
            &STANDARD.encode([nonce.as_slice(), &encrypted].concat()),
        )
    }

    pub fn unseal<T: DeserializeOwned>(&self, key: &[u8; 32], name: &str) -> Result<Option<T>> {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let Some(encoded) = self.get::<String>(name)? else {
            return Ok(None);
        };
        let bytes = STANDARD
            .decode(encoded)
            .context("invalid encrypted provider record")?;
        if bytes.len() < 12 {
            return Err(anyhow!("invalid encrypted provider record"));
        }
        let (nonce, data) = bytes.split_at(12);
        let cipher =
            Aes256Gcm::new_from_slice(key).map_err(|_| anyhow!("invalid config encryption key"))?;
        let plain = zeroize::Zeroizing::new(
            cipher
                .decrypt(Nonce::from_slice(nonce), data)
                .map_err(|_| anyhow!("provider credentials could not be decrypted"))?,
        );
        Ok(Some(serde_json::from_slice(&plain)?))
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub fn cached_manifest(store: &Store) -> Result<Option<inferic_artifacts::Manifest>> {
    store
        .get::<Value>("manifest")?
        .and_then(|value| serde_json::from_value::<inferic_artifacts::Manifest>(value).ok())
        .filter(|manifest| manifest.validate().is_ok())
        .map(|previous| {
            let mut manifest = inferic_artifacts::Manifest::hugging_face()?;
            manifest.image = previous.image;
            Ok(manifest)
        })
        .transpose()
}
