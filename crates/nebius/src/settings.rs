use inferic_provider::Offer;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub project_id: String,
    pub allowed_regions: Vec<String>,
    pub allowed_platforms: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub excluded_projects: Vec<String>,
    pub max_gpu_hour_cents: u32,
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
        };
        assert!(settings.allows_region("eu-south1"));
        assert!(settings.allows_region("eu-north2"));
        assert!(!settings.allows_region("uk-south1"));
        assert!(!settings.allows_region("us-central1"));
        settings.allowed_regions.push("uk-south1".into());
        assert!(settings.allows_region("uk-south1"));
    }
}

impl Settings {
    pub(crate) fn allows(&self, offer: &Offer) -> bool {
        self.allows_region(&offer.region)
            && (self.allowed_platforms.is_empty()
                || self.allowed_platforms.contains(&offer.platform))
            && offer.gpu_hour_microusd <= u64::from(self.max_gpu_hour_cents) * 10_000
    }
}
