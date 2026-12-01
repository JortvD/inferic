use crate::{ArtifactStore, Installation};
use anyhow::{Context, Result, ensure};
use inferic_nebius::{self as nebius, Nebius, NebiusProject, Settings};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct NebiusSetup {
    pub credentials: String,
    pub anchor_project: String,
    pub bucket_project: String,
    pub s3_access_key: String,
    pub s3_secret_key: String,
    pub max_gpu_hour_cents: u32,
    #[serde(default)]
    pub allowed_regions: Vec<String>,
}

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

fn client(
    owner: Uuid,
    anchor: String,
    cap: u32,
    regions: Vec<String>,
    credentials: &str,
) -> Result<Nebius> {
    let credentials = nebius::Credentials::from_file(credentials)
        .context("upload a Nebius service-account authorized-key credentials JSON file")?;
    Ok(Nebius::new(
        owner,
        Settings {
            project_id: anchor,
            allowed_regions: regions,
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
    let mut provider = client(owner, anchor.into(), 0, Vec::new(), &input.credentials)?;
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

pub async fn connect(owner: Uuid, input: NebiusSetup) -> Result<Installation> {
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
    let provider = placement_provider(owner, &input)?;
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
    Ok(Installation {
        provider: Arc::new(provider),
        artifacts: Arc::new(ArtifactStore::new(
            format!("inferic-{}", owner.simple()),
            region.clone(),
            nebius::storage_host(&region),
            input.s3_access_key,
            input.s3_secret_key,
        )?),
        bucket_project: input.bucket_project,
    })
}

pub fn placement_provider(owner: Uuid, input: &NebiusSetup) -> Result<Nebius> {
    client(
        owner,
        input.anchor_project.clone(),
        input.max_gpu_hour_cents,
        input.allowed_regions.clone(),
        &input.credentials,
    )
}
