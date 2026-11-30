use std::{future::Future, pin::Pin};

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::nebius;

pub type Request<'a, T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send + 'a>>;

#[derive(Clone, Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error(
        "Nebius denied access to a project resource. Check that the service account has access to the selected project."
    )]
    Access,
    #[error(
        "Nebius rejected the service-account login. Check that the authorized key ID belongs to this service account and matches the current Inferic setup."
    )]
    CredentialsRejected,
    #[error("The requested cloud resource was not found.")]
    Missing,
    #[error("Nebius is temporarily unavailable. Try again.")]
    Unavailable,
    #[error("Nebius rejected the request.")]
    Rejected,
    #[error(
        "Nebius {stage} did not finish before the polling deadline. Operation {id}. Retry to reconcile the existing operation."
    )]
    OperationPending { stage: &'static str, id: String },
    #[error(
        "Object Storage bucket {bucket} in project {project} belongs to a different installation."
    )]
    BucketOwnership { bucket: String, project: String },
    #[error(
        "Object Storage bucket {bucket} in project {project} uses {actual}. Select Enhanced Throughput for the existing bucket, then retry."
    )]
    BucketStorageClass {
        bucket: String,
        project: String,
        actual: &'static str,
    },
    #[error("No compatible staging VM in project {project} ({region}). {reason}")]
    StagingVmUnavailable {
        project: String,
        region: String,
        reason: &'static str,
    },
    #[error("The selected spot price is ${:.6} per GPU-hour, above the ${:.2} cap.", *.hourly_microusd as f64 / 1_000_000.0, *.cap_cents as f64 / 100.0)]
    Price {
        hourly_microusd: u64,
        cap_cents: u32,
    },
    #[error(
        "The selected GPU offer is no longer listed as compatible preemptible capacity in this project."
    )]
    OfferUnavailable,
    #[error("This provider configuration is invalid.")]
    Invalid,
    #[error("{0}")]
    Nebius(Box<nebius::Diagnostic>),
}

impl From<nebius::Diagnostic> for Error {
    fn from(diagnostic: nebius::Diagnostic) -> Self {
        Self::Nebius(Box::new(diagnostic))
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub project_id: String,
    pub allowed_regions: Vec<String>,
    pub allowed_platforms: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_projects: Vec<String>,
    pub max_gpu_hour_cents: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_gpu: Option<GpuPreference>,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum GpuPreference {
    #[serde(rename = "rtx_pro_6000")]
    RtxPro6000,
    H100,
    H200,
    B200,
    B300,
}

impl GpuPreference {
    pub fn matches(self, platform: &str) -> bool {
        match self {
            Self::RtxPro6000 => matches!(platform, "gpu-rtx6000" | "gpu-rtx6000-a"),
            Self::H100 => platform == "gpu-h100-sxm",
            Self::H200 => platform == "gpu-h200-sxm",
            Self::B200 => matches!(platform, "gpu-b200-sxm" | "gpu-b200-sxm-a"),
            Self::B300 => platform == "gpu-b300-sxm",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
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

impl Settings {
    pub fn allows_region(&self, region: &str) -> bool {
        self.allowed_regions.is_empty()
            || self
                .allowed_regions
                .iter()
                .any(|entry| entry == region || (entry == "eu-*" && region.starts_with("eu-")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn european_region_prefix_includes_iceland_and_explicit_regions_can_expand_it() {
        let mut settings = Settings {
            project_id: "project-test".into(),
            allowed_regions: vec!["eu-*".into()],
            allowed_platforms: Vec::new(),
            excluded_projects: Vec::new(),
            max_gpu_hour_cents: 150,
            preferred_gpu: None,
        };
        assert!(settings.allows_region("eu-south1"));
        assert!(settings.allows_region("eu-north2"));
        assert!(!settings.allows_region("uk-south1"));
        assert!(!settings.allows_region("us-central1"));
        settings.allowed_regions.push("uk-south1".into());
        assert!(settings.allows_region("uk-south1"));
    }
}

impl Offer {
    pub fn allowed_by(&self, settings: &Settings) -> bool {
        settings.allows_region(&self.region)
            && (settings.allowed_platforms.is_empty()
                || settings.allowed_platforms.contains(&self.platform))
            && self.gpu_hour_microusd <= u64::from(settings.max_gpu_hour_cents) * 10_000
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
pub struct Launch {
    pub project_id: Option<String>,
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

pub trait Provider: Send + Sync {
    fn list_offers(&self) -> Request<'_, Vec<Offer>>;
    fn create_instance<'a>(&'a self, request: &'a InstanceRequest) -> Request<'a, Instance>;
    fn get_instance(&self, id: Uuid) -> Request<'_, Option<Instance>>;
    fn terminate_instance(&self, id: Uuid) -> Request<'_, bool>;
    fn list_tagged_instances(&self) -> Request<'_, Vec<Uuid>>;
}
