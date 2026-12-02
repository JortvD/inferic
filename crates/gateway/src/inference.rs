use inferic_artifacts::MAX_CONTEXT_WINDOW;
use inferic_protocol::WorkerCapacity;
use serde::{Deserialize, Serialize};

pub(crate) const SETTING: &str = "inference_settings";
const MIN_CONTEXT_WINDOW: u32 = 4096;
const GENERATION_HEADROOM: u32 = 32_768;
// 16 full-attention layers plus one MTP layer, K and V, 4 heads, 256
// elements per head, and 2 bytes per element.
const ATTENTION_BYTES_PER_TOKEN: u64 = 17 * 2 * 4 * 256 * 2;

#[derive(Clone, Copy, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    pub(crate) context_window: Option<u32>,
    pub(crate) auto_compact_token_limit: Option<u32>,
}

#[derive(Clone, Copy, Serialize)]
pub(crate) struct Limits {
    pub(crate) context_window: u32,
    pub(crate) auto_compact_token_limit: u32,
    pub(crate) max_context_window: u32,
}

impl Settings {
    pub(crate) fn limits(self, capacity: WorkerCapacity) -> Limits {
        // Every eligible offer has at least 80 GiB. Keep half of the base
        // cache budget available for recurrent state, padding, and other work.
        let cache_bytes = capacity.kv_cache_bytes(None);
        let max_context_window =
            (cache_bytes / 2 / ATTENTION_BYTES_PER_TOKEN).min(u64::from(MAX_CONTEXT_WINDOW)) as u32;
        let context_window = self.context_window.unwrap_or(max_context_window);
        let generation_headroom = GENERATION_HEADROOM.min(context_window / 2);
        let auto_compact_token_limit = self.auto_compact_token_limit.unwrap_or(
            (context_window - generation_headroom).min(context_window.saturating_mul(9) / 10),
        );
        Limits {
            context_window,
            auto_compact_token_limit,
            max_context_window,
        }
    }

    pub(crate) fn validate(self, capacity: WorkerCapacity) -> Result<(), String> {
        let limits = self.limits(capacity);
        if !(MIN_CONTEXT_WINDOW..=limits.max_context_window).contains(&limits.context_window) {
            return Err(format!(
                "For this KV cache budget, use a context window of {MIN_CONTEXT_WINDOW}–{} tokens.",
                limits.max_context_window
            ));
        }
        let max_compaction = limits.context_window * 9 / 10;
        if !(1..=max_compaction).contains(&limits.auto_compact_token_limit) {
            return Err(format!(
                "Use a Codex compaction threshold of 1–{max_compaction} tokens."
            ));
        }
        Ok(())
    }
}
