use crate::{Error, Nebius, market};
use anyhow::{Context, ensure};
use futures::{StreamExt, stream};
use inferic_provider::{
    ExcludedOffer, Inventory, Launch, Offer, OfferExclusion, Placement, ProjectStatus,
};
use std::collections::{BTreeMap, HashMap, HashSet};

impl Nebius {
    pub(crate) async fn scan_inventory(&self, minimum_vram_gb: u32) -> anyhow::Result<Inventory> {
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
                        ensure!(
                            self.settings.allows_region(&project.region),
                            "region is outside the configured allowlist"
                        );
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
        drop(checks);
        let mut by_region = BTreeMap::<String, HashSet<String>>::new();
        for placement in &eligible {
            by_region
                .entry(placement.offer.region.clone())
                .or_default()
                .insert(placement.offer.platform.clone());
        }
        let mut checks = stream::iter(by_region)
            .map(|(region, platforms)| async move {
                let available = self.runtime_images(&region, &platforms).await;
                (region, platforms, available)
            })
            .buffer_unordered(8);
        let mut image_exclusions = HashMap::new();
        while let Some((region, platforms, available)) = checks.next().await {
            for platform in platforms {
                let reason = match &available {
                    Ok(images) if images.contains_key(&platform) => continue,
                    Ok(_) => OfferExclusion::NoCompatibleImage,
                    Err(_) => OfferExclusion::ImageCheckUnavailable,
                };
                image_exclusions.insert((region.clone(), platform), reason);
            }
        }
        eligible.retain(|entry| {
            !image_exclusions
                .contains_key(&(entry.offer.region.clone(), entry.offer.platform.clone()))
        });
        for status in statuses
            .iter_mut()
            .filter(|status| status.diagnostic.is_none())
        {
            if let Some(offer) = eligible
                .iter()
                .map(|placement| &placement.offer)
                .find(|offer| offer.project_id == status.project)
            {
                status.quote = Some(offer.gpu_hour_microusd);
                status.gpu = Some(offer.gpu.clone());
            } else {
                status.diagnostic =
                    Some("no compatible CUDA image confirmed for an eligible spot preset".into());
            }
        }
        statuses.sort_unstable_by(|a, b| a.project.cmp(&b.project));
        let excluded_offers = excluded_market_offers(
            &self.settings,
            &prices,
            &eligible,
            &statuses,
            &image_exclusions,
        );
        Ok(Inventory {
            market_quotes: prices
                .into_iter()
                .filter(|price| price.microusd > 0)
                .map(|price| inferic_provider::MarketQuote {
                    region: price.region,
                    platform: price.platform,
                    gpu_hour_microusd: price.microusd,
                })
                .collect(),
            placements: eligible,
            excluded_offers,
            projects: statuses,
        })
    }
}

fn excluded_market_offers(
    settings: &crate::Settings,
    prices: &[market::Price],
    placements: &[Placement],
    projects: &[ProjectStatus],
    image_exclusions: &HashMap<(String, String), OfferExclusion>,
) -> Vec<ExcludedOffer> {
    let eligible: HashSet<_> = placements
        .iter()
        .map(|entry| (entry.offer.region.as_str(), entry.offer.platform.as_str()))
        .collect();
    let regions: HashSet<_> = projects
        .iter()
        .map(|project| project.region.as_str())
        .collect();
    let mut market = BTreeMap::<_, &market::Price>::new();
    for price in prices.iter().filter(|price| price.microusd > 0) {
        let key = (price.region.as_str(), price.platform.as_str());
        market
            .entry(key)
            .and_modify(|previous| {
                if price.microusd > previous.microusd {
                    *previous = price;
                }
            })
            .or_insert(price);
    }

    market
        .into_iter()
        .filter_map(|((region, platform), price)| {
            if eligible.contains(&(region, platform)) {
                return None;
            }
            let reason = if !settings.allowed_platforms.is_empty()
                && !settings.allowed_platforms.contains(&price.platform)
            {
                OfferExclusion::UnsupportedPlatform
            } else if !settings.allows_region(region) {
                OfferExclusion::RegionExcluded
            } else if price.microusd > u64::from(settings.max_gpu_hour_cents) * 10_000 {
                OfferExclusion::AboveHourlyCap
            } else if !regions.contains(region) {
                OfferExclusion::NoProject
            } else {
                image_exclusions
                    .get(&(price.region.clone(), price.platform.clone()))
                    .copied()
                    .unwrap_or(OfferExclusion::NoEligiblePlacement)
            };
            Some(ExcludedOffer {
                region: price.region.clone(),
                platform: price.platform.clone(),
                gpu: price.gpu.clone(),
                gpu_hour_microusd: price.microusd,
                reason,
            })
        })
        .collect()
}

impl Nebius {
    /// Check the exact project, GPU and preset used by the launch.
    pub(crate) async fn validate_launch_offer(
        &self,
        launch: &Launch,
        minimum_vram_gb: u32,
    ) -> Result<Offer, Error> {
        if launch.project_id != self.project_id() {
            return Err(Error::Invalid);
        }
        if self
            .settings
            .excluded_projects
            .contains(&self.settings.project_id)
            || (!self.settings.allowed_platforms.is_empty()
                && !self.settings.allowed_platforms.contains(&launch.platform))
        {
            return Err(Error::OfferUnavailable);
        }
        let (region, prices) = tokio::try_join!(self.check_project(), market::current())?;
        if !self.settings.allows_region(&region) {
            return Err(Error::OfferUnavailable);
        }
        let hourly_microusd = prices
            .iter()
            .filter(|quote| quote.region == region && quote.platform == launch.platform)
            .map(|quote| quote.microusd)
            .max()
            .ok_or(Error::OfferUnavailable)?;
        let cap_cents = self.settings.max_gpu_hour_cents;
        if hourly_microusd > u64::from(cap_cents) * 10_000 {
            return Err(Error::Price {
                hourly_microusd,
                cap_cents,
            });
        }
        self.project_offers(self.project_id(), &region, &prices)
            .await?
            .into_iter()
            .find(|offer| {
                offer.platform == launch.platform
                    && offer.preset == launch.preset
                    && offer.count == 1
                    && offer.vram_gb_per_gpu >= minimum_vram_gb
            })
            .ok_or(Error::OfferUnavailable)
    }

    pub(crate) async fn project_offers(
        &self,
        project: &str,
        region: &str,
        market: &[market::Price],
    ) -> Result<Vec<Offer>, Error> {
        let mut prices = HashMap::<&str, u64>::new();
        for quote in market.iter().filter(|quote| quote.region == region) {
            let price = prices.entry(&quote.platform).or_default();
            *price = (*price).max(quote.microusd);
        }
        let mut results = Vec::new();
        for entry in self.platforms(project).await? {
            let (Some(metadata), Some(spec), Some(status)) =
                (entry.metadata, entry.spec, entry.status)
            else {
                continue;
            };
            let Some(price) = prices.get(metadata.name.as_str()) else {
                continue;
            };
            if !status.allowed_for_preemptibles || spec.gpu_memory_gigabytes <= 0 {
                continue;
            }
            for preset in spec.presets {
                let Some(resources) = preset.resources.filter(|item| item.gpu_count > 0) else {
                    continue;
                };
                let offer = Offer {
                    project_id: project.to_owned(),
                    region: region.to_owned(),
                    platform: metadata.name.clone(),
                    preset: preset.name,
                    gpu: spec.human_readable_name.clone(),
                    count: resources.gpu_count as u32,
                    vram_gb_per_gpu: spec.gpu_memory_gigabytes as u32,
                    gpu_hour_microusd: *price,
                };
                if self.settings.allows(&offer) {
                    results.push(offer);
                }
            }
        }
        results.sort_by_key(|offer| {
            offer
                .gpu_hour_microusd
                .saturating_mul(u64::from(offer.count))
        });
        Ok(results)
    }
}

/// Platforms eligible for worker launch when a compatible CUDA image is available.
pub const WORKER_PLATFORMS: &[&str] = &[
    "gpu-b300-sxm",
    "gpu-b200-sxm",
    "gpu-b200-sxm-a",
    "gpu-h200-sxm",
    "gpu-h100-sxm",
    "gpu-rtx6000",
    "gpu-rtx6000-a",
];

#[cfg(test)]
mod tests {
    #[test]
    fn keeps_over_cap_and_unavailable_quotes_visible_without_creating_placements() {
        use super::{OfferExclusion, ProjectStatus, excluded_market_offers, market};
        let settings = crate::Settings {
            project_id: "project-anchor".into(),
            allowed_regions: vec!["eu-*".into(), "uk-south1".into()],
            allowed_platforms: super::WORKER_PLATFORMS
                .iter()
                .map(|platform| (*platform).into())
                .collect(),
            excluded_projects: Vec::new(),
            max_gpu_hour_cents: 200,
        };
        let prices = [
            ("eu-west2", "gpu-b300-sxm", 1_900_000),
            ("eu-west2", "gpu-b300-sxm", 3_800_000),
            ("uk-south1", "gpu-b300-sxm", 1_900_000),
            ("eu-north2", "gpu-b200-sxm", 1_950_000),
            ("us-central1", "gpu-b200-sxm", 2_500_000),
            ("eu-north1", "gpu-unlisted", 1_000_000),
        ]
        .map(|(region, platform, microusd)| market::Price {
            region: region.into(),
            platform: platform.into(),
            gpu: platform.into(),
            microusd,
        });
        let projects = [ProjectStatus {
            project: "project-north".into(),
            region: "eu-north2".into(),
            quote: Some(1_950_000),
            gpu: None,
            diagnostic: None,
        }];
        let excluded =
            excluded_market_offers(&settings, &prices, &[], &projects, &Default::default());
        assert_eq!(excluded.len(), 5);
        for (region, amount, reason) in [
            ("eu-west2", 3_800_000, OfferExclusion::AboveHourlyCap),
            ("uk-south1", 1_900_000, OfferExclusion::NoProject),
            ("eu-north2", 1_950_000, OfferExclusion::NoEligiblePlacement),
            ("us-central1", 2_500_000, OfferExclusion::RegionExcluded),
            ("eu-north1", 1_000_000, OfferExclusion::UnsupportedPlatform),
        ] {
            let quote = excluded
                .iter()
                .find(|quote| quote.region == region)
                .unwrap();
            assert_eq!(quote.gpu_hour_microusd, amount);
            assert!(quote.reason == reason);
        }
    }

    #[test]
    fn regional_b200_is_supported_but_respects_market_and_image_eligibility() {
        use super::*;
        let mut settings = crate::Settings {
            project_id: "fixture".into(),
            allowed_regions: vec!["eu-*".into()],
            allowed_platforms: WORKER_PLATFORMS
                .iter()
                .map(|platform| (*platform).into())
                .collect(),
            excluded_projects: Vec::new(),
            max_gpu_hour_cents: 500,
        };
        let prices = [market::Price {
            region: "me-west1".into(),
            platform: "gpu-b200-sxm-a".into(),
            gpu: "Preemptible NVIDIA® B200 NVLink".into(),
            microusd: 3_600_000,
        }];
        let projects = [ProjectStatus {
            project: "fixture".into(),
            region: "me-west1".into(),
            quote: Some(3_600_000),
            gpu: None,
            diagnostic: None,
        }];
        let exclusions = HashMap::from([(
            ("me-west1".into(), "gpu-b200-sxm-a".into()),
            OfferExclusion::NoCompatibleImage,
        )]);
        let reason = |settings: &crate::Settings| {
            excluded_market_offers(settings, &prices, &[], &projects, &exclusions)[0].reason
        };
        assert!(reason(&settings) == OfferExclusion::RegionExcluded);
        settings.allowed_regions.push("me-west1".into());
        settings.max_gpu_hour_cents = 300;
        assert!(reason(&settings) == OfferExclusion::AboveHourlyCap);
        settings.max_gpu_hour_cents = 500;
        assert!(reason(&settings) == OfferExclusion::NoCompatibleImage);
        let placement = Placement {
            subnet_id: "fixture".into(),
            offer: Offer {
                project_id: "fixture".into(),
                region: "me-west1".into(),
                platform: "gpu-b200-sxm-a".into(),
                preset: "1gpu-20vcpu-224gb".into(),
                gpu: "B200".into(),
                count: 1,
                vram_gb_per_gpu: 180,
                gpu_hour_microusd: 3_600_000,
            },
        };
        assert!(settings.allows(&placement.offer) && placement.offer.supports_worker(80));
        assert!(
            excluded_market_offers(&settings, &prices, &[placement], &projects, &HashMap::new())
                .is_empty()
        );
    }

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
            (
                "project-b200",
                "us-central1",
                "gpu-b200-sxm",
                75_000,
                180,
                1,
            ),
            ("project-b300", "uk-south1", "gpu-b300-sxm", 90_000, 288, 1),
            (
                "project-multi",
                "us-central1",
                "gpu-b200-sxm",
                50_000,
                180,
                8,
            ),
            (
                "project-over-cap",
                "uk-south1",
                "gpu-b300-sxm",
                250_001,
                288,
                1,
            ),
            ("project-other", "eu-north1", "gpu-unlisted", 40_000, 96, 1),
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
                ("project-b200", "gpu-b200-sxm"),
                ("project-b300", "gpu-b300-sxm"),
                ("project-uk", "gpu-rtx6000-a"),
                ("project-america", "gpu-rtx6000"),
                ("project-america", "gpu-h200-sxm"),
                ("project-north", "gpu-h100-sxm"),
                ("project-europe", "gpu-h200-sxm"),
            ]
        );
    }
}
