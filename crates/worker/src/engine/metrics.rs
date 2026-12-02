use reqwest::Client;
use std::{collections::BTreeMap, time::Duration};

const METRIC_NAMES: &[&str] = &[
    "num_requests_running",
    "num_requests_waiting",
    "num_requests_waiting_by_reason",
    "generation_tokens_total",
    "prompt_tokens_total",
    "kv_cache_usage_perc",
    "prefix_cache_queries_total",
    "prefix_cache_hits_total",
    "num_preemptions_total",
    "spec_decode_num_drafts_total",
    "spec_decode_num_draft_tokens_total",
    "spec_decode_num_accepted_tokens_total",
    "estimated_flops_per_gpu_total",
    "estimated_read_bytes_per_gpu_total",
    "estimated_write_bytes_per_gpu_total",
];

pub async fn metrics(client: &Client) -> Option<BTreeMap<String, f64>> {
    Some(parse_metrics(&scrape(client).await?))
}

async fn scrape(client: &Client) -> Option<String> {
    let url = super::responses_url().replace("/v1/responses", "/metrics");
    let response = client
        .get(url)
        .timeout(Duration::from_millis(900))
        .send()
        .await
        .ok()?;
    response.error_for_status().ok()?.text().await.ok()
}

pub(crate) fn parse_metrics(text: &str) -> BTreeMap<String, f64> {
    let mut metrics = BTreeMap::new();
    for (series, number) in samples(text) {
        let name = series.split('{').next().unwrap_or_default();
        if METRIC_NAMES.contains(&name) {
            *metrics.entry(name.to_owned()).or_default() += number;
        }
    }
    metrics
}

fn samples(text: &str) -> impl Iterator<Item = (&str, f64)> {
    text.lines().filter_map(|line| {
        let (series, number) = line.strip_prefix("vllm:")?.rsplit_once(' ')?;
        let number = number.parse::<f64>().ok()?;
        number.is_finite().then_some((series, number))
    })
}

#[derive(Default)]
pub struct EngineMetrics {
    counters: [BTreeMap<String, f64>; 3],
    pub kv_cache_percent: Option<f64>,
}

impl EngineMetrics {
    pub fn rates_since(&self, previous: &Self, seconds: f64) -> [Option<f64>; 3] {
        std::array::from_fn(|i| {
            let (new, old) = (&self.counters[i], &previous.counters[i]);
            if seconds <= 0.0 || new.is_empty() || new.len() != old.len() {
                return None;
            }
            let delta = new.iter().try_fold(0.0, |sum, (series, &counter)| {
                let previous = old.get(series)?;
                (counter >= *previous).then(|| sum + (counter - previous))
            })?;
            let rate = delta / seconds;
            rate.is_finite().then_some(rate)
        })
    }
}

pub async fn live_metrics(client: &Client) -> Option<EngineMetrics> {
    Some(parse_live_metrics(&scrape(client).await?))
}

fn parse_live_metrics(text: &str) -> EngineMetrics {
    let mut metrics = EngineMetrics::default();
    for (series, value) in samples(text).filter(|(_, counter)| *counter >= 0.0) {
        let (metric, labels) = series.split_once('{').unwrap_or((series, ""));
        let index = match metric {
            "kv_cache_usage_perc" => {
                // Each Inferic worker runs one engine. vLLM reports a fraction of KV blocks.
                metrics.kv_cache_percent = (value <= 1.0).then_some(value * 100.0);
                continue;
            }
            "generation_tokens_total" => 0,
            "prompt_tokens_total" => 1,
            "prompt_tokens_by_source_total"
                if labels
                    .trim_end_matches('}')
                    .split(',')
                    .any(|label| label.trim() == r#"source="local_compute""#) =>
            {
                2
            }
            _ => continue,
        };
        metrics.counters[index].insert(labels.to_owned(), value);
    }
    metrics
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn throughput_distinguishes_total_prefill_from_uncached_local_work() {
        let sample = |out, prompt, uncached| {
            parse_live_metrics(&format!(
                r#"
vllm:generation_tokens_total{{engine="0"}} {out}
vllm:generation_tokens_total{{engine="1"}} 3
vllm:prompt_tokens_total{{engine="0"}} {prompt}
vllm:prompt_tokens_by_source_total{{engine="0",source="local_compute"}} {uncached}
vllm:prompt_tokens_by_source_total{{engine="0",source="local_cache_hit"}} 188
vllm:prompt_tokens_by_source_total{{source="external_kv_transfer",engine="0"}} 29
"#
            ))
        };
        let baseline = sample(10, 100, 25);
        assert_eq!(
            sample(20, 200, 45).rates_since(&baseline, 5.0),
            [Some(2.0), Some(20.0), Some(4.0)]
        );
        assert_eq!(
            sample(10, 100, 25).rates_since(&baseline, 5.0),
            [Some(0.0); 3]
        );
        assert_eq!(
            sample(9, 200, 45).rates_since(&baseline, 5.0),
            [None, Some(20.0), Some(4.0)]
        );
        assert_eq!(
            parse_live_metrics(r#"vllm:generation_tokens_total{engine="0"} 20"#)
                .rates_since(&baseline, 5.0),
            [None; 3]
        );
        assert_eq!(sample(20, 200, 45).rates_since(&baseline, 0.0), [None; 3]);
    }

    #[test]
    fn missing_or_invalid_counters_leave_a_gap_without_erasing_other_metrics() {
        let valid = parse_live_metrics(
            "vllm:prompt_tokens_total 50
vllm:generation_tokens_total 20",
        );
        let bad = parse_live_metrics(
            "vllm:prompt_tokens_total -1
vllm:generation_tokens_total 25",
        );
        assert_eq!(bad.rates_since(&valid, 5.0), [Some(1.0), None, None]);
        assert_eq!(valid.rates_since(&bad, 5.0), [None; 3]);
    }

    #[test]
    fn converts_the_kv_cache_gauge_to_a_percentage_even_without_counters() {
        let gauge = |value| {
            parse_live_metrics(&format!(
                r#"vllm:kv_cache_usage_perc{{engine="0"}} {value}"#
            ))
            .kv_cache_percent
        };
        assert_eq!(gauge("0.625"), Some(62.5));
        assert_eq!(gauge("0"), Some(0.0));
        for invalid in ["NaN", "-0.1", "1.1"] {
            assert_eq!(gauge(invalid), None);
        }
        assert_eq!(parse_live_metrics("").kv_cache_percent, None);
    }
}
