use crate::{
    metrics::LiveMetrics,
    store::Store,
    worker::{Slot, Worker},
};
use inferic_artifacts::Manifest;
use inferic_installer::Installation;
use inferic_protocol::{StageStep, Transfer};
use inferic_provider::ProjectStatus;
use serde::Serialize;
use serde_json::Value;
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
    pub(crate) gateway_key: String,
    pub(crate) encryption_key: [u8; 32],
    pub(crate) origin: String,
    pub(crate) owner: Uuid,
    pub(crate) installed: tokio::sync::Mutex<Option<Arc<Installation>>>,
    pub(crate) slot: Mutex<Option<Slot>>,
    pub(crate) ready: watch::Sender<Option<Arc<Worker>>>,
    pub(crate) manifest: Mutex<Option<Manifest>>,
    pub(crate) demand: AtomicUsize,
    pub(crate) wake: Notify,
    pub(crate) admission: Arc<Semaphore>,
    pub(crate) active: Arc<Semaphore>,
    pub(crate) paused: AtomicBool,
    pub(crate) installing: AtomicBool,
    pub(crate) staging_requested: AtomicBool,
    pub(crate) idle_secs: Mutex<u64>,
    pub(crate) status: Mutex<Dashboard>,
}

#[derive(Default, Clone, Serialize)]
pub(crate) struct Dashboard {
    pub(crate) state: String,
    pub(crate) detail: Option<String>,
    pub(crate) projects: Vec<ProjectStatus>,
    pub(crate) placement: Option<Value>,
    pub(crate) attempts: Vec<String>,
    pub(crate) phases: Vec<Value>,
    pub(crate) staging: Option<StagingStatus>,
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
