use inferic_protocol::EngineResources;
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
    pub engine: EngineResources,
    cached: BTreeMap<String, f64>,
}

impl EngineMetrics {
    pub fn rates_since(&self, previous: &Self, seconds: f64) -> [Option<f64>; 3] {
        std::array::from_fn(|i| {
            let rate = counter_delta(&self.counters[i], &previous.counters[i])? / seconds;
            (seconds > 0.0 && rate.is_finite()).then_some(rate)
        })
    }

    pub fn engine_since(&self, previous: Option<&Self>) -> EngineResources {
        let mut engine = self.engine;
        if let Some(previous) = previous {
            engine.prefix_cache_hit_percent = (|| {
                let cached = counter_delta(&self.cached, &previous.cached)?;
                let computed = counter_delta(&self.counters[2], &previous.counters[2])?;
                let total = cached + computed;
                (total > 0.0).then(|| cached / total * 100.0)
            })();
        }
        engine
    }
}

fn counter_delta(new: &BTreeMap<String, f64>, old: &BTreeMap<String, f64>) -> Option<f64> {
    if new.is_empty() || new.len() != old.len() {
        return None;
    }
    new.iter().try_fold(0.0, |sum, (series, &counter)| {
        let previous = old.get(series)?;
        (counter >= *previous).then(|| sum + (counter - previous))
    })
}

pub async fn live_metrics(client: &Client) -> Option<EngineMetrics> {
    Some(parse_live_metrics(&scrape(client).await?))
}

fn parse_live_metrics(text: &str) -> EngineMetrics {
    let mut metrics = EngineMetrics::default();
    for (series, value) in samples(text).filter(|(_, counter)| *counter >= 0.0) {
        let (metric, labels) = series.split_once('{').unwrap_or((series, ""));
        let label = |key| metric_label(labels, key);
        let integer = value as u64;
        let engine = &mut metrics.engine;
        match metric {
            "kv_cache_usage_perc" => {
                // Each Inferic worker runs one engine. vLLM reports a fraction of KV blocks.
                metrics.kv_cache_percent = (value <= 1.0).then_some(value * 100.0);
            }
            "generation_tokens_total" => {
                metrics.counters[0].insert(labels.to_owned(), value);
            }
            "prompt_tokens_total" => {
                metrics.counters[1].insert(labels.to_owned(), value);
            }
            "prompt_tokens_by_source_total" => match label("source") {
                Some("local_compute") => {
                    metrics.counters[2].insert(labels.to_owned(), value);
                }
                Some("local_cache_hit" | "external_kv_transfer") => {
                    metrics.cached.insert(labels.to_owned(), value);
                }
                _ => {}
            },
            "num_requests_running" => engine.running = Some(integer),
            "num_requests_waiting" => engine.waiting = Some(integer),
            "cache_config_info" => {
                engine.kv_capacity_tokens = label("kv_cache_size_tokens")
                    .and_then(|value| value.parse::<u64>().ok())
                    .filter(|value| *value > 0);
            }
            "num_preemptions_total" => engine.preemptions = Some(integer),
            "spec_decode_num_drafts_total" => engine.drafts = Some(integer),
            "spec_decode_num_draft_tokens_total" => engine.draft_tokens = Some(integer),
            "spec_decode_num_accepted_tokens_total" => engine.accepted_tokens = Some(integer),
            "request_success_total" => match label("finished_reason") {
                Some("stop") => engine.finish_stop = Some(integer),
                Some("length") => engine.finish_length = Some(integer),
                Some("abort") => engine.finish_abort = Some(integer),
                _ => {}
            },
            _ => {}
        }
    }
    metrics
}

fn metric_label<'a>(labels: &'a str, key: &str) -> Option<&'a str> {
    labels.trim_end_matches('}').split(',').find_map(|label| {
        let (name, value) = label.trim().split_once('=')?;
        (name == key).then(|| value.strip_prefix('"')?.strip_suffix('"'))?
    })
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
    fn dashboard_metrics_distinguish_cached_sources_and_engine_counters() {
        let scrape = |computed, local, external| {
            parse_live_metrics(&format!(
                r#"
vllm:prompt_tokens_by_source_total{{engine="0",source="local_compute"}} {computed}
vllm:prompt_tokens_by_source_total{{engine="0",source="local_cache_hit"}} {local}
vllm:prompt_tokens_by_source_total{{engine="0",source="external_kv_transfer"}} {external}
vllm:cache_config_info{{engine="0",kv_cache_size_tokens="412000"}} 1
vllm:num_requests_running{{engine="0"}} 2
vllm:num_requests_waiting{{engine="0"}} 0
vllm:num_preemptions_total{{engine="0"}} 3
vllm:spec_decode_num_drafts_total{{engine="0"}} 4
vllm:spec_decode_num_draft_tokens_total{{engine="0"}} 8
vllm:spec_decode_num_accepted_tokens_total{{engine="0"}} 6
vllm:request_success_total{{engine="0",finished_reason="length"}} 1
"#
            ))
        };
        let before = scrape(100, 200, 300);
        let after = scrape(120, 250, 330);
        let engine = after.engine_since(Some(&before));
        assert_eq!(engine.prefix_cache_hit_percent, Some(80.0));
        assert_eq!(engine.kv_capacity_tokens, Some(412_000));
        assert_eq!((engine.running, engine.waiting), (Some(2), Some(0)));
        assert_eq!(engine.preemptions, Some(3));
        assert_eq!(
            (engine.drafts, engine.draft_tokens, engine.accepted_tokens),
            (Some(4), Some(8), Some(6))
        );
        assert_eq!(engine.finish_length, Some(1));
        assert_eq!(
            after.engine_since(Some(&after)).prefix_cache_hit_percent,
            None
        );
        assert_eq!(
            before.engine_since(Some(&after)).prefix_cache_hit_percent,
            None
        );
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
