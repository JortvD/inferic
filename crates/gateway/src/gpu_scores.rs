use crate::store::{Store, spot_penalties::Penalties};
use anyhow::{Result, ensure};
use inferic_installer::WORKER_PLATFORMS;
use inferic_provider::Placement;
use std::{cmp::Ordering, collections::BTreeMap};

const SETTING: &str = "gpu_scores_milli";
const SCALE: u32 = 1_000;
const MAX_SCORE: f64 = 1_000_000.0;

#[derive(Default)]
pub struct Scores(BTreeMap<String, u32>);

pub(crate) struct OfferOrder<'a> {
    pub platform: &'a str,
    pub price: u64,
    pub project: &'a str,
    pub region: &'a str,
    pub preset: &'a str,
    pub penalty_percent: u32,
}

impl Scores {
    pub fn load(store: &Store) -> Result<Self> {
        Ok(Self(store.get(SETTING)?.unwrap_or_default()))
    }

    pub fn from_values(values: BTreeMap<String, f64>) -> Result<Self> {
        let mut scores = BTreeMap::new();
        for (platform, value) in values {
            ensure!(
                WORKER_PLATFORMS.contains(&platform.as_str()),
                "Unknown GPU platform"
            );
            let scaled = value * f64::from(SCALE);
            ensure!(
                (0.001..=MAX_SCORE).contains(&value) && (scaled - scaled.round()).abs() < 0.000_001,
                "GPU scores must be 0.001 to 1,000,000 with up to three decimal places"
            );
            scores.insert(platform, scaled.round() as u32);
        }
        Ok(Self(scores))
    }

    pub fn save(&self, store: &Store) -> Result<()> {
        store.put(SETTING, &self.0)
    }

    fn units(&self, platform: &str) -> u32 {
        self.0.get(platform).copied().unwrap_or(match platform {
            "gpu-h100-sxm" => 1_200,
            "gpu-h200-sxm" => 1_720,
            "gpu-b200-sxm" | "gpu-b200-sxm-a" => 2_870,
            "gpu-rtx6000" | "gpu-rtx6000-a" => 640,
            _ => SCALE,
        })
    }

    pub fn values(&self) -> BTreeMap<&'static str, f64> {
        WORKER_PLATFORMS
            .iter()
            .map(|&platform| (platform, f64::from(self.units(platform)) / f64::from(SCALE)))
            .collect()
    }

    fn adjusted_score(&self, platform: &str, penalty_percent: u32) -> u128 {
        u128::from(self.units(platform)) * u128::from(100 - penalty_percent)
    }

    pub(crate) fn clears_migration_threshold(
        &self,
        candidate: &inferic_provider::Offer,
        active: &inferic_provider::Offer,
        active_price: u64,
        penalties: &Penalties,
        percent: u32,
    ) -> bool {
        let candidate_score =
            self.adjusted_score(&candidate.platform, penalties.for_offer(candidate));
        let active_score = self.adjusted_score(&active.platform, penalties.for_offer(active));
        candidate_score > 0
            && candidate_score * u128::from(active_price) * 100
                >= active_score
                    * u128::from(candidate.gpu_hour_microusd)
                    * (100 + u128::from(percent))
    }

    pub(crate) fn compare_offers(&self, a: &OfferOrder<'_>, b: &OfferOrder<'_>) -> Ordering {
        let score_a = self.adjusted_score(a.platform, a.penalty_percent);
        let score_b = self.adjusted_score(b.platform, b.penalty_percent);
        // Compare adjusted score / price by cross multiplication so decimal ties stay exact.
        (score_b * u128::from(a.price))
            .cmp(&(score_a * u128::from(b.price)))
            .then_with(|| score_b.cmp(&score_a))
            .then_with(|| {
                (a.price, a.project, a.platform, a.preset, a.region)
                    .cmp(&(b.price, b.project, b.platform, b.preset, b.region))
            })
    }

    pub(crate) fn rank(&self, placements: &mut [Placement], penalties: &Penalties) {
        placements.sort_by(|a, b| {
            fn order<'a>(placement: &'a Placement, penalties: &Penalties) -> OfferOrder<'a> {
                let offer = &placement.offer;
                OfferOrder {
                    platform: &offer.platform,
                    price: offer.gpu_hour_microusd,
                    project: &offer.project_id,
                    region: &offer.region,
                    preset: &offer.preset,
                    penalty_percent: penalties.for_offer(offer),
                }
            }
            self.compare_offers(&order(a, penalties), &order(b, penalties))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_scores_rank_offers_by_bandwidth_per_dollar() {
        let scores = Scores::default();
        let mut offers = [
            ("gpu-rtx6000", 1_090_000),
            ("gpu-h200-sxm", 1_300_000),
            ("gpu-h100-sxm", 850_000),
            ("gpu-b200-sxm", 2_000_000),
        ]
        .map(|(platform, price)| OfferOrder {
            platform,
            price,
            project: "",
            region: "",
            preset: "",
            penalty_percent: 0,
        });
        offers.sort_by(|a, b| scores.compare_offers(a, b));
        assert_eq!(
            offers.map(|offer| offer.platform),
            [
                "gpu-b200-sxm",
                "gpu-h100-sxm",
                "gpu-h200-sxm",
                "gpu-rtx6000"
            ]
        );
        assert_eq!(scores.units("gpu-b200-sxm-a"), 2_870);
        assert_eq!(scores.units("gpu-rtx6000-a"), 640);
    }
}
