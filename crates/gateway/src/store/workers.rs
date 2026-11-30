use super::{Store, now};
use anyhow::Result;
use inferic_nebius::provider::Offer;
use rusqlite::{OptionalExtension, Row, Transaction, params};
use serde::Serialize;
use uuid::Uuid;

const PAGE_SIZE: usize = 20;
const FIELDS: &str =
    "id, offer, model, revision, state, started_at, ready_ms, ended_at, instance_id, outcome";

#[derive(Serialize)]
pub struct WorkerRecord {
    id: String,
    offer: Offer,
    model: String,
    revision: String,
    state: String,
    started_at: i64,
    ready_ms: Option<i64>,
    ended_at: Option<i64>,
    instance_id: Option<String>,
    outcome: Option<String>,
}

#[derive(Serialize)]
pub struct WorkerPage {
    workers: Vec<WorkerRecord>,
    next_before: Option<i64>,
}

#[derive(Serialize)]
pub struct WorkerDetail {
    worker: WorkerRecord,
    entries: Vec<WorkerEntry>,
}

#[derive(Serialize)]
struct WorkerEntry {
    at: i64,
    level: String,
    message: String,
    elapsed_ms: Option<i64>,
    bytes: Option<i64>,
}

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS spot_workers(
        sequence INTEGER PRIMARY KEY,
        id TEXT NOT NULL UNIQUE,
        offer TEXT NOT NULL,
        model TEXT NOT NULL,
        revision TEXT NOT NULL,
        state TEXT NOT NULL,
        started_at INTEGER NOT NULL,
        ready_ms INTEGER,
        ended_at INTEGER,
        instance_id TEXT,
        outcome TEXT,
        failed INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE IF NOT EXISTS spot_worker_entries(
        sequence INTEGER PRIMARY KEY,
        worker_id TEXT NOT NULL REFERENCES spot_workers(id),
        at INTEGER NOT NULL,
        level TEXT NOT NULL,
        message TEXT NOT NULL,
        elapsed_ms INTEGER,
        bytes INTEGER
    );
    CREATE INDEX IF NOT EXISTS spot_worker_entry_order ON spot_worker_entries(worker_id, sequence);
";

impl Store {
    pub fn start_spot_worker(&self, id: Uuid, slot: &impl Serialize, offer: &Offer) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let id = id.to_string();
        tx.execute(
            "INSERT INTO settings VALUES ('slot', ?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            [serde_json::to_string(slot)?],
        )?;
        tx.execute(
            "INSERT INTO spot_workers(id, offer, model, revision, state, started_at)
             VALUES (?, ?, ?, ?, 'allocating', ?)",
            params![
                id,
                serde_json::to_string(offer)?,
                inferic_artifacts::MODEL,
                inferic_artifacts::REVISION,
                now() as i64
            ],
        )?;
        entry(
            &tx,
            &id,
            "info",
            "Requested a Nebius spot worker",
            None,
            None,
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn worker_allocated_id(&self, id: Uuid, instance_id: &str) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let id = id.to_string();
        if tx.execute(
            "UPDATE spot_workers SET instance_id=? WHERE id=? AND instance_id IS NULL",
            params![instance_id, id],
        )? > 0
        {
            entry(
                &tx,
                &id,
                "info",
                "Nebius assigned an instance ID",
                None,
                None,
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn worker_booting(&self, id: Uuid, elapsed_ms: u64) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let id = id.to_string();
        if tx.execute(
            "UPDATE spot_workers SET state='booting' WHERE id=? AND state='allocating'",
            [&id],
        )? > 0
        {
            entry(
                &tx,
                &id,
                "phase",
                "Nebius VM running",
                Some(elapsed_ms),
                None,
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn worker_ready(&self, id: Uuid, elapsed_ms: u64) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let id = id.to_string();
        if tx.execute(
            "UPDATE spot_workers SET state='ready', ready_ms=? WHERE id=? AND state IN ('allocating', 'booting')",
            params![elapsed_ms as i64, id],
        )? > 0 {
            entry(&tx, &id, "phase", "Worker passed readiness checks", Some(elapsed_ms), None)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn worker_log(
        &self,
        id: Uuid,
        level: &str,
        message: &str,
        elapsed_ms: Option<u64>,
        bytes: Option<u64>,
    ) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        entry(&tx, &id.to_string(), level, message, elapsed_ms, bytes)?;
        tx.commit()?;
        Ok(())
    }

    pub fn worker_releasing(&self, id: Uuid, outcome: &str, failed: bool) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let id = id.to_string();
        if tx.execute(
            "UPDATE spot_workers SET state='releasing', outcome=?, failed=? WHERE id=? AND state IN ('allocating', 'booting', 'ready')",
            params![outcome, failed, id],
        )? > 0 {
            entry(&tx, &id, if failed { "error" } else { "info" }, outcome, None, None)?;
            entry(&tx, &id, "info", "Releasing Nebius resources", None, None)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn finish_spot_worker(&self, id: Uuid) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let id = id.to_string();
        entry(&tx, &id, "info", "Nebius resources released", None, None)?;
        tx.execute(
            "UPDATE spot_workers SET state=CASE WHEN failed=1 THEN 'failed' ELSE 'released' END, ended_at=?
             WHERE id=? AND ended_at IS NULL",
            params![now() as i64, id],
        )?;
        tx.execute("DELETE FROM settings WHERE key='slot'", [])?;
        tx.commit()?;
        Ok(())
    }

    pub fn workers(&self, before: Option<i64>) -> Result<WorkerPage> {
        let db = self.0.lock().unwrap();
        let mut stmt = db.prepare(&format!(
            "SELECT {FIELDS}, sequence FROM spot_workers WHERE (?1 IS NULL OR sequence < ?1) ORDER BY sequence DESC LIMIT ?2"
        ))?;
        let mut rows = stmt.query(params![before, (PAGE_SIZE + 1) as i64])?;
        let mut workers = Vec::new();
        let mut cursor = None;
        while let Some(row) = rows.next()? {
            if workers.len() == PAGE_SIZE {
                return Ok(WorkerPage {
                    workers,
                    next_before: cursor,
                });
            }
            workers.push(read_worker(row)?);
            cursor = Some(row.get(10)?);
        }
        Ok(WorkerPage {
            workers,
            next_before: None,
        })
    }

    pub fn worker(&self, id: Uuid) -> Result<Option<WorkerDetail>> {
        let db = self.0.lock().unwrap();
        let id = id.to_string();
        let worker = db
            .query_row(
                &format!("SELECT {FIELDS} FROM spot_workers WHERE id=?"),
                [&id],
                read_worker,
            )
            .optional()?;
        let Some(worker) = worker else {
            return Ok(None);
        };
        let mut stmt = db.prepare(
            "SELECT at, level, message, elapsed_ms, bytes FROM
              (SELECT sequence, at, level, message, elapsed_ms, bytes FROM spot_worker_entries
               WHERE worker_id=? ORDER BY sequence DESC LIMIT 200)
             ORDER BY sequence",
        )?;
        let entries = stmt
            .query_map([&id], |row| {
                Ok(WorkerEntry {
                    at: row.get(0)?,
                    level: row.get(1)?,
                    message: row.get(2)?,
                    elapsed_ms: row.get(3)?,
                    bytes: row.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Some(WorkerDetail { worker, entries }))
    }
}

fn read_worker(row: &Row<'_>) -> rusqlite::Result<WorkerRecord> {
    let encoded: String = row.get(1)?;
    let offer = serde_json::from_str(&encoded).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(error))
    })?;
    Ok(WorkerRecord {
        id: row.get(0)?,
        offer,
        model: row.get(2)?,
        revision: row.get(3)?,
        state: row.get(4)?,
        started_at: row.get(5)?,
        ready_ms: row.get(6)?,
        ended_at: row.get(7)?,
        instance_id: row.get(8)?,
        outcome: row.get(9)?,
    })
}

fn entry(
    tx: &Transaction<'_>,
    id: &str,
    level: &str,
    message: &str,
    elapsed_ms: Option<u64>,
    bytes: Option<u64>,
) -> Result<()> {
    let message = message.chars().take(2048).collect::<String>();
    tx.execute(
        "INSERT INTO spot_worker_entries(worker_id, at, level, message, elapsed_ms, bytes)
         SELECT id, ?, ?, ?, ?, ? FROM spot_workers WHERE id=? AND ended_at IS NULL",
        params![
            now() as i64,
            level,
            message,
            elapsed_ms.map(|value| value as i64),
            bytes.map(|value| value as i64),
            id
        ],
    )?;
    Ok(())
}
