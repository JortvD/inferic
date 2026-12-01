use super::{Store, now};
use anyhow::Result;
use inferic_provider::{Offer, Placement};
use rusqlite::{Connection, params};
use serde::Serialize;
use std::collections::HashMap;
use uuid::Uuid;

pub(super) const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS spot_readiness (
        worker TEXT PRIMARY KEY REFERENCES spot_workers(id) ON DELETE CASCADE,
        provider TEXT NOT NULL, project TEXT NOT NULL, region TEXT NOT NULL,
        platform TEXT NOT NULL, preset TEXT NOT NULL, started INTEGER NOT NULL,
        ready INTEGER
    );
    CREATE INDEX IF NOT EXISTS spot_readiness_window ON spot_readiness(provider, started);
";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub(crate) struct ReadinessEstimate {
    pub(crate) basis_points: u32,
    samples: u32,
}

#[derive(Default)]
pub(crate) struct Readiness(HashMap<OfferKey, ReadinessEstimate>);

type OfferKey = (String, String, String, String);

impl Readiness {
    pub(crate) fn for_offer(&self, offer: &Offer) -> ReadinessEstimate {
        self.get(
            &offer.project_id,
            &offer.region,
            &offer.platform,
            &offer.preset,
        )
    }

    pub(crate) fn get(
        &self,
        project: &str,
        region: &str,
        platform: &str,
        preset: &str,
    ) -> ReadinessEstimate {
        self.0
            .get(&(
                project.to_owned(),
                region.to_owned(),
                platform.to_owned(),
                preset.to_owned(),
            ))
            .copied()
            .unwrap_or(ReadinessEstimate {
                basis_points: 5_000,
                samples: 0,
            })
    }

    pub(crate) fn rank(&self, placements: &mut [Placement]) {
        use std::cmp::Reverse;
        placements
            .sort_by_cached_key(|placement| Reverse(self.for_offer(&placement.offer).basis_points));
    }
}

pub(super) fn start(db: &Connection, worker: Uuid, provider: &str, offer: &Offer) -> Result<()> {
    db.execute(
        "INSERT INTO spot_readiness(worker,provider,project,region,platform,preset,started)
            VALUES (?,?,?,?,?,?,?)",
        params![
            worker.to_string(),
            provider,
            offer.project_id,
            offer.region,
            offer.platform,
            offer.preset,
            now() as i64
        ],
    )?;
    Ok(())
}

pub(super) fn finish(db: &Connection, worker: &str, ready: bool) -> Result<()> {
    db.execute(
        "UPDATE spot_readiness SET ready=? WHERE worker=? AND ready IS NULL",
        params![ready, worker],
    )?;
    Ok(())
}

impl Store {
    pub(crate) fn record_unready(&self, worker: Uuid) -> Result<()> {
        finish(&self.0.lock().unwrap(), &worker.to_string(), false)
    }

    pub(crate) fn readiness(&self, provider: &str) -> Result<Readiness> {
        let after = now().saturating_sub(30 * 24 * 60 * 60) as i64;
        let db = self.0.lock().unwrap();
        let mut query = db.prepare(
            "SELECT project, region, platform, preset, count(*), sum(ready)
               FROM spot_readiness WHERE provider=? AND started>=? AND ready IS NOT NULL
              GROUP BY project, region, platform, preset",
        )?;
        let rows = query.query_map(params![provider, after], |row| {
            let samples: u32 = row.get(4)?;
            let successes: u32 = row.get(5)?;
            // A Beta(2, 2) prior gives new offers a neutral 50% estimate.
            let basis_points =
                ((u64::from(successes) + 2) * 10_000 / (u64::from(samples) + 4)) as u32;
            Ok((
                (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?),
                ReadinessEstimate {
                    basis_points,
                    samples,
                },
            ))
        })?;
        Ok(Readiness(rows.collect::<rusqlite::Result<_>>()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{TestDir, app};

    #[test]
    fn ranking_uses_recent_classified_outcomes_and_keeps_success_after_preemption() {
        let dir = TestDir::new();
        let app = app(&dir);
        let offer = |project: &str| Offer {
            project_id: project.into(),
            region: "region".into(),
            platform: "gpu".into(),
            preset: "preset".into(),
            gpu: "GPU".into(),
            count: 1,
            vram_gb_per_gpu: 96,
            gpu_hour_microusd: 500_000,
        };
        let observed = [
            (offer("failed"), Some(false), false),
            (offer("ready"), Some(true), false),
            (offer("unknown"), None, false),
            (offer("unknown"), Some(false), true),
        ];
        for (offer, ready, stale) in observed {
            let id = Uuid::new_v4();
            app.store
                .start_spot_worker(id, &(), "Nebius", &offer)
                .unwrap();
            match ready {
                Some(true) => {
                    app.store.worker_ready(id, 50).unwrap();
                    app.store.record_unready(id).unwrap();
                }
                Some(false) => app.store.record_unready(id).unwrap(),
                None => {}
            }
            if stale {
                app.store
                    .0
                    .lock()
                    .unwrap()
                    .execute(
                        "UPDATE spot_readiness SET started=0 WHERE worker=?",
                        [id.to_string()],
                    )
                    .unwrap();
            }
        }
        let readiness = app.store.readiness("Nebius").unwrap();
        let estimates = ["failed", "unknown", "ready"].map(|project| {
            let estimate = readiness.for_offer(&offer(project));
            (estimate.basis_points, estimate.samples)
        });
        assert_eq!(estimates, [(4000, 1), (5000, 0), (6000, 1)]);
        assert_eq!(
            app.store
                .readiness("other")
                .unwrap()
                .for_offer(&offer("ready"))
                .samples,
            0
        );
        let mut placements = ["failed", "unknown", "ready"].map(|project| Placement {
            offer: offer(project),
            subnet_id: "subnet".into(),
        });
        readiness.rank(&mut placements);
        assert_eq!(
            placements.map(|p| p.offer.project_id),
            ["ready", "unknown", "failed"]
        );
    }
}
