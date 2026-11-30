mod workers;
pub use workers::{WorkerDetail, WorkerPage};

use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, OsRng, rand_core::RngCore},
};
use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, params};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::{
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub struct Store(Mutex<Connection>, AtomicU64);

#[derive(Serialize)]
pub struct RequestTiming {
    id: String,
    started: i64,
    first_output_ms: Option<i64>,
    recovery_ms: Option<i64>,
    recoveries: u32,
    outcome: Option<String>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch("
            PRAGMA journal_mode=WAL;
            PRAGMA synchronous=FULL;
            PRAGMA secure_delete=ON;
            CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS requests(id TEXT PRIMARY KEY, input TEXT NOT NULL, ended INTEGER);
            CREATE TABLE IF NOT EXISTS frames(request TEXT NOT NULL, ordinal INTEGER NOT NULL,
              body TEXT NOT NULL, PRIMARY KEY(request, ordinal));
            CREATE TABLE IF NOT EXISTS request_timings(
              id TEXT PRIMARY KEY, started INTEGER NOT NULL, first_output_ms INTEGER,
              recovery_ms INTEGER, recoveries INTEGER NOT NULL DEFAULT 0, outcome TEXT
            );
        ")?;
        db.execute_batch(workers::SCHEMA)?;
        db.execute(
            "UPDATE requests SET ended=? WHERE ended IS NULL",
            [now() as i64],
        )?;
        db.execute(
            "UPDATE request_timings SET outcome='Gateway restarted' WHERE outcome IS NULL",
            [],
        )?;
        let bytes: i64 = db.query_row(
            "SELECT (SELECT coalesce(sum(octet_length(input)), 0) FROM requests)
                  + (SELECT coalesce(sum(octet_length(body)), 0) FROM frames)",
            [],
            |row| row.get(0),
        )?;
        Ok(Self(Mutex::new(db), AtomicU64::new(bytes as u64)))
    }

    pub fn cached_bytes(&self) -> u64 {
        self.1.load(Ordering::Relaxed)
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

    pub fn begin(&self, id: Uuid, input: &Value) -> Result<()> {
        let input = serde_json::to_string(input)?;
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO requests(id,input) VALUES (?,?)",
            params![id.to_string(), input],
        )?;
        tx.execute(
            "INSERT INTO request_timings(id,started) VALUES (?,?)",
            params![id.to_string(), now() as i64],
        )?;
        tx.commit()?;
        self.1.fetch_add(input.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    pub fn timings(&self) -> Result<Vec<RequestTiming>> {
        let db = self.0.lock().unwrap();
        let mut query = db.prepare(
            "SELECT id, started, first_output_ms, recovery_ms, recoveries, outcome
            FROM request_timings ORDER BY started DESC, rowid DESC LIMIT 20",
        )?;
        Ok(query
            .query_map([], |row| {
                Ok(RequestTiming {
                    id: row.get(0)?,
                    started: row.get(1)?,
                    first_output_ms: row.get(2)?,
                    recovery_ms: row.get(3)?,
                    recoveries: row.get(4)?,
                    outcome: row.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn first_output(&self, id: Uuid, elapsed: std::time::Duration) -> Result<()> {
        self.0.lock().unwrap().execute(
            "UPDATE request_timings SET first_output_ms=? WHERE id=? AND first_output_ms IS NULL",
            params![elapsed.as_millis() as i64, id.to_string()],
        )?;
        Ok(())
    }

    pub fn recovered(&self, id: Uuid, elapsed: std::time::Duration) -> Result<()> {
        self.0.lock().unwrap().execute(
            "UPDATE request_timings SET recovery_ms=?, recoveries=recoveries+1 WHERE id=?",
            params![elapsed.as_millis() as i64, id.to_string()],
        )?;
        Ok(())
    }

    pub fn checkpoint(&self, id: Uuid, ordinal: usize, frame: &impl Serialize) -> Result<()> {
        let body = serde_json::to_string(frame)?;
        let db = self.0.lock().unwrap();
        db.execute(
            "INSERT INTO frames VALUES (?,?,?)",
            params![id.to_string(), ordinal as i64, body],
        )?;
        self.1.fetch_add(body.len() as u64, Ordering::Relaxed);
        Ok(())
    }

    pub fn end(&self, id: Uuid, outcome: &str) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        tx.execute(
            "UPDATE requests SET ended=? WHERE id=?",
            params![now() as i64, id.to_string()],
        )?;
        tx.execute(
            "UPDATE request_timings SET outcome=? WHERE id=?",
            params![outcome, id.to_string()],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn expire(&self) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let cutoff = now().saturating_sub(86_400) as i64;
        let bytes: i64 = tx.query_row(
            "SELECT (SELECT coalesce(sum(octet_length(input)), 0) FROM requests WHERE ended<=?1)
                  + (SELECT coalesce(sum(octet_length(body)), 0) FROM frames
                      WHERE request IN (SELECT id FROM requests WHERE ended<=?1))",
            [cutoff],
            |row| row.get(0),
        )?;
        tx.execute(
            "DELETE FROM frames WHERE request IN (SELECT id FROM requests WHERE ended<=?)",
            [cutoff],
        )?;
        tx.execute(
            "DELETE FROM request_timings WHERE id IN (SELECT id FROM requests WHERE ended<=?)",
            [cutoff],
        )?;
        tx.execute("DELETE FROM requests WHERE ended<=?", [cutoff])?;
        tx.commit()?;
        self.1.fetch_sub(bytes as u64, Ordering::Relaxed);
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
    Ok(store
        .get::<Value>("manifest")?
        .and_then(|value| serde_json::from_value::<inferic_artifacts::Manifest>(value).ok())
        .filter(|manifest| manifest.validate().is_ok()))
}
