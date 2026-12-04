use crate::{
    capacity::{CapacitySettings, Limit},
    metrics::LiveMetrics,
    store::{Store, spot_penalties::Penalties},
    worker::{Slot, Worker},
};
use inferic_artifacts::Manifest;
use inferic_installer::Installation;
use inferic_protocol::{HandoffSettings, StageStep, StageTransfer};
use inferic_provider::{Inventory, OfferExclusion};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use tokio::sync::{Notify, watch};
use uuid::Uuid;

pub(crate) type Shared = Arc<App>;
pub(crate) struct App {
    pub(crate) store: Store,
    pub(crate) benchmark: Mutex<crate::benchmarks::Reservation>,
    pub(crate) metrics: LiveMetrics,
    pub(crate) replay: crate::replay::ReplayHub,
    pub(crate) replay_budget: Arc<crate::journal::ReplayBudget>,
    pub(crate) encryption_key: [u8; 32],
    pub(crate) origin: String,
    pub(crate) owner: Uuid,
    pub(crate) installed: tokio::sync::Mutex<Option<Arc<Installation>>>,
    pub(crate) handoff_receipts: Mutex<HashMap<Uuid, crate::worker::HandoffReceipt>>,
    pub(crate) checkpoint_keys: Mutex<HashMap<Uuid, crate::worker::CheckpointAccessState>>,
    pub(crate) slot: Mutex<Option<Slot>>,
    pub(crate) candidate: Mutex<Option<Slot>>,
    pub(crate) draining: Mutex<HashMap<Uuid, Slot>>,
    pub(crate) migration: Mutex<crate::runtime::migration::State>,
    pub(crate) ready: watch::Sender<Option<Arc<Worker>>>,
    pub(crate) manifest: Mutex<Option<Manifest>>,
    pub(crate) demand: AtomicUsize,
    pub(crate) wake: Notify,
    pub(crate) capacity: Mutex<CapacitySettings>,
    pub(crate) inference: Mutex<crate::inference::Settings>,
    pub(crate) admission: Arc<Limit>,
    pub(crate) active: Arc<Limit>,
    pub(crate) paused: AtomicBool,
    pub(crate) budget: watch::Sender<crate::store::budget::Gate>,
    pub(crate) installing: AtomicBool,
    pub(crate) checkpoints_ready: AtomicBool,
    pub(crate) staging_requested: AtomicBool,
    pub(crate) idle_secs: Mutex<u64>,
    pub(crate) startup_warm_secs: Mutex<u64>,
    pub(crate) startup_warm: Mutex<Option<crate::startup_warm::Warm>>,
    pub(crate) allocation_timeout_secs: Mutex<u64>,
    pub(crate) handoff: Mutex<HandoffSettings>,
    pub(crate) warm_schedule: Mutex<crate::warm_schedule::Schedule>,
    pub(crate) status: Mutex<Dashboard>,
}

impl App {
    pub(crate) fn apply_capacity(&self, settings: CapacitySettings, worker: Option<&Worker>) {
        let limits = settings.effective(worker.and_then(Worker::engine_capacity));
        self.active.resize(limits.active_requests);
        self.admission.resize(limits.total_requests);
        self.replay_budget.resize(settings.replay_bytes());
    }

    pub(crate) fn set_ready(&self, worker: Option<Arc<Worker>>) {
        let settings = self.capacity.lock().unwrap();
        self.apply_capacity(*settings, worker.as_deref());
        self.ready.send_replace(worker);
    }

    pub(crate) fn clear_ready_if(&self, matches: impl FnOnce(&Arc<Worker>) -> bool) {
        let settings = self.capacity.lock().unwrap();
        if self.ready.send_if_modified(|ready| {
            if ready.as_ref().is_some_and(matches) {
                ready.take();
                true
            } else {
                false
            }
        }) {
            self.apply_capacity(*settings, None);
        }
    }

    pub(crate) fn serving_context(&self) -> Option<u32> {
        self.ready.borrow().as_deref().and_then(Worker::context)
    }

    pub(crate) fn inference_limits(&self) -> crate::inference::Limits {
        let capacity = self.capacity.lock().unwrap();
        self.inference.lock().unwrap().limits(capacity.worker)
    }

    pub(crate) fn scheduled_worker(&self) -> bool {
        self.scheduled_worker_at(jiff::Timestamp::now())
    }

    fn scheduled_worker_at(&self, now: jiff::Timestamp) -> bool {
        !self.paused.load(Ordering::Acquire)
            && !self.budget.borrow().blocked()
            && self.warm_schedule.lock().unwrap().status(now).active
    }

    pub(crate) fn needs_worker(&self) -> bool {
        let budget_blocked = self.budget.borrow().blocked();
        !budget_blocked
            && (self.demand.load(Ordering::Acquire) > 0
                || self.scheduled_worker()
                || (!self.paused.load(Ordering::Acquire) && self.startup_warm_active()))
    }

    pub(crate) fn startup_warm_active(&self) -> bool {
        self.startup_warm_deadline()
            .is_some_and(|deadline| deadline > tokio::time::Instant::now())
    }

    pub(crate) fn startup_warm_deadline(&self) -> Option<tokio::time::Instant> {
        self.startup_warm
            .lock()
            .unwrap()
            .map(|warm| warm.deadline(*self.startup_warm_secs.lock().unwrap()))
    }

    pub(crate) fn current_worker_id(&self) -> Option<Uuid> {
        self.slot
            .lock()
            .unwrap()
            .as_ref()
            .filter(|slot| !slot.record.staging)
            .map(|slot| slot.record.id)
            .or_else(|| {
                self.candidate
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|slot| slot.record.id)
            })
            .or_else(|| self.draining.lock().unwrap().keys().next().copied())
    }

    pub(crate) fn with_connectable_slot<T>(
        &self,
        id: Uuid,
        f: impl FnOnce(Option<&mut Slot>) -> T,
    ) -> T {
        let mut active = self.slot.lock().unwrap();
        if let Some(slot) = active.as_mut().filter(|slot| slot.record.id == id) {
            return f(Some(slot));
        }
        let mut candidate = self.candidate.lock().unwrap();
        f(candidate.as_mut().filter(|slot| slot.record.id == id))
    }
}

#[derive(Default, Clone, Serialize)]
pub(crate) struct Dashboard {
    pub(crate) state: String,
    pub(crate) detail: Option<String>,
    pub(crate) retry_at_ms: Option<i64>,
    pub(crate) offers: Vec<DashboardOffer>,
    pub(crate) offers_updated_at: Option<u64>,
    pub(crate) placement: Option<Value>,
    #[serde(skip)]
    pub(crate) attempts: Vec<String>,
    pub(crate) staging: Option<StagingStatus>,
}

#[derive(Clone, Serialize, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct DashboardOffer {
    gpu_hour_microusd: u64,
    provider: &'static str,
    project: Option<String>,
    penalty_percent: u32,
    region: String,
    gpu: String,
    platform: String,
    preset: Option<String>,
    vram_gb_per_gpu: Option<u32>,
    exclusion: Option<OfferExclusion>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct StagingStatus {
    pub(crate) step: StageStep,
    pub(crate) transfer: Option<StageTransfer>,
    pub(crate) started_at: u64,
    pub(crate) updated_at: u64,
    pub(crate) failure: Option<String>,
    pub(crate) phases: Vec<StagingPhase>,
    pub(crate) disk_gib: Option<i64>,
    pub(crate) cpu_preset: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct StagingPhase {
    step: StageStep,
    transfer: Option<StageTransfer>,
    started_at: u64,
    finished_at: Option<u64>,
    failed: bool,
}

impl Dashboard {
    pub(crate) fn update_offers(&mut self, provider: &'static str, inventory: &Inventory) {
        self.offers_updated_at = Some(crate::store::now());
        self.offers = inventory
            .placements
            .iter()
            .map(|placement| {
                let offer = &placement.offer;
                DashboardOffer {
                    gpu_hour_microusd: offer.gpu_hour_microusd,
                    provider,
                    project: Some(offer.project_id.clone()),
                    penalty_percent: 0,
                    region: offer.region.clone(),
                    gpu: offer.gpu.clone(),
                    platform: offer.platform.clone(),
                    preset: Some(offer.preset.clone()),
                    vram_gb_per_gpu: Some(offer.vram_gb_per_gpu),
                    exclusion: None,
                }
            })
            .chain(
                inventory
                    .excluded_offers
                    .iter()
                    .map(|offer| DashboardOffer {
                        gpu_hour_microusd: offer.gpu_hour_microusd,
                        provider,
                        project: None,
                        penalty_percent: 0,
                        region: offer.region.clone(),
                        gpu: offer.gpu.clone(),
                        platform: offer.platform.clone(),
                        preset: None,
                        vram_gb_per_gpu: None,
                        exclusion: Some(offer.reason),
                    }),
            )
            .collect();
        self.offers.sort_unstable();
        self.offers.dedup();
    }

    pub(crate) fn sort_offers(
        &mut self,
        scores: &crate::gpu_scores::Scores,
        penalties: &Penalties,
    ) {
        for offer in &mut self.offers {
            offer.penalty_percent = offer
                .project
                .as_deref()
                .zip(offer.preset.as_deref())
                .map(|(project, preset)| {
                    penalties.get(project, &offer.region, &offer.platform, preset)
                })
                .unwrap_or_default();
        }
        self.offers.sort_by(|a, b| {
            a.exclusion
                .is_some()
                .cmp(&b.exclusion.is_some())
                .then_with(|| {
                    if a.exclusion.is_some() {
                        a.cmp(b)
                    } else {
                        fn order(offer: &DashboardOffer) -> crate::gpu_scores::OfferOrder<'_> {
                            crate::gpu_scores::OfferOrder {
                                platform: &offer.platform,
                                price: offer.gpu_hour_microusd,
                                project: offer.project.as_deref().unwrap_or_default(),
                                region: &offer.region,
                                preset: offer.preset.as_deref().unwrap_or_default(),
                                penalty_percent: offer.penalty_percent,
                            }
                        }
                        scores.compare_offers(&order(a), &order(b))
                    }
                })
        });
    }

    pub(crate) fn staging_step(&mut self, step: StageStep, transfer: Option<StageTransfer>) {
        let now = crate::store::now();
        let status = self.staging.get_or_insert_with(|| StagingStatus {
            step,
            transfer: None,
            started_at: now,
            updated_at: now,
            failure: None,
            phases: Vec::new(),
            disk_gib: None,
            cpu_preset: None,
        });
        if status.step != step || status.phases.is_empty() {
            if let Some(previous) = status.phases.last_mut() {
                previous.finished_at.get_or_insert(now);
            }
            if step != StageStep::Ready {
                tracing::info!(?step, "artifact staging phase started");
                status.phases.push(StagingPhase {
                    step,
                    transfer,
                    started_at: now,
                    finished_at: None,
                    failed: false,
                });
            }
        } else if let Some(phase) = status.phases.last_mut() {
            phase.transfer = transfer;
        }
        status.step = step;
        status.transfer = transfer;
        status.updated_at = now;
    }

    pub(crate) fn staging_failure(&mut self, error: String, phase_failed: bool) {
        if let Some(status) = &mut self.staging {
            let now = crate::store::now();
            if phase_failed && let Some(phase) = status.phases.last_mut() {
                phase.finished_at.get_or_insert(now);
                phase.failed = true;
            }
            status.failure = Some(error);
            status.updated_at = now;
        }
    }

    #[cfg(test)]
    pub(crate) fn finish_staging_phase(&mut self) {
        if let Some(status) = &mut self.staging {
            let now = crate::store::now();
            if let Some(phase) = status.phases.last_mut() {
                phase.finished_at.get_or_insert(now);
            }
            status.updated_at = now;
        }
    }
}

pub(crate) fn record_spot(result: anyhow::Result<()>) {
    if let Err(error) = result {
        tracing::warn!(%error, "could not record spot worker history");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn staging_keeps_final_transfer_and_failed_phase_after_cleanup() {
        let mut dashboard = Dashboard::default();
        let transfer = StageTransfer {
            bytes: 42,
            total_bytes: 100,
            files: 1,
            total_files: 2,
            verified_bytes: 42,
            reused_bytes: 42,
            reused_files: 1,
        };
        dashboard.staging_step(StageStep::UploadArtifacts, None);
        dashboard.staging_step(StageStep::UploadArtifacts, Some(transfer));
        dashboard.staging_failure("publish failed".into(), true);
        dashboard.staging_step(StageStep::ReleaseVm, None);
        dashboard.finish_staging_phase();
        let status = dashboard.staging.unwrap();
        assert_eq!(status.phases.len(), 2);
        assert!(status.phases[0].failed);
        assert_eq!(status.phases[0].transfer.unwrap().reused_bytes, 42);
        assert!(status.phases[1].finished_at.is_some());
        assert!(!status.phases[1].failed);
    }

    #[test]
    fn manual_pause_overrides_warm_schedule() {
        let dir = crate::tests::TestDir::new();
        let app = crate::tests::app(&dir);
        let settings: crate::warm_schedule::ScheduleSettings = serde_json::from_value(
            serde_json::json!({"enabled":true, "timezone":"Europe/Amsterdam",
                "weekdays":[1,2,3,4,5], "start":"08:00", "end":"18:00"}),
        )
        .unwrap();
        app.store
            .put(crate::warm_schedule::SETTING, &settings)
            .unwrap();
        *app.warm_schedule.lock().unwrap() = app
            .store
            .get::<crate::warm_schedule::ScheduleSettings>(crate::warm_schedule::SETTING)
            .unwrap()
            .unwrap()
            .build()
            .unwrap();
        let monday = "2026-03-30T06:00:00Z".parse().unwrap();
        assert!(app.scheduled_worker_at(monday));
        app.paused.store(true, Ordering::Release);
        assert!(!app.scheduled_worker_at(monday));
        app.demand.store(1, Ordering::Release);
        assert!(app.needs_worker());
    }

    #[test]
    fn an_existing_release_only_records_phases_that_ran() {
        let mut dashboard = Dashboard::default();
        dashboard.staging_step(StageStep::PrepareBucket, None);
        dashboard.staging_step(StageStep::CheckRelease, None);
        dashboard.staging_step(StageStep::Ready, None);
        let status = dashboard.staging.unwrap();
        assert_eq!(status.step, StageStep::Ready);
        assert_eq!(status.phases.len(), 2);
        assert!(
            status
                .phases
                .iter()
                .all(|phase| phase.finished_at.is_some())
        );
    }
}
