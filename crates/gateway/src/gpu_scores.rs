use crate::store::{Store, readiness::Readiness};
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
    pub cooling: bool,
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
        self.0.get(platform).copied().unwrap_or(SCALE)
    }

    pub fn values(&self) -> BTreeMap<&'static str, f64> {
        WORKER_PLATFORMS
            .iter()
            .map(|&platform| (platform, f64::from(self.units(platform)) / f64::from(SCALE)))
            .collect()
    }

    pub fn compare(&self, a: (&str, u64), b: (&str, u64)) -> Ordering {
        let (score_a, score_b) = (self.units(a.0), self.units(b.0));
        // Compare score / price by cross multiplication so decimal ties stay exact.
        (u128::from(score_b) * u128::from(a.1))
            .cmp(&(u128::from(score_a) * u128::from(b.1)))
            .then_with(|| score_b.cmp(&score_a))
    }

    pub(crate) fn compare_offers(&self, a: &OfferOrder<'_>, b: &OfferOrder<'_>) -> Ordering {
        a.cooling
            .cmp(&b.cooling)
            .then_with(|| self.compare((a.platform, a.price), (b.platform, b.price)))
            .then_with(|| {
                (a.price, a.project, a.platform, a.preset, a.region)
                    .cmp(&(b.price, b.project, b.platform, b.preset, b.region))
            })
    }

    pub(crate) fn rank(&self, placements: &mut [Placement], readiness: &Readiness) {
        placements.sort_by(|a, b| {
            fn order<'a>(placement: &'a Placement, readiness: &Readiness) -> OfferOrder<'a> {
                let offer = &placement.offer;
                OfferOrder {
                    platform: &offer.platform,
                    price: offer.gpu_hour_microusd,
                    project: &offer.project_id,
                    region: &offer.region,
                    preset: &offer.preset,
                    cooling: readiness.for_offer(offer).cooldown_until.is_some(),
                }
            }
            self.compare_offers(&order(a, readiness), &order(b, readiness))
        });
    }
}
