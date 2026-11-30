use crate::artifacts::Bucket;
use anyhow::{Context, Result, ensure};
use futures::{StreamExt, stream};
use inferic::{
    nebius::{self, Nebius, NebiusProject},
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
            allowed_platforms: PLATFORMS
                .iter()
                .map(|platform| (*platform).into())
                .collect(),
            excluded_projects: Vec::new(),
            max_gpu_hour_cents: cap,
            preferred_gpu: None,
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
        let cap = u64::from(self.provider.max_gpu_hour_cents()) * 10_000;
        let mut checks = stream::iter(projects)
            .map(|project| {
                let prices = &prices;
                async move {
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
                            scoped.project_offers(&project.id, &project.region, prices),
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
                    let offers = match result {
                        Ok(offers) => {
                            let (best, _) = &offers[0];
                            status.quote = Some(best.gpu_hour_microusd);
                            status.gpu = Some(best.gpu.clone());
                            offers
                        }
                        Err(error) => {
                            status.diagnostic = Some(error.to_string());
                            Vec::new()
                        }
                    };
                    (status, offers)
                }
            })
            .buffer_unordered(8);
        let mut eligible = Vec::new();
        let mut statuses = Vec::new();
        while let Some((status, offers)) = checks.next().await {
            statuses.push(status);
            eligible.extend(offers);
        }
        statuses.sort_unstable_by(|a, b| a.project.cmp(&b.project));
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
    let bootstrap = format!(
        r#"#!/bin/bash
set -eu
umask 077
install -d /opt/inferic
curl -fsS --compressed --retry 5 --retry-all-errors -H 'Authorization: Bearer {token}' \
  '{origin}/worker/{id}/files/inferic' -o /opt/inferic/inferic
chmod 700 /opt/inferic/inferic
cat > /opt/inferic/config.json <<'INFERIC_CONFIG'
{}
INFERIC_CONFIG
if [ "{mode}" = stage ] && ! command -v docker >/dev/null; then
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
    );
    format!(
        "#cloud-config\nwrite_files:\n  - path: /opt/inferic/bootstrap.sh\n    owner: root:root\n    permissions: '0700'\n    content: {}\nruncmd:\n  - [/opt/inferic/bootstrap.sh]\n",
        serde_json::Value::String(bootstrap)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nebius_user_data_runs_a_root_only_bootstrap_from_cloud_config() {
        let user_data = user_data(
            "https://inferic.example.test",
            Uuid::nil(),
            "test-token",
            "stage",
        );
        assert!(user_data.starts_with("#cloud-config\n"));
        assert!(user_data.contains("permissions: '0700'"));
        assert!(user_data.contains("runcmd:\n  - [/opt/inferic/bootstrap.sh]"));
        let script: String = serde_json::from_str(
            user_data
                .lines()
                .find_map(|line| line.strip_prefix("    content: "))
                .unwrap(),
        )
        .unwrap();
        assert!(script.starts_with("#!/bin/bash\n"));
        assert!(script.contains("/opt/inferic/inferic worker"));
        assert!(script.contains("Authorization: Bearer test-token"));
    }
}
