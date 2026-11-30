use crate::artifacts::Bucket;
use anyhow::{Context, Result, ensure};
use inferic::{
    nebius::{self, Nebius},
    provider::{Offer, Settings},
};
use serde::{Deserialize, Serialize};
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
    pub provider: Nebius,
    pub bucket: Bucket,
    pub bucket_project: String,
    pub s3_access_key: String,
    pub s3_secret_key: zeroize::Zeroizing<String>,
}

#[derive(Clone, Serialize)]
pub struct ProjectOffer {
    pub project: String,
    pub region: String,
    pub quote: Option<u64>,
    pub gpu: Option<String>,
    pub diagnostic: Option<String>,
}

pub const PLATFORMS: &[&str] = &[
    "gpu-h200-sxm",
    "gpu-h100-sxm",
    "gpu-rtx6000",
    "gpu-rtx6000-a",
];
pub const MINIMUM_VRAM_GB: u32 = 80;
pub const BOOT_DISK_GIB: i64 = 256;
pub const CONTEXT_LIMIT: u32 = 65_536;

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
        let provider = Nebius::new(
            owner,
            Settings {
                project_id: input.anchor_project,
                allowed_regions: Vec::new(),
                allowed_platforms: PLATFORMS
                    .iter()
                    .map(|platform| (*platform).into())
                    .collect(),
                excluded_projects: Vec::new(),
                max_gpu_hour_cents: input.max_gpu_hour_cents,
                preferred_gpu: None,
            },
            nebius::Credentials::from_file(&input.credentials)?,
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
            provider,
            bucket: Bucket {
                name: format!("inferic-{}", owner.simple()),
                region,
            },
            bucket_project: input.bucket_project,
            s3_access_key: input.s3_access_key,
            s3_secret_key: zeroize::Zeroizing::new(input.s3_secret_key),
        })
    }

    pub async fn offers(&self) -> Result<(Vec<(Offer, String)>, Vec<ProjectOffer>)> {
        let (projects, prices) =
            tokio::try_join!(self.provider.projects(), nebius::market::current())?;
        let mut eligible = Vec::new();
        let mut statuses = Vec::new();
        let cap = u64::from(self.provider.max_gpu_hour_cents()) * 10_000;
        for project in projects {
            let quote = prices
                .iter()
                .filter(|price| {
                    price.region == project.region
                        && PLATFORMS.contains(&price.platform.as_str())
                        && price.microusd > 0
                })
                .min_by_key(|price| (price.microusd, price.platform.as_str()));
            let mut status = ProjectOffer {
                project: project.id.clone(),
                region: project.region.clone(),
                quote: quote.map(|price| price.microusd),
                gpu: quote.map(|price| price.gpu.clone()),
                diagnostic: None,
            };
            let result = async {
                let quote = quote.context("no current quote for a supported spot GPU")?;
                ensure!(
                    quote.microusd <= cap,
                    "all supported spot quotes exceed the hourly cap"
                );
                let scoped = self.provider.clone().with_project(&project.id)?;
                let (offers, subnets) = tokio::try_join!(
                    scoped.project_offers(&project.id, &project.region, &prices),
                    scoped.subnets()
                )?;
                let subnet = subnets.first().context("no usable subnet")?.id.clone();
                let mut offers = offers
                    .into_iter()
                    .filter(eligible_offer)
                    .map(|offer| (offer, subnet.clone()))
                    .collect::<Vec<_>>();
                ensure!(
                    !offers.is_empty(),
                    "no compatible single-GPU spot preset under the hourly cap"
                );
                rank(&mut offers);
                Ok::<_, anyhow::Error>(offers)
            }
            .await;
            match result {
                Ok(offers) => {
                    let (best, _) = &offers[0];
                    status.quote = Some(best.gpu_hour_microusd);
                    status.gpu = Some(best.gpu.clone());
                    eligible.extend(offers);
                }
                Err(error) => status.diagnostic = Some(error.to_string()),
            }
            statuses.push(status);
        }
        rank(&mut eligible);
        Ok((eligible, statuses))
    }
}

pub fn eligible_offer(offer: &Offer) -> bool {
    PLATFORMS.contains(&offer.platform.as_str())
        && offer.count == 1
        && offer.vram_gb_per_gpu >= MINIMUM_VRAM_GB
        && offer.gpu_hour_microusd > 0
}

pub fn rank(offers: &mut [(Offer, String)]) {
    offers.sort_by(|(a, _), (b, _)| {
        (a.gpu_hour_microusd, &a.project_id, &a.platform, &a.preset).cmp(&(
            b.gpu_hour_microusd,
            &b.project_id,
            &b.platform,
            &b.preset,
        ))
    });
}

pub fn user_data(origin: &str, id: Uuid, token: &str, mode: &str) -> String {
    format!(
        r#"#!/bin/bash
set -eu
umask 077
install -d /opt/inferic
curl -fsS --retry 5 --retry-all-errors -H 'Authorization: Bearer {token}' \
  '{origin}/worker/{id}/files/inferic' -o /opt/inferic/inferic
chmod 700 /opt/inferic/inferic
cat > /opt/inferic/config.json <<'INFERIC_CONFIG'
{}
INFERIC_CONFIG
if ! command -v docker >/dev/null; then
  apt-get update -qq
  apt-get install -y docker.io
fi
if [ "{mode}" = stage ] && ! command -v patch >/dev/null; then
  apt-get update -qq
  apt-get install -y patch
fi
status=0
/opt/inferic/inferic worker || status=$?
shutdown -h now
exit "$status"
"#,
        serde_json::json!({
            "origin": origin, "id": id, "token": token, "mode": mode, "release": crate::artifacts::RELEASE,
            "image": crate::artifacts::IMAGE, "model": crate::artifacts::MODEL, "revision": crate::artifacts::REVISION,
            "context": CONTEXT_LIMIT,
        })
    )
}
