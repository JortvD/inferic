use super::{Store, keys};
use anyhow::Result;
use rusqlite::params;
use serde::Serialize;
use uuid::Uuid;

#[derive(Default, Serialize)]
pub(crate) struct DashboardTotals {
    completed: i64,
    failed: i64,
    incomplete: i64,
    active_keys: i64,
    recovered_24h: i64,
    spot_interruptions_24h: i64,
    pub(crate) worker_spend_microusd: Option<f64>,
}

impl Store {
    pub(crate) fn dashboard_totals(
        &self,
        end: u64,
        window_ms: u64,
        worker: Option<Uuid>,
    ) -> Result<DashboardTotals> {
        let db = self.0.lock().unwrap();
        let end = i64::try_from(end)?;
        let rare_cutoff = end.saturating_sub(86_400_000);
        let (completed, failed, incomplete) = db.query_row(
            "SELECT count(*) FILTER (WHERE outcome='Completed'),
                    count(*) FILTER (WHERE outcome='Failed'),
                    count(*) FILTER (WHERE outcome='Incomplete')
             FROM cost_turn JOIN request_timings USING(id)
             WHERE ended>?1 AND ended<=?2",
            params![end.saturating_sub(i64::try_from(window_ms)?), end],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let active_keys = db.query_row(
            &format!("SELECT count(*) FROM api_keys WHERE {}", keys::ACTIVE),
            [end / 1000],
            |row| row.get(0),
        )?;
        let recovered_24h = db.query_row(
            "SELECT count(DISTINCT request_id) FROM request_timeline
             WHERE at_ms>?1 AND at_ms<=?2 AND json_extract(event,'$.kind')='recovered'",
            params![rare_cutoff, end],
            |row| row.get(0),
        )?;
        let spot_interruptions_24h = db.query_row(
            "SELECT count(DISTINCT worker_id) FROM spot_worker_entries
             WHERE level='shutdown' AND at>?1 AND at<=?2",
            params![rare_cutoff / 1000, end / 1000],
            |row| row.get(0),
        )?;
        let worker_spend_microusd = db.query_row(
            "SELECT sum(quote * (min(coalesce(gpu_end,?2),?2) - gpu_start) / 3600000.0)
             FROM cost_worker WHERE id=?1 AND gpu_start<=?2 AND quote>0",
            params![worker.map(|id| id.to_string()), end],
            |row| row.get(0),
        )?;
        Ok(DashboardTotals {
            completed,
            failed,
            incomplete,
            active_keys,
            recovered_24h,
            spot_interruptions_24h,
            worker_spend_microusd,
        })
    }

    pub(crate) fn dashboard_gpu_spend(&self, start: u64, end: u64) -> Result<Option<f64>> {
        let db = self.0.lock().unwrap();
        Ok(db.query_row(
            "SELECT sum(quote * (min(coalesce(gpu_end,?2),?2) - max(gpu_start,?1)) / 3600000.0)
             FROM cost_worker WHERE gpu_start<?2 AND (gpu_end IS NULL OR gpu_end>?1) AND quote>0",
            params![i64::try_from(start)?, i64::try_from(end)?],
            |row| row.get(0),
        )?)
    }
}

#[cfg(test)]
mod tests {
    use crate::tests::{TestDir, app};

    #[test]
    fn gpu_cost_clips_launches_to_the_window_and_includes_idle_time() {
        let dir = TestDir::new();
        let app = app(&dir);
        app.store
            .0
            .lock()
            .unwrap()
            .execute_batch(
                "INSERT INTO cost_worker (id, quote, disk_gib, gpu_start, gpu_end) VALUES
                ('first', 3600000, 10, 1000, 3000),
                ('second', 7200000, 10, 4000, NULL),
                ('disk-only', 3600000, 10, NULL, NULL);",
            )
            .unwrap();
        assert_eq!(
            app.store.dashboard_gpu_spend(1500, 5000).unwrap(),
            Some(3500.0)
        );
        assert_eq!(app.store.dashboard_gpu_spend(3000, 4000).unwrap(), None);
    }
}
