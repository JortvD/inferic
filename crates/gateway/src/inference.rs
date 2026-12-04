use inferic_artifacts::MAX_CONTEXT_WINDOW;
use inferic_protocol::WorkerCapacity;
use serde::{Deserialize, Serialize};

pub(crate) const SETTING: &str = "inference_settings";
const MIN_CONTEXT_WINDOW: u32 = 4096;
const AUTO_COMPACT_LIMIT: u32 = 131_072;
const GENERATION_HEADROOM: u32 = 32_768;
// Allow for ten QSA layers plus the MTP layer, two K/V heads of 256
// elements, and the per-layer index cache. This is above the NVFP4
// payload including its scales and also covers the FP8 benchmark profile.
const ATTENTION_BYTES_PER_TOKEN: u64 = 16 * 1024;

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
        // Keep half of the base cache budget available for recurrent
        // state, padding, and other work.
        let cache_bytes = capacity.kv_cache_bytes(None);
        let max_context_window =
            (cache_bytes / 2 / ATTENTION_BYTES_PER_TOKEN).min(u64::from(MAX_CONTEXT_WINDOW)) as u32;
        let context_window = self.context_window.unwrap_or(max_context_window);
        Limits {
            context_window,
            auto_compact_token_limit: self.compaction_limit(context_window),
            max_context_window,
        }
    }

    fn compaction_limit(self, context_window: u32) -> u32 {
        let generation_headroom = GENERATION_HEADROOM.min(context_window / 2);
        self.auto_compact_token_limit.unwrap_or(
            (context_window - generation_headroom)
                .min(context_window.saturating_mul(9) / 10)
                .min(AUTO_COMPACT_LIMIT),
        )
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_attention_sizing_retains_the_model_cap_and_respects_explicit_limits() {
        let capacity = WorkerCapacity {
            kv_cache_gib: 4,
            ..Default::default()
        };
        let automatic = Settings::default().limits(capacity);
        assert_eq!(automatic.context_window, 131_072);
        let operator = Settings {
            context_window: Some(50_000),
            auto_compact_token_limit: Some(20_000),
        };
        assert!(operator.validate(capacity).is_ok());
        assert_eq!(operator.limits(capacity).auto_compact_token_limit, 20_000);
        assert_eq!(
            automatic.auto_compact_token_limit,
            automatic.context_window - GENERATION_HEADROOM.min(automatic.context_window / 2)
        );
        let full = Settings::default().limits(WorkerCapacity::default());
        assert_eq!(full.context_window, MAX_CONTEXT_WINDOW);
        assert_eq!(full.auto_compact_token_limit, 131_072);
    }
}
