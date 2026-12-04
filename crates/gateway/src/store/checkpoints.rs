use super::{Store, benchmarks::utc_ms};
use anyhow::Result;
use inferic_protocol::checkpoints::{Estimates, Pressure, Recovery};
use rusqlite::params;
use serde::Serialize;
use uuid::Uuid;

const HISTORY_MS: i64 = 30 * 86_400_000;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS checkpoint_measurement (
        request TEXT NOT NULL, attempt INTEGER NOT NULL, worker TEXT NOT NULL,
        at_ms INTEGER NOT NULL, pressure TEXT NOT NULL, recovery TEXT,
        PRIMARY KEY(request, attempt)
    );
    CREATE INDEX IF NOT EXISTS checkpoint_measurement_time ON checkpoint_measurement(at_ms DESC);
";

#[derive(Serialize)]
pub(crate) struct Measurement {
    pub(super) attempt: u32,
    worker: String,
    pressure: Pressure,
    pub(super) recovery: Option<Recovery>,
}

impl Store {
    pub(crate) fn checkpoint_measurement(
        &self,
        id: Uuid,
        attempt: u32,
        worker: Uuid,
        pressure: Pressure,
        recovery: Option<Recovery>,
    ) -> Result<()> {
        self.0.lock().unwrap().execute(
            "INSERT INTO checkpoint_measurement VALUES (?1,?2,?3,?4,?5,?6)
            ON CONFLICT(request,attempt) DO UPDATE SET at_ms=excluded.at_ms,
              pressure=excluded.pressure, recovery=coalesce(excluded.recovery,checkpoint_measurement.recovery)",
            params![id.to_string(), attempt, worker.to_string(), utc_ms(),
                serde_json::to_string(&pressure)?, recovery.map(|sample| serde_json::to_string(&sample)).transpose()?],
        )?;
        Ok(())
    }

    pub(crate) fn checkpoint_estimates(&self, worker: Uuid) -> Result<Option<Estimates>> {
        let db = self.0.lock().unwrap();
        let coverage = db.query_row(
            "WITH reference AS (
                SELECT json_extract(offer,'$.platform') AS platform, revision FROM spot_workers WHERE id=?1
             ), recent AS (
                SELECT json_extract(m.recovery,'$.prefill_ms') AS prefill_ms,
                    json_extract(m.recovery,'$.work_bytes') AS work_bytes,
                    json_extract(m.recovery,'$.import_ms') AS import_ms,
                    json_extract(m.recovery,'$.import_bytes') AS import_bytes,
                    json_extract(m.recovery,'$.import_queue_ms') AS queue_ms,
                    json_extract(m.recovery,'$.import_succeeded') AS imported,
                    json_extract(m.recovery,'$.prompt_tokens') AS prompt_tokens,
                    json_extract(m.recovery,'$.cached_tokens') AS cached_tokens
                FROM checkpoint_measurement m JOIN spot_workers w ON w.id=m.worker
                JOIN reference r ON r.platform=json_extract(w.offer,'$.platform') AND r.revision=w.revision
                WHERE m.recovery IS NOT NULL AND m.at_ms>=?2
                ORDER BY m.at_ms DESC LIMIT 300
             ), rates AS (
                SELECT CASE WHEN import_ms IS NULL AND work_bytes>0 AND prefill_ms>0
                    AND coalesce(cached_tokens,0)=0 THEN prefill_ms*1024.0/work_bytes END AS compute_rate,
                    CASE WHEN imported AND import_bytes>0 AND prompt_tokens>0 AND cached_tokens>0
                    THEN import_ms*1048576.0/import_bytes END AS import_rate,
                    CASE WHEN imported AND import_bytes>0 AND prompt_tokens>0 AND cached_tokens>0
                    THEN queue_ms END AS queue_ms,
                    CASE WHEN imported AND import_bytes>0 AND prompt_tokens>0 AND cached_tokens>0
                    THEN min(1.0,1.0*cached_tokens/prompt_tokens) END AS fraction
                FROM recent
             )
             SELECT count(compute_rate),count(import_rate),avg(compute_rate),avg(import_rate),avg(queue_ms),avg(fraction)
             FROM rates",
            params![worker.to_string(), utc_ms().saturating_sub(HISTORY_MS)],
            |row| {
                let (prefill, import) = (row.get::<_,u32>(0)?, row.get::<_,u32>(1)?);
                if prefill < 3 || import < 3 {
                    return Ok(None);
                }
                Ok(Some(Estimates {
                    prefill_ms_per_kib: row.get(2)?, import_ms_per_mib: row.get(3)?,
                    import_queue_ms: row.get(4)?, cached_fraction: row.get(5)?,
                }))
            }
        )?;
        Ok(coverage)
    }
}

pub(super) fn for_request(db: &rusqlite::Connection, request: &str) -> Result<Vec<Measurement>> {
    let mut statement = db.prepare(
        "SELECT attempt,worker,pressure,recovery FROM checkpoint_measurement WHERE request=? ORDER BY attempt",
    )?;
    let mut rows = statement.query([request])?;
    let mut measurements = Vec::new();
    while let Some(row) = rows.next()? {
        measurements.push(Measurement {
            attempt: row.get(0)?,
            worker: row.get(1)?,
            pressure: serde_json::from_str(&row.get::<_, String>(2)?)?,
            recovery: row
                .get::<_, Option<String>>(3)?
                .map(|s| serde_json::from_str(&s))
                .transpose()?,
        });
    }
    Ok(measurements)
}

pub(super) fn expire(db: &rusqlite::Connection) -> Result<()> {
    db.execute(
        "DELETE FROM checkpoint_measurement WHERE at_ms<?",
        [utc_ms().saturating_sub(HISTORY_MS)],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{TestDir, app};
    use inferic_provider::Offer;

    #[test]
    fn auto_estimates_require_recomputation_and_verified_import_observations() {
        let dir = TestDir::new();
        let app = app(&dir);
        let id = Uuid::new_v4();
        let offer = Offer {
            project_id: "fixture".into(),
            region: "region".into(),
            platform: "gpu".into(),
            preset: "preset".into(),
            gpu: "GPU".into(),
            count: 1,
            vram_gb_per_gpu: 96,
            gpu_hour_microusd: 500_000,
        };
        app.store
            .start_spot_worker(id, &(), "Nebius", &offer, None)
            .unwrap();
        let write = |sample| {
            app.store
                .checkpoint_measurement(Uuid::new_v4(), 1, id, Pressure::default(), Some(sample))
                .unwrap()
        };
        let recompute = Recovery {
            work_bytes: 4096,
            prefill_ms: Some(64.0),
            prompt_tokens: Some(1000),
            cached_tokens: Some(0),
            ..Default::default()
        };
        let import = Recovery {
            import_succeeded: true,
            import_ms: Some(20),
            import_bytes: Some(2 * 1_048_576),
            import_queue_ms: Some(5),
            cached_tokens: Some(750),
            ..recompute
        };
        for _ in 0..3 {
            write(recompute);
            write(Recovery {
                cached_tokens: Some(0),
                ..import
            });
        }
        assert!(app.store.checkpoint_estimates(id).unwrap().is_none());
        for _ in 0..3 {
            write(import);
        }
        let estimates = app.store.checkpoint_estimates(id).unwrap().unwrap();
        assert_eq!(estimates.prefill_ms_per_kib, 16.0);
        assert_eq!(estimates.import_ms_per_mib, 10.0);
        assert_eq!(estimates.import_queue_ms, 5.0);
        assert_eq!(estimates.cached_fraction, 0.75);
    }
}
