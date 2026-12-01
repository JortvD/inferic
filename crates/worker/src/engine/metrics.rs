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

pub async fn throughput_counters(client: &Client) -> Option<[Option<f64>; 2]> {
    Some(parse_throughput(&scrape(client).await?))
}

fn parse_throughput(text: &str) -> [Option<f64>; 2] {
    let mut totals = [None; 2];
    for (series, value) in samples(text) {
        let (metric, labels) = series.split_once('{').unwrap_or((series, ""));
        let index = match metric {
            "generation_tokens_total" => 0,
            "prompt_tokens_by_source_total"
                if labels
                    .trim_end_matches('}')
                    .split(',')
                    .any(|label| label.trim() == r#"source="local_compute""#) =>
            {
                1
            }
            _ => continue,
        };
        *totals[index].get_or_insert(0.0) += value;
    }
    totals
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn throughput_counts_generated_and_locally_computed_tokens() {
        let text = r#"
vllm:generation_tokens_total{engine="0"} 2
vllm:generation_tokens_total{engine="1"} 3
vllm:prompt_tokens_total{engine="0"} 200
vllm:prompt_tokens_by_source_total{engine="0",source="local_compute"} 12
vllm:prompt_tokens_by_source_total{engine="0",source="local_cache_hit"} 188
vllm:prompt_tokens_by_source_total{source="local_compute",engine="1"} 5
vllm:prompt_tokens_by_source_total{engine="1",source="external_kv_transfer"} 29
"#;
        assert_eq!(parse_throughput(text), [Some(5.0), Some(17.0)]);
        assert_eq!(
            parse_throughput(r#"vllm:generation_tokens_total{engine="0"} 0"#),
            [Some(0.0), None]
        );
    }
}
