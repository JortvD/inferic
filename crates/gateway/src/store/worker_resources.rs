use super::Store;
use anyhow::Result;
use inferic_protocol::WorkerResources;
use rusqlite::{named_params, params};
use serde::Serialize;
use uuid::Uuid;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS worker_resource_samples (
        worker_id TEXT NOT NULL REFERENCES spot_workers(id) ON DELETE CASCADE,
        timestamp_ms INTEGER NOT NULL,
        cpu_percent REAL,
        gpu_percent REAL,
        ram_used_bytes INTEGER,
        ram_total_bytes INTEGER,
        vram_used_bytes INTEGER,
        vram_total_bytes INTEGER,
        PRIMARY KEY(worker_id, timestamp_ms)
    ) WITHOUT ROWID;
";

const MAX_POINTS: i64 = 600;

#[derive(Debug, Serialize)]
pub(crate) struct ResourceSample {
    timestamp_ms: i64,
    cpu_percent: Option<f64>,
    gpu_percent: Option<f64>,
    ram_used_bytes: Option<i64>,
    ram_total_bytes: Option<i64>,
    vram_used_bytes: Option<i64>,
    vram_total_bytes: Option<i64>,
}

#[derive(Debug, Default, Serialize)]
pub(crate) struct ResourceMeans {
    cpu_percent: Option<f64>,
    gpu_percent: Option<f64>,
    ram_used_bytes: Option<f64>,
    vram_used_bytes: Option<f64>,
}

#[derive(Default, Serialize)]
pub(crate) struct ResourceHistory {
    pub(crate) samples: Vec<ResourceSample>,
    means: ResourceMeans,
}

impl Store {
    pub(crate) fn record_worker_resources(
        &self,
        id: Uuid,
        timestamp_ms: i64,
        sample: WorkerResources,
    ) -> Result<()> {
        let bytes = |value: Option<u64>| value.and_then(|bytes| i64::try_from(bytes).ok());
        self.0.lock().unwrap().execute(
            "INSERT OR REPLACE INTO worker_resource_samples
             SELECT id, ?2, ?3, ?4, ?5, ?6, ?7, ?8 FROM spot_workers WHERE id=?1",
            params![
                id.to_string(),
                timestamp_ms,
                sample.cpu_percent,
                sample.gpu_percent,
                bytes(sample.ram_used_bytes),
                bytes(sample.ram_total_bytes),
                bytes(sample.vram_used_bytes),
                bytes(sample.vram_total_bytes),
            ],
        )?;
        Ok(())
    }

    pub(crate) fn worker_resources(
        &self,
        id: Uuid,
        minutes: Option<u16>,
        summarize: bool,
    ) -> Result<Option<ResourceHistory>> {
        let id = id.to_string();
        let db = self.0.lock().unwrap();
        let exists: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM spot_workers WHERE id=?)",
            [&id],
            |row| row.get(0),
        )?;
        if !exists {
            return Ok(None);
        }
        let last: Option<i64> = db.query_row(
            "SELECT max(timestamp_ms) FROM worker_resource_samples WHERE worker_id=?",
            [&id],
            |row| row.get(0),
        )?;
        let Some(last) = last else {
            return Ok(Some(ResourceHistory::default()));
        };
        let cutoff = minutes.map_or(i64::MIN, |minutes| last - i64::from(minutes) * 60_000);
        let first: i64 = db.query_row(
            "SELECT min(timestamp_ms) FROM worker_resource_samples
             WHERE worker_id=?1 AND timestamp_ms>=?2",
            params![id, cutoff],
            |row| row.get(0),
        )?;
        // Use the time index to select the latest real sample per bucket.
        // Keep both ends of the selected range in the plotted samples.
        let step = (last - first) / (MAX_POINTS - 1) + 1;
        let mut query = db.prepare(
            "WITH RECURSIVE buckets(start) AS (
                VALUES(:first)
                UNION ALL SELECT start+:step FROM buckets WHERE start+:step<=:last
             ), selected(timestamp_ms) AS (
                SELECT :first
                UNION
                SELECT (
                    SELECT max(timestamp_ms) FROM worker_resource_samples
                    WHERE worker_id=:id AND timestamp_ms>=start AND timestamp_ms<start+:step
                ) FROM buckets
             )
             SELECT s.timestamp_ms, s.cpu_percent, s.gpu_percent, s.ram_used_bytes, s.ram_total_bytes,
                    s.vram_used_bytes, s.vram_total_bytes
             FROM selected CROSS JOIN worker_resource_samples s
             WHERE s.worker_id=:id AND s.timestamp_ms=selected.timestamp_ms
             ORDER BY s.timestamp_ms",
        )?;
        let samples = query
            .query_map(
                named_params! { ":id": id, ":first": first, ":last": last, ":step": step },
                |row| {
                    Ok(ResourceSample {
                        timestamp_ms: row.get(0)?,
                        cpu_percent: row.get(1)?,
                        gpu_percent: row.get(2)?,
                        ram_used_bytes: row.get(3)?,
                        ram_total_bytes: row.get(4)?,
                        vram_used_bytes: row.get(5)?,
                        vram_total_bytes: row.get(6)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<_>>()?;
        let means = if summarize {
            db.query_row(
                "SELECT avg(cpu_percent), avg(gpu_percent), avg(ram_used_bytes), avg(vram_used_bytes)
                 FROM worker_resource_samples WHERE worker_id=?1 AND timestamp_ms>=?2",
                params![id, cutoff],
                |row| {
                    Ok(ResourceMeans {
                        cpu_percent: row.get(0)?,
                        gpu_percent: row.get(1)?,
                        ram_used_bytes: row.get(2)?,
                        vram_used_bytes: row.get(3)?,
                    })
                },
            )?
        } else {
            ResourceMeans::default()
        };
        Ok(Some(ResourceHistory { samples, means }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::TestDir;
    use inferic_provider::Offer;

    #[test]
    fn bounds_long_history_and_keeps_real_first_and_last_samples() {
        let dir = TestDir::new();
        let db = Store::open(&dir.0.join("resources.sqlite3")).unwrap();
        let worker = Uuid::new_v4();
        let offer = Offer {
            project_id: "fixture".into(),
            region: "loopback".into(),
            platform: "fixture".into(),
            preset: "fixture".into(),
            gpu: "fixture".into(),
            count: 1,
            vram_gb_per_gpu: 96,
            gpu_hour_microusd: 600_000,
        };
        db.start_spot_worker(worker, &(), "loopback", &offer, None)
            .unwrap();
        let worker_id = worker.to_string();
        {
            let mut connection = db.0.lock().unwrap();
            let tx = connection.transaction().unwrap();
            tx.execute(
                "WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<1499)
                 INSERT INTO worker_resource_samples(worker_id,timestamp_ms,cpu_percent)
                 SELECT ?1, i*5000, i%100 FROM n",
                [&worker_id],
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let full = db.worker_resources(worker, None, true).unwrap().unwrap();
        assert_eq!(full.means.cpu_percent, Some(49.5));
        assert!(full.means.gpu_percent.is_none());
        let full = full.samples;
        assert!(full.len() <= MAX_POINTS as usize);
        assert!(full.len() > 400);
        assert_eq!(full.first().unwrap().timestamp_ms, 0);
        assert_eq!(full.last().unwrap().timestamp_ms, 1499 * 5000);
        assert_eq!(full.last().unwrap().cpu_percent, Some(99.0));
        let recent = db.worker_resources(worker, Some(1), true).unwrap().unwrap();
        assert_eq!(recent.means.cpu_percent, Some(93.0));
        let recent = recent.samples;
        assert_eq!(recent.len(), 13);
        assert_eq!(recent[0].timestamp_ms, (1499 - 12) * 5000);
        assert!(recent.iter().all(|point| point.gpu_percent.is_none()));
        assert!(
            db.worker_resources(Uuid::new_v4(), None, false)
                .unwrap()
                .is_none()
        );
    }
}
