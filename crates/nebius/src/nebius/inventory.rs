use super::{Nebius, market};
use anyhow::{Context, ensure};
use futures::{StreamExt, stream};
use inferic_provider::{Inventory, Placement, ProjectStatus};

impl Nebius {
    pub(super) async fn scan_inventory(&self, minimum_vram_gb: u32) -> anyhow::Result<Inventory> {
        let (projects, prices) = tokio::try_join!(self.projects(), market::current())?;
        let cap = u64::from(self.settings.max_gpu_hour_cents) * 10_000;
        let mut checks = stream::iter(projects.into_iter().filter(|project| project.enabled))
            .map(|project| {
                let prices = &prices;
                async move {
                    let quote = prices
                        .iter()
                        .filter(|price| {
                            price.region == project.region
                                && (self.settings.allowed_platforms.is_empty()
                                    || self.settings.allowed_platforms.contains(&price.platform))
                                && price.microusd > 0
                        })
                        .min_by_key(|price| (price.microusd, price.platform.as_str()));
                    let mut status = ProjectStatus {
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
                        let scoped = self.clone().with_project(&project.id)?;
                        let (offers, subnets) = tokio::try_join!(
                            scoped.project_offers(&project.id, &project.region, prices),
                            scoped.subnets()
                        )?;
                        let subnet = subnets.first().context("no usable subnet")?.id.clone();
                        let mut offers = offers
                            .into_iter()
                            .filter(|offer| offer.supports_worker(minimum_vram_gb))
                            .map(|offer| Placement {
                                offer,
                                subnet_id: subnet.clone(),
                            })
                            .collect::<Vec<_>>();
                        ensure!(
                            !offers.is_empty(),
                            "no compatible single-GPU spot preset under the hourly cap"
                        );
                        Placement::rank(&mut offers);
                        Ok::<_, anyhow::Error>(offers)
                    }
                    .await;
                    let offers = match result {
                        Ok(offers) => {
                            let best = &offers[0].offer;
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
        Ok(Inventory {
            placements: eligible,
            projects: statuses,
        })
    }
}

/// Platforms whose stock CUDA images support this worker.
pub const WORKER_PLATFORMS: &[&str] = &[
    "gpu-h200-sxm",
    "gpu-h100-sxm",
    "gpu-rtx6000",
    "gpu-rtx6000-a",
];

#[cfg(test)]
mod tests {
    #[test]
    fn ranks_compatible_gpu_types_and_regions_below_the_cap() {
        use crate::Settings;
        use inferic_provider::{Offer, Placement};
        let settings = Settings {
            project_id: "project-anchor".into(),
            allowed_regions: Vec::new(),
            allowed_platforms: super::WORKER_PLATFORMS
                .iter()
                .map(|platform| (*platform).into())
                .collect(),
            excluded_projects: Vec::new(),
            max_gpu_hour_cents: 25,
        };
        let mut candidates = [
            (
                "project-europe",
                "eu-west1",
                "gpu-h200-sxm",
                200_000,
                141,
                1,
            ),
            (
                "project-over-cap",
                "eu-north1",
                "gpu-h100-sxm",
                250_001,
                80,
                1,
            ),
            (
                "project-america",
                "us-central1",
                "gpu-h200-sxm",
                125_000,
                141,
                1,
            ),
            (
                "project-america",
                "us-central1",
                "gpu-rtx6000",
                100_000,
                96,
                1,
            ),
            ("project-uk", "uk-south2", "gpu-rtx6000-a", 99_000, 96, 1),
            ("project-north", "eu-north1", "gpu-h100-sxm", 125_000, 80, 1),
            ("project-small", "eu-north1", "gpu-h100-sxm", 40_000, 64, 1),
            ("project-unpriced", "eu-north1", "gpu-h100-sxm", 0, 80, 1),
            ("project-multi", "eu-north1", "gpu-h100-sxm", 40_000, 80, 8),
            ("project-other", "eu-north1", "gpu-b200-sxm", 40_000, 180, 1),
        ]
        .into_iter()
        .map(
            |(project_id, region, platform, quote, vram, count)| Placement {
                offer: Offer {
                    project_id: project_id.into(),
                    region: region.into(),
                    gpu_hour_microusd: quote,
                    platform: platform.into(),
                    preset: format!("{count}gpu"),
                    gpu: platform.into(),
                    count,
                    vram_gb_per_gpu: vram,
                },
                subnet_id: "vpcsubnet-test".into(),
            },
        )
        .collect::<Vec<_>>();
        candidates.retain(|entry| settings.allows(&entry.offer) && entry.offer.supports_worker(80));
        Placement::rank(&mut candidates);
        assert_eq!(
            candidates
                .iter()
                .map(|entry| (
                    entry.offer.project_id.as_str(),
                    entry.offer.platform.as_str()
                ))
                .collect::<Vec<_>>(),
            [
                ("project-uk", "gpu-rtx6000-a"),
                ("project-america", "gpu-rtx6000"),
                ("project-america", "gpu-h200-sxm"),
                ("project-north", "gpu-h100-sxm"),
                ("project-europe", "gpu-h200-sxm"),
            ]
        );
    }
}
