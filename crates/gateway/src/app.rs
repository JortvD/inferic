use crate::{
    metrics::LiveMetrics,
    store::Store,
    worker::{Slot, Worker},
};
use inferic_artifacts::Manifest;
use inferic_installer::Installation;
use inferic_protocol::{StageStep, Transfer};
use inferic_provider::Placement;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize},
};
use tokio::sync::{Notify, Semaphore, watch};
use uuid::Uuid;

pub(crate) type Shared = Arc<App>;
pub(crate) struct App {
    pub(crate) store: Store,
    pub(crate) metrics: LiveMetrics,
    pub(crate) encryption_key: [u8; 32],
    pub(crate) origin: String,
    pub(crate) owner: Uuid,
    pub(crate) installed: tokio::sync::Mutex<Option<Arc<Installation>>>,
    pub(crate) checkpoint_keys: Mutex<HashMap<Uuid, crate::worker::CheckpointAccessState>>,
    pub(crate) slot: Mutex<Option<Slot>>,
    pub(crate) draining: Mutex<Option<Slot>>,
    pub(crate) ready: watch::Sender<Option<Arc<Worker>>>,
    pub(crate) manifest: Mutex<Option<Manifest>>,
    pub(crate) demand: AtomicUsize,
    pub(crate) wake: Notify,
    pub(crate) admission: Arc<Semaphore>,
    pub(crate) active: Arc<Semaphore>,
    pub(crate) paused: AtomicBool,
    pub(crate) installing: AtomicBool,
    pub(crate) checkpoints_ready: AtomicBool,
    pub(crate) staging_requested: AtomicBool,
    pub(crate) idle_secs: Mutex<u64>,
    pub(crate) status: Mutex<Dashboard>,
}

#[derive(Default, Clone, Serialize)]
pub(crate) struct Dashboard {
    pub(crate) state: String,
    pub(crate) detail: Option<String>,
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
    region: String,
    gpu: String,
    platform: String,
    preset: String,
    vram_gb_per_gpu: u32,
}

#[derive(Clone, Serialize)]
pub(crate) struct StagingStatus {
    pub(crate) step: StageStep,
    pub(crate) transfer: Option<Transfer>,
    pub(crate) started_at: u64,
    pub(crate) updated_at: u64,
    pub(crate) failure: Option<String>,
}

impl Dashboard {
    pub(crate) fn update_offers(&mut self, provider: &'static str, placements: &[Placement]) {
        self.offers_updated_at = Some(crate::store::now());
        self.offers = placements
            .iter()
            .map(|placement| {
                let offer = &placement.offer;
                DashboardOffer {
                    gpu_hour_microusd: offer.gpu_hour_microusd,
                    provider,
                    region: offer.region.clone(),
                    gpu: offer.gpu.clone(),
                    platform: offer.platform.clone(),
                    preset: offer.preset.clone(),
                    vram_gb_per_gpu: offer.vram_gb_per_gpu,
                }
            })
            .collect();
        self.offers.sort_unstable();
        self.offers.dedup();
    }

    pub(crate) fn staging_step(&mut self, step: StageStep, transfer: Option<Transfer>) {
        let now = crate::store::now();
        let previous = self.staging.as_ref();
        self.staging = Some(StagingStatus {
            step,
            transfer,
            started_at: previous.map_or(now, |status| status.started_at),
            updated_at: now,
            failure: previous.and_then(|status| status.failure.clone()),
        });
    }
}

pub(crate) fn record_spot(result: anyhow::Result<()>) {
    if let Err(error) = result {
        tracing::warn!(%error, "could not record spot worker history");
    }
}
