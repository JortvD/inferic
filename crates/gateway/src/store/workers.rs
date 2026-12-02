use super::{
    Store,
    benchmarks::utc_ms,
    now,
    webhooks::{Event, capacity_restored, emit, once},
};
use crate::worker::SlotRecord;
use anyhow::Result;
use inferic_protocol::{PhaseStatus, WorkerPhase};
use inferic_provider::Offer;
use rusqlite::{OptionalExtension, Row, Transaction, named_params, params};
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

#[derive(Clone, Copy)]
pub enum WorkerEnd {
    Released,
    Failed,
    Interrupted,
}

pub(crate) const CANDIDATE_SLOT: &str = "candidate_slot";

pub(crate) fn draining_key(id: Uuid) -> String {
    format!("draining_slot_{id}")
}

type CleanupEntry = (SlotRecord, bool, Option<String>, u64);

const PAGE_SIZE: usize = 20;
const FIELDS: &str =
    "id, offer, model, revision, state, started_at, ready_ms, ended_at, instance_id, outcome,
     EXISTS(SELECT 1 FROM spot_worker_entries WHERE worker_id=spot_workers.id AND level='preemption') AS spot_preempted";

#[derive(Serialize)]
pub struct WorkerRecord {
    id: String,
    pub(crate) offer: Offer,
    model: String,
    revision: String,
    state: String,
    started_at: i64,
    ready_ms: Option<i64>,
    ended_at: Option<i64>,
    instance_id: Option<String>,
    outcome: Option<String>,
    spot_preempted: bool,
}

#[derive(Serialize)]
pub struct WorkerPage {
    workers: Vec<WorkerRecord>,
    next_before: Option<i64>,
}

#[derive(Serialize)]
pub(crate) struct WorkerHistoryPage {
    workers: Vec<WorkerRecord>,
    total: u32,
    page: u32,
    snapshot: i64,
    gpus: Vec<WorkerGpu>,
    regions: Vec<String>,
}

#[derive(Serialize)]
struct WorkerGpu {
    platform: String,
    name: String,
}

pub(crate) struct WorkerFilters {
    pub state: Option<String>,
    pub gpu: Option<String>,
    pub region: Option<String>,
    pub preempted: Option<bool>,
    pub started_from: Option<i64>,
    pub started_until: Option<i64>,
}

#[derive(Serialize)]
pub struct WorkerDetail {
    worker: WorkerRecord,
    entries: Vec<WorkerEntry>,
    phases: Vec<PhaseRecord>,
}

#[derive(Serialize)]
struct PhaseRecord {
    started_at_ms: i64,
    #[serde(flatten)]
    update: WorkerPhase,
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
CREATE TABLE IF NOT EXISTS worker_cleanup (
    id TEXT PRIMARY KEY, lease TEXT NOT NULL, queued_at INTEGER NOT NULL,
    vm_gone INTEGER NOT NULL DEFAULT 0
);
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
    CREATE INDEX IF NOT EXISTS spot_worker_shutdown_at
        ON spot_worker_entries(at) WHERE level='shutdown';
    CREATE TABLE IF NOT EXISTS spot_worker_phases(
        sequence INTEGER PRIMARY KEY,
        worker_id TEXT NOT NULL REFERENCES spot_workers(id),
        key TEXT NOT NULL,
        started_at_ms INTEGER NOT NULL,
        body TEXT NOT NULL,
        UNIQUE(worker_id, key)
    );
    CREATE INDEX IF NOT EXISTS spot_worker_phase_order ON spot_worker_phases(worker_id, sequence);
";

fn mark_ready(tx: &Transaction<'_>, id: Uuid, elapsed_ms: u64) -> Result<()> {
    let id = id.to_string();
    if tx.execute(
            "UPDATE spot_workers SET state='ready', ready_ms=? WHERE id=? AND state IN ('allocating', 'booting')",
            params![elapsed_ms as i64, id],
        )? > 0 {
            super::costs::gpu_start(tx, &id)?;
            entry(tx, &id, "phase", "Worker passed readiness checks", Some(elapsed_ms), None)?;
            emit(tx, Event::WorkerReady, json!({"worker_id":id,"ready_ms":elapsed_ms}), utc_ms())?;
        }
    capacity_restored(tx, &id, utc_ms())?;
    lifecycle(
        tx,
        &id,
        "serve",
        "Serve inference requests",
        PhaseStatus::Running,
        None,
    )?;
    Ok(())
}

fn mark_draining(tx: &Transaction<'_>, id: Uuid, planned: bool) -> Result<()> {
    let id = id.to_string();
    if tx.execute(
        "UPDATE spot_workers SET state='draining' WHERE id=? AND state IN ('allocating', 'booting', 'ready')",
        [&id],
    )? > 0 {
        let detail = if planned {
            entry(tx, &id, "migration", "Planned migration started after the replacement became ready", None, None)?;
            "The replacement is serving new requests while active streams finish or checkpoint."
        } else {
            record_shutdown_notice(tx, &id)?;
            "Shutdown notice received. The gateway can launch a replacement while active streams finish or checkpoint."
        };
        lifecycle(tx, &id, "drain", "Drain and hand off requests", PhaseStatus::Running, Some(detail))?;
    }
    Ok(())
}

fn record_shutdown_notice(tx: &Transaction<'_>, id: &str) -> Result<()> {
    if !tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM spot_worker_entries WHERE worker_id=? AND level='shutdown')",
        [id],
        |row| row.get::<_, bool>(0),
    )? {
        super::spot_penalties::record(tx, id)?;
        entry(
            tx,
            id,
            "shutdown",
            "Worker reported receipt of SIGTERM",
            None,
            None,
        )?;
    }
    Ok(())
}

impl Store {
    pub fn start_spot_worker(
        &self,
        id: Uuid,
        slot: &impl Serialize,
        provider: &str,
        offer: &Offer,
        trigger: Option<Uuid>,
    ) -> Result<()> {
        self.start_worker_in_slot("slot", id, slot, provider, offer, trigger)
    }

    pub(crate) fn start_worker_in_slot(
        &self,
        key: &str,
        id: Uuid,
        slot: &impl Serialize,
        provider: &str,
        offer: &Offer,
        trigger: Option<Uuid>,
    ) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let worker_id = id;
        let id = id.to_string();
        tx.execute(
            "INSERT INTO settings VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, serde_json::to_string(slot)?],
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
        if let Some(trigger) = trigger {
            tx.execute(
                "UPDATE request_timings SET triggered_worker_start=1 WHERE id=?",
                [trigger.to_string()],
            )?;
        }
        super::spot_penalties::start(&tx, worker_id, provider, offer)?;
        super::costs::worker_start(&tx, &id, offer.gpu_hour_microusd)?;
        entry(
            &tx,
            &id,
            "info",
            "Requested a Nebius spot worker",
            None,
            None,
        )?;
        lifecycle(
            &tx,
            &id,
            "allocate",
            "Allocate spot VM",
            PhaseStatus::Running,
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
            super::costs::disk_start(&tx, &id)?;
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
            super::costs::gpu_start(&tx, &id)?;
            entry(
                &tx,
                &id,
                "phase",
                "Nebius VM running",
                Some(elapsed_ms),
                None,
            )?;
        }
        lifecycle(
            &tx,
            &id,
            "allocate",
            "Allocate spot VM",
            PhaseStatus::Done,
            None,
        )?;
        lifecycle(
            &tx,
            &id,
            "connect",
            "Connect worker to gateway",
            PhaseStatus::Running,
            Some("The VM is running. Waiting for the worker service to connect."),
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn worker_connected(&self, id: Uuid) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let id = id.to_string();
        lifecycle(
            &tx,
            &id,
            "allocate",
            "Allocate spot VM",
            PhaseStatus::Done,
            None,
        )?;
        lifecycle(
            &tx,
            &id,
            "connect",
            "Connect worker to gateway",
            PhaseStatus::Done,
            None,
        )?;
        entry(
            &tx,
            &id,
            "info",
            "Worker connected to the gateway",
            None,
            None,
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn worker_phase(&self, id: Uuid, mut update: WorkerPhase) -> Result<()> {
        update.key = update
            .key
            .chars()
            .filter(|c| !c.is_control())
            .take(100)
            .collect();
        update.title = update
            .title
            .chars()
            .filter(|c| !c.is_control())
            .take(100)
            .collect();
        if let Some(detail) = &mut update.detail {
            *detail = detail
                .chars()
                .filter(|c| !c.is_control() || *c == '\n')
                .take(4000)
                .collect();
        }
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let id = id.to_string();
        save_phase(&tx, &id, &update)?;
        let failure = match (
            update.key.split('/').next().unwrap_or_default(),
            update.status,
        ) {
            ("gpu_export", PhaseStatus::Failed) => {
                Some((Event::CheckpointSaveFailed, "gpu_cache", "recompute_prefix"))
            }
            ("request_save", PhaseStatus::Failed) => Some((
                Event::CheckpointSaveFailed,
                "request_data",
                "request_failed",
            )),
            ("input_backup", PhaseStatus::Failed) => Some((
                Event::CheckpointSaveFailed,
                "request_input",
                "continue_without_backup",
            )),
            ("gpu_import", PhaseStatus::Skipped | PhaseStatus::Failed) => Some((
                Event::CheckpointRestoreFailed,
                "gpu_cache",
                "recompute_prefix",
            )),
            ("request_restore", PhaseStatus::Failed) => Some((
                Event::CheckpointRestoreFailed,
                "request_data",
                "request_failed",
            )),
            _ => None,
        };
        if let Some((event, checkpoint, action)) = failure
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM spot_workers WHERE id=? AND ended_at IS NULL)",
                [&id],
                |r| r.get::<_, bool>(0),
            )?
        {
            once(
                &tx,
                &format!("checkpoint:{id}:{}", update.key),
                event,
                json!({
                    "worker_id":id,"checkpoint":checkpoint,"action":action
                }),
                utc_ms(),
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn worker_ready(&self, id: Uuid, elapsed_ms: u64) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        mark_ready(&tx, id, elapsed_ms)?;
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
        let id = id.to_string();
        entry(&tx, &id, level, message, elapsed_ms, bytes)?;
        if level == "preemption"
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM spot_workers WHERE id=? AND ended_at IS NULL)",
                [&id],
                |r| r.get::<_, bool>(0),
            )?
        {
            once(
                &tx,
                &format!("spot:{id}"),
                Event::SpotInterruption,
                json!({"worker_id":id,"reason":"provider_confirmed"}),
                utc_ms(),
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn worker_draining(&self, id: Uuid) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        mark_draining(&tx, id, false)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn transition_workers(
        &self,
        retiring: Option<Uuid>,
        candidate: Option<(Uuid, u64)>,
    ) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        if let Some(id) = retiring {
            anyhow::ensure!(
                tx.execute(
                    "UPDATE settings SET key=? WHERE key='slot' AND json_extract(value,'$.id')=?",
                    params![draining_key(id), id.to_string()],
                )? == 1,
                "serving worker lease is missing",
            );
            mark_draining(&tx, id, candidate.is_some())?;
        }
        if let Some((id, elapsed_ms)) = candidate {
            anyhow::ensure!(
                tx.execute(
                    "UPDATE settings SET key='slot' WHERE key=? AND json_extract(value,'$.id')=?",
                    params![CANDIDATE_SLOT, id.to_string()],
                )? == 1,
                "replacement worker lease is missing",
            );
            let detail = if retiring.is_some() {
                "Replacement took over inference after a planned migration"
            } else {
                "Replacement took over inference after the serving worker was lost"
            };
            entry(&tx, &id.to_string(), "migration", detail, None, None)?;
            mark_ready(&tx, id, elapsed_ms)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn retiring_worker_leases(&self) -> Result<Vec<(String, SlotRecord)>> {
        let db = self.0.lock().unwrap();
        let mut query = db.prepare(
            "SELECT key,value FROM settings WHERE key='draining_slot' OR key GLOB 'draining_slot_*'",
        )?;
        let rows = query.query_map([], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))?;
        rows.map(|row| {
            let (key, value) = row?;
            Ok((key, serde_json::from_str(&value)?))
        })
        .collect()
    }

    pub(crate) fn worker_shutdown_notice(&self, id: Uuid) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        record_shutdown_notice(&tx, &id.to_string())?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn worker_was_ready(&self, id: Uuid) -> Result<bool> {
        Ok(self.0.lock().unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM spot_workers WHERE id=? AND ready_ms IS NOT NULL)",
            [id.to_string()],
            |row| row.get(0),
        )?)
    }

    pub fn worker_releasing(&self, id: Uuid, outcome: &str, end: WorkerEnd) -> Result<()> {
        let failed = !matches!(end, WorkerEnd::Released);
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let id = id.to_string();
        let lost = matches!(end, WorkerEnd::Failed)
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM spot_workers WHERE id=? AND state='ready')",
                [&id],
                |r| r.get::<_, bool>(0),
            )?;
        if tx.execute(
            "UPDATE spot_workers SET state='releasing', outcome=?, failed=? WHERE id=? AND state IN ('allocating', 'booting', 'ready', 'draining')",
            params![outcome, failed, id],
        )? > 0 {
            entry(&tx, &id, if failed { "error" } else { "info" }, outcome, None, None)?;
            if matches!(end, WorkerEnd::Failed) {
                super::spot_penalties::record(&tx, &id)?;
            }
            if lost {
                emit(&tx, Event::WorkerLost, json!({"worker_id":id,"reason":"unexpected_worker_exit"}), utc_ms())?;
            }
            close_running_phases(&tx, &id, failed, outcome)?;
            lifecycle(&tx, &id, "release", "Release Nebius resources", PhaseStatus::Running, None)?;
            entry(&tx, &id, "info", "Releasing Nebius resources", None, None)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn enqueue_worker_cleanup(&self, record: &SlotRecord, slot_key: &str) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let id = record.id.to_string();
        tx.execute(
            "INSERT OR IGNORE INTO worker_cleanup(id, lease, queued_at) VALUES (?, ?, ?)",
            params![id, serde_json::to_string(record)?, now() as i64],
        )?;
        tx.execute(
            "DELETE FROM settings WHERE key=? AND json_extract(value, '$.id')=?",
            params![slot_key, id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn worker_provider_id(&self, id: Uuid) -> Result<Option<String>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .query_row(
                "SELECT instance_id FROM spot_workers WHERE id=?",
                [id.to_string()],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()?
            .flatten())
    }

    pub fn worker_unattributed_shutdown(&self, id: Uuid) -> Result<Option<i64>> {
        Ok(self.0.lock().unwrap().query_row(
            "SELECT min(at) FROM spot_worker_entries WHERE worker_id=?1 AND level='shutdown'
             AND NOT EXISTS (
               SELECT 1 FROM spot_worker_entries WHERE worker_id=?1 AND level IN ('preemption', 'provider_shutdown')
             )",
            [id.to_string()],
            |row| row.get(0),
        )?)
    }

    pub fn worker_cleanup(&self) -> Result<Vec<CleanupEntry>> {
        let db = self.0.lock().unwrap();
        let mut query = db.prepare(
            "SELECT lease, vm_gone, instance_id, queued_at
             FROM worker_cleanup LEFT JOIN spot_workers USING (id) ORDER BY vm_gone, queued_at",
        )?;
        let rows = query.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get::<_, i64>(3)?,
            ))
        })?;
        rows.map(|row| {
            let (lease, vm_gone, provider_id, queued_at) = row?;
            Ok((
                serde_json::from_str(&lease)?,
                vm_gone,
                provider_id,
                queued_at as u64,
            ))
        })
        .collect()
    }

    pub fn cleanup_vm_gone(&self, id: Uuid) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let id = id.to_string();
        if tx.execute(
            "UPDATE worker_cleanup SET vm_gone=1 WHERE id=? AND vm_gone=0",
            [&id],
        )? > 0
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM spot_workers WHERE id=?)",
                [&id],
                |row| row.get::<_, bool>(0),
            )?
        {
            super::costs::gpu_end(&tx, &id)?;
            let detail = "Nebius confirmed the VM stopped or disappeared. Boot disk and pricing policy cleanup continues.";
            entry(&tx, &id, "info", detail, None, None)?;
            lifecycle(
                &tx,
                &id,
                "release",
                "Release Nebius resources",
                PhaseStatus::Running,
                Some(detail),
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn cleanup_blocks_launch(&self) -> Result<bool> {
        Ok(self.0.lock().unwrap().query_row(
            "SELECT EXISTS(SELECT 1 FROM worker_cleanup WHERE vm_gone=0)",
            [],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn notify_overdue_cleanup(&self, id: Uuid) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let id = id.to_string();
        let deadline = now().saturating_sub(120);
        let pending: Option<bool> = tx.query_row(
            "SELECT vm_gone FROM worker_cleanup JOIN spot_workers USING (id) WHERE id=? AND queued_at<=?",
            params![id,deadline as i64], |r| r.get(0),
        ).optional()?;
        if let Some(vm_gone) = pending {
            once(
                &tx,
                &format!("cleanup:{id}"),
                Event::WorkerShutdownFailed,
                json!({
                    "worker_id":id,"reason":"cleanup_overdue","vm_confirmed_stopped":vm_gone,"retrying":true
                }),
                utc_ms(),
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn finish_spot_worker(&self, id: Uuid) -> Result<()> {
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction()?;
        let id = id.to_string();
        entry(&tx, &id, "info", "Nebius resources released", None, None)?;
        let finished = tx.execute(
            "UPDATE spot_workers SET state=CASE WHEN failed=1 THEN 'failed' ELSE 'released' END, ended_at=?
             WHERE id=? AND ended_at IS NULL",
            params![now() as i64, id],
        )?;
        tx.execute(
            "DELETE FROM settings WHERE (key IN ('slot', 'candidate_slot', 'draining_slot') OR key GLOB 'draining_slot_*') AND json_extract(value, '$.id')=?",
            [&id],
        )?;
        tx.execute("DELETE FROM worker_cleanup WHERE id=?", [&id])?;
        if finished > 0 {
            super::costs::worker_end(&tx, &id)?;
            let stopped = tx.query_row(
                "SELECT outcome, failed, EXISTS(SELECT 1 FROM spot_worker_entries WHERE worker_id=?1 AND level='preemption')
                 FROM spot_workers WHERE id=?1 AND (instance_id IS NOT NULL OR ready_ms IS NOT NULL
                     OR EXISTS(SELECT 1 FROM cost_worker WHERE id=?1 AND gpu_start IS NOT NULL))",
                [&id], |r| Ok((r.get::<_,Option<String>>(0)?,r.get::<_,bool>(1)?,r.get::<_,bool>(2)?))
            ).optional()?;
            if let Some((outcome, failed, preempted)) = stopped {
                let reason = match (outcome.as_deref(), failed, preempted) {
                    (_, _, true) => "spot_interruption",
                    (Some("Worker released after spending limit"), _, _) => "spending_limit",
                    (Some("Worker released after gateway pause"), _, _) => "paused",
                    (Some("Worker reached the idle timeout"), _, _) => "idle",
                    (Some("Worker stopped by an administrator"), _, _) => "operator_stop",
                    (_, true, _) => "worker_failure_or_restart",
                    _ => "released",
                };
                emit(
                    &tx,
                    Event::WorkerStopped,
                    json!({"worker_id":id,"reason":reason}),
                    utc_ms(),
                )?;
            }
            lifecycle(
                &tx,
                &id,
                "release",
                "Release Nebius resources",
                PhaseStatus::Done,
                Some("The VM, boot disk, and spot pricing policy have been released."),
            )?;
        }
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
            cursor = Some(row.get(11)?);
        }
        Ok(WorkerPage {
            workers,
            next_before: None,
        })
    }

    pub(crate) fn find_workers(
        &self,
        page: u32,
        page_size: u32,
        snapshot: Option<i64>,
        before: Option<i64>,
        filters: WorkerFilters,
    ) -> Result<WorkerHistoryPage> {
        let db = self.0.lock().unwrap();
        let newest = db.query_row(
            "SELECT coalesce(max(sequence), 0) FROM spot_workers",
            [],
            |row| row.get::<_, i64>(0),
        )?;
        let snapshot = snapshot.unwrap_or(newest).clamp(0, newest);
        let matching = format!(
            "SELECT * FROM (
                SELECT {FIELDS}, sequence FROM spot_workers
                WHERE sequence <= :snapshot AND (:before IS NULL OR sequence < :before)
                  AND (:state IS NULL OR state = :state)
                  AND (:gpu IS NULL OR json_extract(offer, '$.platform') = :gpu)
                  AND (:region IS NULL OR json_extract(offer, '$.region') = :region)
                  AND (:started_from IS NULL OR started_at >= :started_from)
                  AND (:started_until IS NULL OR started_at < :started_until)
            ) WHERE (:preempted IS NULL OR spot_preempted = :preempted)"
        );
        let bindings = named_params! {
            ":snapshot": snapshot, ":before": before, ":state": filters.state,
            ":gpu": filters.gpu, ":region": filters.region, ":preempted": filters.preempted,
            ":started_from": filters.started_from, ":started_until": filters.started_until,
        };
        let total: u32 = db.query_row(
            &format!("SELECT count(*) FROM ({matching})"),
            bindings,
            |row| row.get(0),
        )?;
        let page = page.clamp(1, total.div_ceil(page_size).max(1));
        let offset = (page - 1) * page_size;
        let workers = db
            .prepare(&format!(
                "{matching} ORDER BY sequence DESC LIMIT {page_size} OFFSET {offset}"
            ))?
            .query_map(bindings, read_worker)?
            .collect::<rusqlite::Result<_>>()?;
        let gpus = db
            .prepare(
                "SELECT json_extract(offer, '$.platform') AS platform,
                        coalesce(min(nullif(json_extract(offer, '$.gpu'), '')), json_extract(offer, '$.platform')) AS name
                 FROM spot_workers GROUP BY platform ORDER BY name COLLATE NOCASE, platform",
            )?
            .query_map([], |row| Ok(WorkerGpu { platform: row.get(0)?, name: row.get(1)? }))?
            .collect::<rusqlite::Result<_>>()?;
        let regions = db
            .prepare("SELECT DISTINCT json_extract(offer, '$.region') AS region FROM spot_workers ORDER BY region")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(WorkerHistoryPage {
            workers,
            total,
            page,
            snapshot,
            gpus,
            regions,
        })
    }

    pub fn worker_summary(&self, id: Uuid) -> Result<Option<WorkerRecord>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .query_row(
                &format!("SELECT {FIELDS} FROM spot_workers WHERE id=?"),
                [id.to_string()],
                read_worker,
            )
            .optional()?)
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
        let mut stmt = db.prepare(
            "SELECT started_at_ms, body FROM spot_worker_phases WHERE worker_id=? ORDER BY sequence",
        )?;
        let phases = stmt
            .query_map([&id], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))?
            .map(|row| {
                let (started_at_ms, body) = row?;
                Ok::<_, anyhow::Error>(PhaseRecord {
                    started_at_ms,
                    update: serde_json::from_str(&body)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Some(WorkerDetail {
            worker,
            entries,
            phases,
        }))
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn save_phase(db: &rusqlite::Connection, id: &str, update: &WorkerPhase) -> Result<()> {
    db.execute(
        "INSERT INTO spot_worker_phases(worker_id, key, started_at_ms, body) VALUES (?, ?, ?, ?)
         ON CONFLICT(worker_id, key) DO UPDATE SET
           started_at_ms=CASE WHEN ?5 THEN excluded.started_at_ms ELSE spot_worker_phases.started_at_ms END,
           body=json_set(excluded.body, '$.transfer',
             coalesce(json_extract(excluded.body, '$.transfer'), json_extract(spot_worker_phases.body, '$.transfer')))
         WHERE json_extract(spot_worker_phases.body, '$.status')='running'",
        params![id, update.key, {
            let now = now_ms();
            update.measured_start_ms.map_or_else(|| now.saturating_sub(update.elapsed_ms), |start| start.min(now)) as i64
        }, serde_json::to_string(update)?, update.measured_start_ms.is_some()],
    )?;
    Ok(())
}

fn lifecycle(
    db: &rusqlite::Connection,
    id: &str,
    key: &str,
    title: &str,
    status: PhaseStatus,
    detail: Option<&str>,
) -> Result<()> {
    let started: Option<i64> = db
        .query_row(
            "SELECT started_at_ms FROM spot_worker_phases WHERE worker_id=? AND key=?",
            params![id, key],
            |row| row.get(0),
        )
        .optional()?;
    save_phase(
        db,
        id,
        &WorkerPhase {
            key: key.into(),
            title: title.into(),
            status,
            elapsed_ms: started.map_or(0, |started| now_ms().saturating_sub(started as u64)),
            measured_start_ms: None,
            detail: detail.map(str::to_owned),
            transfer: None,
        },
    )
}

fn close_running_phases(
    db: &rusqlite::Connection,
    id: &str,
    failed: bool,
    outcome: &str,
) -> Result<()> {
    let mut stmt = db.prepare(
        "SELECT started_at_ms, body FROM spot_worker_phases
         WHERE worker_id=? AND json_extract(body, '$.status')='running'",
    )?;
    let phases = stmt
        .query_map([id], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let explicit_failure: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM spot_worker_phases WHERE worker_id=? AND json_extract(body, '$.status')='failed')",
        [id], |row| row.get(0),
    )?;
    let single_failed_phase = failed && !explicit_failure && phases.len() == 1;
    for (started, body) in phases {
        let mut update: WorkerPhase = serde_json::from_str(&body)?;
        update.status = if (update.key == "serve" || update.key == "drain") && !failed {
            PhaseStatus::Done
        } else if update.key == "serve" {
            PhaseStatus::Interrupted
        } else if single_failed_phase {
            PhaseStatus::Failed
        } else {
            PhaseStatus::Interrupted
        };
        update.elapsed_ms = now_ms().saturating_sub(started as u64);
        let details = update.detail.get_or_insert_with(String::new);
        if !details.is_empty() {
            details.push('\n');
        }
        details.push_str(outcome);
        save_phase(db, id, &update)?;
    }
    Ok(())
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
        spot_preempted: row.get(10)?,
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
