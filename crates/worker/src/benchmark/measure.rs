use super::{
    evidence::Journal,
    fixtures::{self, Fixture},
};
use crate::{SseDecoder, engine};
use anyhow::{Context, Result, bail, ensure};
use futures::{StreamExt, stream::FuturesUnordered};
use inferic_protocol::benchmark::{Evidence, Group, Scenario};
use reqwest::Client;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{sync::Notify, time::Instant};
use uuid::Uuid;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(150);

#[derive(Default, Serialize)]
pub struct Sample {
    id: Uuid,
    start_ms: f64,
    render_ms: Option<f64>,
    queue_ms: Option<f64>,
    prefill_ms: Option<f64>,
    first_model_ms: Option<f64>,
    first_useful_ms: Option<f64>,
    last_token_ms: Option<f64>,
    terminal_ms: Option<f64>,
    output_tokens: u64,
    prompt_tokens: Option<u64>,
    cached_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
    output_events: Vec<OutputEvent>,
    delivery_events: Vec<DeliveryEvent>,
    decode_tokens_per_sec: Option<f64>,
    status: String,
    correct: bool,
    expected_output_tokens: Option<u64>,
    timing_notes: &'static str,
    error: Option<String>,
}

#[derive(Serialize)]
struct OutputEvent {
    offset_ms: f64,
    tokens: u64,
}

#[derive(Serialize)]
struct DeliveryEvent {
    offset_ms: f64,
    kind: &'static str,
}

fn ms(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}

pub fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let half = values.len() / 2;
    Some(if values.len().is_multiple_of(2) {
        (values[half - 1] + values[half]) / 2.0
    } else {
        values[half]
    })
}

fn percentile95(mut gaps: Vec<f64>) -> Option<f64> {
    if gaps.is_empty() {
        return None;
    }
    let rank = (gaps.len() * 95).div_ceil(100) - 1;
    Some(*gaps.select_nth_unstable_by(rank, f64::total_cmp).1)
}

async fn stream(
    client: &Client,
    fixture: Fixture,
    body: Value,
    warm: bool,
    sample: &mut Sample,
    began: Instant,
    first: Option<&Notify>,
) -> Result<()> {
    let mut response = client
        .post(engine::responses_url())
        .json(&body)
        .send()
        .await
        .map_err(|error| error.without_url())?;
    ensure!(
        response.status().is_success(),
        "private Responses HTTP {}",
        response.status()
    );
    let mut decoder = SseDecoder::default();
    let mut decoded = Vec::new();
    let mut text = String::new();
    while let Some(bytes) = response.chunk().await? {
        decoder.push(&bytes, &mut decoded)?;
        for event in decoded.drain(..) {
            let offset_ms = ms(began.elapsed());
            match event["type"].as_str() {
                Some("inferic.checkpoint") => {
                    let tokens = event["tokens"].as_array().map_or(0, |tokens| tokens.len()) as u64;
                    if tokens == 0 {
                        continue;
                    }
                    if sample.first_model_ms.is_none() {
                        if let Some(signal) = first {
                            signal.notify_waiters();
                            signal.notify_one();
                        }
                        sample.first_model_ms = Some(offset_ms);
                        sample.render_ms = event["render_ms"].as_f64();
                        sample.queue_ms = event["queue_ms"].as_f64();
                        sample.prefill_ms = event["prefill_ms"].as_f64();
                    }
                    sample.output_events.push(OutputEvent { offset_ms, tokens });
                    sample.last_token_ms = Some(offset_ms);
                    sample.output_tokens += tokens;
                }
                Some("response.output_text.delta") => {
                    if let Some(delta) = event["delta"].as_str().filter(|text| !text.is_empty()) {
                        sample.first_useful_ms.get_or_insert(offset_ms);
                        sample.delivery_events.push(DeliveryEvent {
                            offset_ms,
                            kind: "text",
                        });
                        text.push_str(delta);
                    }
                }
                Some("response.refusal.delta")
                    if event["delta"].as_str().is_some_and(|s| !s.is_empty()) =>
                {
                    sample.first_useful_ms.get_or_insert(offset_ms);
                    sample.delivery_events.push(DeliveryEvent {
                        offset_ms,
                        kind: "refusal",
                    });
                }
                Some("response.output_item.done")
                    if matches!(
                        event["item"]["type"].as_str(),
                        Some("function_call" | "custom_tool_call")
                    ) && matches!(
                        event["item"]["status"].as_str(),
                        None | Some("completed")
                    ) && (event["item"]["arguments"]
                        .as_str()
                        .is_some_and(|s| serde_json::from_str::<Value>(s).is_ok())
                        || event["item"]["input"].is_string()) =>
                {
                    sample.first_useful_ms.get_or_insert(offset_ms);
                    sample.delivery_events.push(DeliveryEvent {
                        offset_ms,
                        kind: "tool",
                    });
                }
                Some(kind @ ("response.completed" | "response.incomplete" | "response.failed")) => {
                    sample.terminal_ms = Some(offset_ms);
                    sample.status = kind.trim_start_matches("response.").into();
                    let result = &event["response"];
                    let usage = &result["usage"];
                    sample.prompt_tokens = usage["input_tokens"].as_u64();
                    sample.cached_tokens = usage["input_tokens_details"]["cached_tokens"].as_u64();
                    sample.reasoning_tokens =
                        usage["output_tokens_details"]["reasoning_tokens"].as_u64();
                    if let Some((first, last)) = sample
                        .output_events
                        .first()
                        .zip(sample.output_events.last())
                        && last.offset_ms > first.offset_ms
                    {
                        sample.decode_tokens_per_sec = Some(
                            (sample.output_tokens - first.tokens) as f64 * 1000.0
                                / (last.offset_ms - first.offset_ms),
                        );
                    }
                    sample.correct = kind != "response.failed"
                        && (fixture.controlled() || kind == "response.completed")
                        && fixtures::correct(
                            fixture,
                            result,
                            &text,
                            sample.output_tokens,
                            body["max_output_tokens"].as_u64().unwrap_or_default(),
                            warm,
                        );
                    return Ok(());
                }
                Some("error") => bail!("vLLM reported a streaming error"),
                _ => {}
            }
        }
    }
    bail!("private Responses stream ended without terminal event")
}

struct Flight<'a>(&'a Journal);

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        self.0.in_flight.fetch_sub(1, Ordering::AcqRel);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Each benchmark sample records the fixture, run identity, and warmup coordination."
)]
async fn request(
    client: &Client,
    journal: &Journal,
    fixture: Fixture,
    body: Value,
    scenario: Uuid,
    replica: u32,
    warm: bool,
    first: Option<&Notify>,
) -> Result<Sample> {
    let began = Instant::now();
    let mut sample = Sample {
        id: Uuid::new_v4(),
        start_ms: ms(began - journal.started),
        expected_output_tokens: (fixture.controlled() && !warm)
            .then(|| body["max_output_tokens"].as_u64())
            .flatten(),
        timing_notes: "worker-local monotonic delivery, measured at SSE frame receipt",
        ..Sample::default()
    };
    let flight = {
        journal.in_flight.fetch_add(1, Ordering::AcqRel);
        Flight(journal)
    };
    match tokio::time::timeout(
        REQUEST_TIMEOUT,
        stream(client, fixture, body, warm, &mut sample, began, first),
    )
    .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            sample.status = "failed".into();
            sample.error = Some(
                if let Some(error) = error.downcast_ref::<reqwest::Error>() {
                    if error.is_timeout() {
                        "Private engine communication timed out"
                    } else {
                        "Private engine transport or decoding failed"
                    }
                } else {
                    "Private engine returned an invalid or unsuccessful stream"
                }
                .into(),
            );
        }
        Err(_) => {
            sample.status = "timed_out".into();
            sample.error = Some("Private inference exceeded its 150-second safety timeout".into());
        }
    }
    drop(flight);
    journal.emit(Evidence::Request(json!({
        "fixture":fixture.id(),"scenario":scenario,"replica":replica,"cache_warmup":warm,"sample":sample,
    }))).await?;
    Ok(sample)
}

pub async fn scenario(
    client: &Client,
    journal: &Arc<Journal>,
    fixture: Fixture,
    concurrency: u32,
    scales: (usize, usize),
) -> Result<Scenario> {
    let id = Uuid::new_v4();
    let salt = format!("{}:{id}", journal.id);
    let phase = journal.phase.borrow().clone();
    journal.put_phase(&phase.name, phase.candidate.as_deref(), false, concurrency);
    journal.emit(Evidence::Transition(json!({"state":"scenario_start","scenario":id,
        "fixture":fixture.id(),"concurrency":concurrency,"group":fixture.group(),
        "controlled":fixture.controlled(),"corpus_lines":{"context_16k":scales.0,"context_48k":scales.1},
    }))).await?;
    let mut warmed = true;
    if matches!(fixture, Fixture::Cached) {
        let result = request(
            client,
            journal,
            fixture,
            fixture.request(&salt, 0, true, scales),
            id,
            0,
            true,
            None,
        )
        .await?;
        warmed = result.correct;
    }
    let first = Notify::new();
    let mut ranked = FuturesUnordered::new();
    for replica in 0..concurrency {
        let request_salt = if matches!(fixture, Fixture::Cached) {
            salt.clone()
        } else {
            format!("{salt}:{replica}")
        };
        let first = &first;
        ranked.push(async move {
            if matches!(fixture, Fixture::Mixed) && replica > 0 {
                // Avoid waiting unboundedly if the anchor stream fails.
                let _ = tokio::time::timeout(Duration::from_secs(12), first.notified()).await;
            }
            request(
                client,
                journal,
                fixture,
                fixture.request(&request_salt, replica, false, scales),
                id,
                replica,
                false,
                (matches!(fixture, Fixture::Mixed) && replica == 0).then_some(first),
            )
            .await
        });
    }
    let mut samples = Vec::new();
    while let Some(sample) = ranked.next().await {
        samples.push(sample?);
    }
    let intervals = samples
        .iter()
        .filter_map(|s| Some((s.start_ms, s.start_ms + s.terminal_ms?)))
        .collect::<Vec<_>>();
    let achieved = intervals
        .iter()
        .map(|(start, _)| {
            intervals
                .iter()
                .filter(|(a, b)| a <= start && start < b)
                .count()
        })
        .max()
        .unwrap_or(0);
    let first = samples
        .iter()
        .filter_map(|s| Some(s.start_ms + s.first_model_ms?))
        .min_by(f64::total_cmp);
    let last = samples
        .iter()
        .filter_map(|s| Some(s.start_ms + s.last_token_ms?))
        .max_by(f64::total_cmp);
    let throughput = if fixture.group() == Group::Concurrent {
        first.zip(last).filter(|(a, b)| b > a).map(|(a, b)| {
            samples
                .iter()
                .map(|s| s.output_tokens - s.output_events.first().map_or(0, |event| event.tokens))
                .sum::<u64>() as f64
                * 1000.0
                / (b - a)
        })
    } else {
        median(
            samples
                .iter()
                .filter_map(|s| s.decode_tokens_per_sec)
                .collect(),
        )
    };
    let cache_ok = if matches!(fixture, Fixture::Cached) {
        samples
            .iter()
            .all(|s| s.cached_tokens.is_some_and(|count| count >= 128))
    } else if fixture.controlled() {
        samples.iter().all(|s| s.cached_tokens == Some(0))
    } else {
        true
    };
    let context_ok = samples.iter().all(|s| match fixture {
        Fixture::Context16K => s
            .prompt_tokens
            .is_some_and(|n| (15_900..=16_900).contains(&n)),
        Fixture::Context48K => s
            .prompt_tokens
            .is_some_and(|n| (48_000..=50_400).contains(&n)),
        _ => true,
    });
    let first_useful_ms = median(samples.iter().filter_map(|s| s.first_useful_ms).collect());
    let p95_gap_ms = percentile95(
        samples
            .iter()
            .flat_map(|s| {
                s.output_events
                    .windows(2)
                    .map(|pair| pair[1].offset_ms - pair[0].offset_ms)
            })
            .collect(),
    );
    let correct = warmed && context_ok && cache_ok && samples.iter().all(|sample| sample.correct);
    let result = Scenario {
        fixture: fixture.id().into(),
        scenario: id.to_string(),
        group: fixture.group(),
        concurrency,
        achieved_concurrency: achieved as u32,
        requests: samples.len() as u32,
        correct,
        scoreable: fixture.controlled()
            && correct
            && achieved as u32 == concurrency
            && samples
                .iter()
                .all(|s| s.first_useful_ms.is_some() && s.output_events.len() >= 3),
        first_useful_ms,
        decode_tokens_per_sec: throughput,
        p95_gap_ms,
    };
    journal.emit(Evidence::Scenario(result.clone())).await?;
    Ok(result)
}

pub async fn calibrated_contexts(client: &Client) -> Result<(usize, usize)> {
    let root = engine::responses_url();
    let url = format!("{}/tokenize", root.trim_end_matches("/v1/responses"));
    async fn scale(client: &Client, url: &str, target: usize) -> Result<usize> {
        let mut lines = target / 20;
        for _ in 0..3 {
            let reply: Value = client
                .post(url)
                .timeout(Duration::from_secs(15))
                .json(&json!({"model":"inferic","prompt":fixtures::repo(lines)}))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let count = reply["count"]
                .as_u64()
                .filter(|n| *n > 0)
                .context("tokenizer did not return a count")? as usize;
            if count.abs_diff(target) <= 100 {
                break;
            }
            lines = (lines * target / count).clamp(1, 5000);
        }
        Ok(lines)
    }
    tokio::try_join!(
        scale(client, &url, 16_384 - 64),
        scale(client, &url, 49_152 - 64)
    )
}
