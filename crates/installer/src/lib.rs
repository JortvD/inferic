pub mod bootstrap;
mod signing;
mod staging;

pub use signing::ArtifactStore;
pub use staging::{Staging, StagingConnection, StagingEvent, StagingReporter, staging_channel};

use anyhow::{Context, Result, ensure};
use inferic_nebius::{
    Settings,
    nebius::{self, Nebius, NebiusProject},
};
use inferic_provider::{Inventory, Placement, Provider};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Install {
    pub credentials: String,
    pub anchor_project: String,
    pub bucket_project: String,
    pub s3_access_key: String,
    pub s3_secret_key: String,
    pub max_gpu_hour_cents: u32,
}

pub struct Cloud {
    pub provider: Arc<dyn Provider>,
    pub artifacts: ArtifactStore,
    pub bucket_project: String,
}

pub const MINIMUM_VRAM_GB: u32 = 80;
pub const BOOT_DISK_GIB: i64 = 256;
pub const CONTEXT_LIMIT: u32 = 65_536;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectDiscovery {
    pub credentials: String,
    #[serde(default)]
    pub anchor_project: String,
}

#[derive(Serialize)]
pub struct DiscoveredProjects {
    pub service_account_id: String,
    pub anchor_project: String,
    pub projects: Vec<NebiusProject>,
}

fn client(owner: Uuid, anchor: String, cap: u32, credentials: &str) -> Result<Nebius> {
    let credentials = nebius::Credentials::from_file(credentials)
        .context("upload a Nebius service-account authorized-key credentials JSON file")?;
    Ok(Nebius::new(
        owner,
        Settings {
            project_id: anchor,
            allowed_regions: Vec::new(),
            allowed_platforms: nebius::WORKER_PLATFORMS
                .iter()
                .map(|platform| (*platform).into())
                .collect(),
            excluded_projects: Vec::new(),
            max_gpu_hour_cents: cap,
        },
        credentials,
    )?)
}

pub async fn discover(owner: Uuid, input: ProjectDiscovery) -> Result<DiscoveredProjects> {
    let anchor = input.anchor_project.trim();
    ensure!(
        anchor.is_empty() || nebius::id_has_prefix(anchor, "project-"),
        "the project ID must start with project-"
    );
    let mut provider = client(owner, anchor.into(), 0, &input.credentials)?;
    let anchor_project = provider.discover_anchor().await.context(
        "could not find a project for this key; enter an existing project ID and try again",
    )?;
    let projects = provider.projects().await.context(
        "could not list projects; check the service account's tenant project-listing permissions",
    )?;
    Ok(DiscoveredProjects {
        service_account_id: provider.service_account_id().into(),
        anchor_project,
        projects,
    })
}

impl Cloud {
    pub async fn connect(owner: Uuid, input: Install) -> Result<Self> {
        ensure!(
            input.max_gpu_hour_cents > 0
                && !input.s3_access_key.is_empty()
                && !input.s3_secret_key.is_empty(),
            "an hourly cap and Object Storage access key pair are required"
        );
        ensure!(
            nebius::id_has_prefix(&input.anchor_project, "project-")
                && nebius::id_has_prefix(&input.bucket_project, "project-"),
            "invalid project ID"
        );
        let provider = client(
            owner,
            input.anchor_project,
            input.max_gpu_hour_cents,
            &input.credentials,
        )?;
        let projects = provider
            .projects()
            .await
            .context("list projects in the Nebius tenant")?;
        let region = projects
            .into_iter()
            .find(|project| project.id == input.bucket_project)
            .context("bucket project is not visible in this tenant")?
            .region;
        ensure!(
            region
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "invalid bucket region"
        );
        Ok(Self {
            provider: Arc::new(provider),
            artifacts: ArtifactStore::new(
                format!("inferic-{}", owner.simple()),
                region.clone(),
                nebius::storage_host(&region),
                input.s3_access_key,
                input.s3_secret_key,
            )?,
            bucket_project: input.bucket_project,
        })
    }

    pub async fn inventory(&self) -> Result<Inventory> {
        let mut inventory = self.provider.inventory(MINIMUM_VRAM_GB).await?;
        Placement::rank(&mut inventory.placements);
        Ok(inventory)
    }
}
