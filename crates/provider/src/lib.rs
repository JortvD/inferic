//! Cloud operations used by the installer and gateway.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::{future::Future, pin::Pin};
use uuid::Uuid;

pub type Request<'a, T> = Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Offer {
    pub project_id: String,
    pub region: String,
    pub platform: String,
    pub preset: String,
    pub gpu: String,
    pub count: u32,
    pub vram_gb_per_gpu: u32,
    pub gpu_hour_microusd: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Launch {
    pub project_id: String,
    pub platform: String,
    pub preset: String,
    pub subnet_id: String,
    pub image_id: String,
}

#[derive(Clone)]
pub struct InstanceRequest {
    pub id: Uuid,
    pub launch: Launch,
    pub cloud_init: String,
    pub boot_disk_gib: i64,
    pub minimum_vram_gb: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Booting,
    Ready,
    Stopped,
    RuntimeError,
    ProvisioningFailed,
}

#[derive(Debug)]
pub struct Instance {
    pub id: String,
    pub status: Status,
    pub diagnostic: Option<String>,
}

#[derive(Debug)]
pub struct ShutdownEvidence {
    pub preempted: bool,
    pub diagnostic: String,
}

#[derive(Clone, Debug)]
pub struct Placement {
    pub offer: Offer,
    pub subnet_id: String,
}

impl Placement {
    pub fn rank(placements: &mut [Self]) {
        placements.sort_by(|a, b| {
            let a = &a.offer;
            let b = &b.offer;
            (a.gpu_hour_microusd, &a.project_id, &a.platform, &a.preset).cmp(&(
                b.gpu_hour_microusd,
                &b.project_id,
                &b.platform,
                &b.preset,
            ))
        });
    }
}

impl Offer {
    pub fn supports_worker(&self, minimum_vram_gb: u32) -> bool {
        self.count == 1 && self.vram_gb_per_gpu >= minimum_vram_gb && self.gpu_hour_microusd > 0
    }
}

#[derive(Clone, Serialize)]
pub struct ProjectStatus {
    pub project: String,
    pub region: String,
    pub quote: Option<u64>,
    pub gpu: Option<String>,
    pub diagnostic: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OfferExclusion {
    UnsupportedPlatform,
    RegionExcluded,
    AboveHourlyCap,
    NoProject,
    NoEligiblePlacement,
    NoCompatibleImage,
    ImageCheckUnavailable,
}

pub struct ExcludedOffer {
    pub region: String,
    pub platform: String,
    pub gpu: String,
    pub gpu_hour_microusd: u64,
    pub reason: OfferExclusion,
}

#[derive(Clone)]
pub struct MarketQuote {
    pub region: String,
    pub platform: String,
    pub gpu_hour_microusd: u64,
}

#[derive(Default)]
pub struct Inventory {
    pub market_quotes: Vec<MarketQuote>,
    pub placements: Vec<Placement>,
    pub projects: Vec<ProjectStatus>,
    pub excluded_offers: Vec<ExcludedOffer>,
}

/// An authenticated tenant. The adapter normalizes cloud prices to micro-USD per GPU-hour.
pub trait Provider: Send + Sync {
    fn name(&self) -> &'static str;
    fn inventory(&self, minimum_vram_gb: u32) -> Request<'_, Inventory>;
    fn project(&self, id: &str) -> Result<Box<dyn ComputeProject>>;
}

/// Operations scoped to one project. Instance IDs identify resources owned by this installation.
/// Termination is idempotent and returns true after all resources for the instance are released.
pub trait ComputeProject: Send + Sync {
    fn plan_worker<'a>(&'a self, placement: &'a Placement) -> Request<'a, Option<Launch>>;
    fn plan_staging(&self) -> Request<'_, Launch>;
    fn prepare_artifact_bucket<'a>(&'a self, name: &'a str) -> Request<'a, ()>;
    fn start_staging<'a>(&'a self, request: &'a InstanceRequest) -> Request<'a, ()>;
    fn start_worker<'a>(&'a self, request: &'a InstanceRequest) -> Request<'a, Instance>;
    fn get_instance<'a>(
        &'a self,
        id: Uuid,
        provider_id: Option<&'a str>,
    ) -> Request<'a, Option<Instance>>;
    /// Reports whether a known VM has stopped or disappeared without fetching diagnostics.
    fn vm_inactive<'a>(&'a self, id: Uuid, provider_id: &'a str) -> Request<'a, bool>;
    /// Looks for provider evidence associated with a guest shutdown notice for a known VM.
    fn shutdown_evidence<'a>(
        &'a self,
        _provider_id: &'a str,
        _notice_at: i64,
    ) -> Request<'a, Option<ShutdownEvidence>> {
        Box::pin(async { Ok(None) })
    }
    fn terminate_instance<'a>(
        &'a self,
        id: Uuid,
        provider_id: Option<&'a str>,
    ) -> Request<'a, bool>;
}
