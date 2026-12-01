use serde::Serialize;
use serde_json::{Value, json};

pub const BASE_KV_BYTES: u64 = 34 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Graphs {
    QuickDecode,
    CompiledDecode,
    Mixed(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Attention {
    Auto,
    FlashAttention,
    FlashInfer,
    Triton,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GdnPrefill {
    Triton,
    FlashInfer,
    CuteDsl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Linear {
    Auto,
    Cutlass,
    Marlin,
    Triton,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Speculation {
    Off,
    Fixed(u8),
    Adaptive(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct EngineProfile {
    pub graphs: Graphs,
    pub model_in_ram: bool,
    pub gpu_checkpoint: bool,
    pub skip_mm_profiling: bool,
    pub fastokens: bool,
    pub speculation: Speculation,
    pub prefill_budget: u32,
    pub attention: Attention,
    pub gdn_prefill: GdnPrefill,
    pub linear: Linear,
    pub fp8_kv: bool,
    pub kv_bytes: u64,
}

impl EngineProfile {
    pub fn tuned(model_in_ram: bool, fastokens: bool) -> Self {
        Self {
            fastokens,
            speculation: Speculation::Fixed(2),
            ..Self::serving(true, model_in_ram, true)
        }
    }

    pub fn serving(fast: bool, model_in_ram: bool, gpu_checkpoint: bool) -> Self {
        Self {
            graphs: if fast {
                Graphs::QuickDecode
            } else {
                Graphs::CompiledDecode
            },
            model_in_ram,
            gpu_checkpoint,
            skip_mm_profiling: fast,
            fastokens: false,
            speculation: Speculation::Off,
            prefill_budget: 4096,
            attention: Attention::Auto,
            gdn_prefill: GdnPrefill::Triton,
            linear: Linear::Auto,
            fp8_kv: false,
            kv_bytes: BASE_KV_BYTES,
        }
    }

    pub fn compilation(self) -> Value {
        let mut config = json!({
            "cudagraph_mode": self.graph_mode(),
            "decode_cudagraph_capture_request_sizes": [1, 2, 4]
        });
        match self.graphs {
            Graphs::QuickDecode => config["mode"] = json!("NONE"),
            Graphs::CompiledDecode => {}
            Graphs::Mixed(max) => {
                config["prefill_cudagraph_capture_token_sizes"] = json!(
                    [128, 256, 512, 1024, 2048, 4096]
                        .into_iter()
                        .filter(|&size| size <= max && size <= self.prefill_budget)
                        .collect::<Vec<_>>()
                );
            }
        }
        config
    }

    pub fn graph_mode(self) -> &'static str {
        match self.graphs {
            Graphs::Mixed(_) => "FULL_AND_PIECEWISE",
            _ => "FULL_DECODE_ONLY",
        }
    }

    pub fn flags(self) -> Vec<String> {
        let mut args = Vec::new();
        let mut add = |flag: &str, argument: String| {
            args.push(flag.to_owned());
            args.push(argument);
        };
        add("--compilation-config", self.compilation().to_string());
        add("--kv-cache-memory-bytes", self.kv_bytes.to_string());
        add("--max-num-batched-tokens", self.prefill_budget.to_string());
        add("--gdn-prefill-backend", self.gdn_prefill.flag().into());
        let mut kernel = json!({"enable_jit_warmup": false});
        if self.skip_mm_profiling {
            kernel["enable_flashinfer_autotune"] = json!(false);
        }
        if self.linear != Linear::Auto {
            kernel["linear_backend"] = json!(self.linear);
        }
        add("--kernel-config", kernel.to_string());
        if self.attention != Attention::Auto {
            add("--attention-backend", self.attention.flag().into());
        }
        if self.fp8_kv {
            add("--kv-cache-dtype", "fp8_e4m3".into());
        }
        if let Speculation::Fixed(depth) | Speculation::Adaptive(depth) = self.speculation {
            add("--speculative-config", json!({
                "method":"mtp",
                "num_speculative_tokens":depth,
                "rejection_sample_method":"standard",
                "enable_adaptive_verification":matches!(self.speculation, Speculation::Adaptive(_)),
            }).to_string());
        }
        args
    }
}

impl Attention {
    pub fn flag(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::FlashAttention => "FLASH_ATTN",
            Self::FlashInfer => "FLASHINFER",
            Self::Triton => "TRITON_ATTN",
        }
    }
}

impl GdnPrefill {
    pub fn flag(self) -> &'static str {
        match self {
            Self::Triton => "triton",
            Self::FlashInfer => "flashinfer",
            Self::CuteDsl => "cutedsl",
        }
    }
}

pub const SIMPLE: &[&str] = &[
    "decode_compiled",
    "mixed_1024",
    "mixed_fastokens",
    "mtp_1",
    "mtp_3",
    "mtp_off",
    "mtp_2",
    "mtp_adaptive",
];
pub const DEEP: &[&str] = &[
    "mixed_128",
    "mixed_256",
    "mixed_512",
    "mixed_2048",
    "mixed_4096",
    "prefill_2048",
    "prefill_4096",
    "prefill_8192",
    "attention_flash",
    "attention_flashinfer",
    "attention_triton",
    "gdn_flashinfer",
    "gdn_cutedsl",
    "linear_cutlass",
    "linear_marlin",
    "linear_triton",
    "fp8_kv",
    "larger_kv",
];

pub fn resolve(
    id: &str,
    mut baseline: EngineProfile,
    adaptive_depth: Option<u8>,
) -> Option<EngineProfile> {
    match id {
        "baseline" => {}
        "decode_compiled" => baseline.graphs = Graphs::CompiledDecode,
        "mixed_128" => baseline.graphs = Graphs::Mixed(128),
        "mixed_256" => baseline.graphs = Graphs::Mixed(256),
        "mixed_512" => baseline.graphs = Graphs::Mixed(512),
        "mixed_1024" => baseline.graphs = Graphs::Mixed(1024),
        "mixed_2048" => baseline.graphs = Graphs::Mixed(2048),
        "mixed_4096" => baseline.graphs = Graphs::Mixed(4096),
        "mixed_fastokens" => {
            baseline.graphs = Graphs::Mixed(1024);
            baseline.fastokens = true;
        }
        "fastokens" => baseline.fastokens = true,
        "fastokens_off" => baseline.fastokens = false,
        "mtp_off" => baseline.speculation = Speculation::Off,
        "mtp_1" => baseline.speculation = Speculation::Fixed(1),
        "mtp_2" => baseline.speculation = Speculation::Fixed(2),
        "mtp_3" => baseline.speculation = Speculation::Fixed(3),
        "mtp_adaptive" => {
            baseline.speculation =
                Speculation::Adaptive(adaptive_depth.filter(|depth| (2..=3).contains(depth))?)
        }
        "prefill_2048" => baseline.prefill_budget = 2048,
        "prefill_4096" => baseline.prefill_budget = 4096,
        "prefill_8192" => baseline.prefill_budget = 8192,
        "attention_flash" => baseline.attention = Attention::FlashAttention,
        "attention_flashinfer" => baseline.attention = Attention::FlashInfer,
        "attention_triton" => baseline.attention = Attention::Triton,
        "gdn_flashinfer" => baseline.gdn_prefill = GdnPrefill::FlashInfer,
        "gdn_cutedsl" => baseline.gdn_prefill = GdnPrefill::CuteDsl,
        "linear_cutlass" => baseline.linear = Linear::Cutlass,
        "linear_marlin" => baseline.linear = Linear::Marlin,
        "linear_triton" => baseline.linear = Linear::Triton,
        "fp8_kv" => baseline.fp8_kv = true,
        "larger_kv" => baseline.kv_bytes += 4 << 30,
        _ => return None,
    }
    Some(baseline)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tuned_serving_enables_fixed_mtp_independently_of_verified_tokenizer() {
        let profile = EngineProfile::tuned(true, true);
        assert!(profile.fastokens);
        assert!(profile.gpu_checkpoint);
        assert_eq!(profile.speculation, Speculation::Fixed(2));
        assert_eq!(profile.graph_mode(), "FULL_DECODE_ONLY");
        let untokenized = resolve("fastokens_off", profile, None).unwrap();
        assert_eq!(untokenized, EngineProfile::tuned(true, false));
        let no_mtp = resolve("mtp_off", profile, None).unwrap();
        assert!(no_mtp.fastokens);
        assert_eq!(no_mtp.speculation, Speculation::Off);
    }

    #[test]
    fn mixed_and_adaptive_profiles_preserve_serving_constraints() {
        let baseline = EngineProfile::serving(true, true, true);
        let mixed = resolve("mixed_4096", baseline, None).unwrap();
        assert_eq!(
            mixed.compilation()["prefill_cudagraph_capture_token_sizes"],
            json!([128, 256, 512, 1024, 2048, 4096])
        );
        assert!(mixed.gpu_checkpoint);
        assert!(mixed.skip_mm_profiling);
        assert_eq!(mixed.kv_bytes, baseline.kv_bytes);
        assert!(resolve("mtp_adaptive", baseline, Some(1)).is_none());
        let adaptive = resolve("mtp_adaptive", baseline, Some(3)).unwrap();
        assert_eq!(adaptive.speculation, Speculation::Adaptive(3));
        assert!(
            adaptive
                .flags()
                .iter()
                .any(|argument| argument.contains(r#""rejection_sample_method":"standard""#))
        );
        assert!(resolve("--enforce-eager", baseline, None).is_none());
    }
}
