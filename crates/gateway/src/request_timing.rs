use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;

#[derive(Default, Deserialize, Serialize)]
pub(crate) struct RequestTiming {
    pub first_model_token_ms: Option<u64>,
    pub first_useful_output_ms: Option<u64>,
    pub terminal_ms: Option<u64>,
    pub body_read_ms: u64,
    pub admission_ms: u64,
    pub gateway_queue_ms: Option<u64>,
    pub worker_wait_ms: Option<u64>,
    pub vllm_queue_ms: Option<f64>,
    pub vllm_prefill_ms: Option<f64>,
    pub prompt_tokens: Option<u64>,
    pub cached_tokens: Option<u64>,
    pub reasoning_tokens: Option<u64>,
    pub output_tokens: u64,
    pub decode_tokens_per_second: Option<f64>,
    pub p95_stream_gap_ms: Option<u64>,
    pub last_token_to_completion_ms: Option<u64>,
    #[serde(skip)]
    pub recovery_ms: Option<u64>,
    #[serde(skip)]
    pub recoveries: u32,
    #[serde(skip)]
    first_token: Option<Instant>,
    #[serde(skip)]
    last_token: Option<Instant>,
    #[serde(skip)]
    first_event_tokens: u64,
    #[serde(skip)]
    gaps: Vec<u64>,
}

impl RequestTiming {
    pub fn tokens(&mut self, ingress: Instant, received: Instant, count: u64) -> Option<u64> {
        let first_model_token_ms = self.first_token.is_none().then(|| ms(received - ingress));
        if first_model_token_ms.is_some() {
            self.first_model_token_ms = first_model_token_ms;
            self.first_token = Some(received);
            self.first_event_tokens = count;
        }
        if let Some(last) = self.last_token {
            self.gaps.push(ms(received - last));
        }
        self.last_token = Some(received);
        self.output_tokens += count;
        first_model_token_ms
    }

    pub fn complete(&mut self, ingress: Instant, queued: Instant, event: &Value) {
        self.terminal_ms = Some(ms(queued - ingress));
        self.last_token_to_completion_ms = self.last_token.map(|last| ms(queued - last));
        if event["type"] == crate::chat::COMPLETED {
            let usage = &event["usage"];
            self.prompt_tokens = usage["prompt_tokens"].as_u64();
            self.cached_tokens = usage["prompt_tokens_details"]["cached_tokens"].as_u64();
            self.reasoning_tokens = usage["completion_tokens_details"]["reasoning_tokens"].as_u64();
            return;
        }
        if event["type"] == crate::anthropic::COMPLETED {
            let usage = &event["usage"];
            self.prompt_tokens = usage["input_tokens"].as_u64().map(|input| {
                input
                    + usage["cache_read_input_tokens"]
                        .as_u64()
                        .unwrap_or_default()
                    + usage["cache_creation_input_tokens"]
                        .as_u64()
                        .unwrap_or_default()
            });
            self.cached_tokens = usage["cache_read_input_tokens"].as_u64();
            return;
        }
        let usage = &event["response"]["usage"];
        self.prompt_tokens = usage["input_tokens"].as_u64();
        self.cached_tokens = usage["input_tokens_details"]["cached_tokens"].as_u64();
        self.reasoning_tokens = usage["output_tokens_details"]["reasoning_tokens"].as_u64();
    }

    pub fn summarize(&mut self) {
        if let Some((first, last)) = self.first_token.zip(self.last_token) {
            let seconds = (last - first).as_secs_f64();
            if seconds > 0.0 {
                self.decode_tokens_per_second =
                    Some((self.output_tokens - self.first_event_tokens) as f64 / seconds);
            }
        }
        if !self.gaps.is_empty() {
            let rank = (self.gaps.len() * 95).div_ceil(100) - 1;
            self.p95_stream_gap_ms = Some(*self.gaps.select_nth_unstable(rank).1);
        }
    }
}

pub(crate) fn ms(duration: std::time::Duration) -> u64 {
    duration.as_millis() as u64
}

pub(crate) fn useful(event: &Value) -> bool {
    let nonempty = |field: &Value| field.as_str().is_some_and(|value| !value.is_empty());
    match event["type"].as_str() {
        Some("response.output_text.delta" | "response.refusal.delta") => nonempty(&event["delta"]),
        Some("response.output_text.done") => nonempty(&event["text"]),
        Some("response.refusal.done") => nonempty(&event["refusal"]),
        Some("response.output_item.done") => {
            let item = &event["item"];
            matches!(
                item["type"].as_str(),
                Some("function_call" | "custom_tool_call")
            ) && matches!(item["status"].as_str(), None | Some("completed"))
                && nonempty(&item["name"])
                && match item["type"].as_str() {
                    Some("function_call") => item["arguments"]
                        .as_str()
                        .is_some_and(|value| serde_json::from_str::<Value>(value).is_ok()),
                    _ => item["input"].is_string(),
                }
        }
        _ => false,
    }
}
