use inferic_protocol::WorkerCapacity;
use serde::Serialize;
use serde_json::{Value, json};

pub const BASE_KV_BYTES: u64 = WorkerCapacity::BASE_KV_BYTES;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Graphs {
    QuickDecode,
    CompiledDecode,
    Mixed(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AttentionBackend {
    Auto,
    FlashAttention,
    FlashInfer,
    Triton,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GdnPrefill {
    Auto,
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
#[serde(rename_all = "snake_case")]
pub enum KvDtype {
    Nvfp4,
    Fp8,
    Bf16,
}

impl KvDtype {
    pub fn flag(self) -> &'static str {
        match self {
            Self::Nvfp4 => "nvfp4",
            Self::Fp8 => "fp8_e4m3",
            Self::Bf16 => "bfloat16",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct EngineProfile {
    pub graphs: Graphs,
    pub model_in_ram: bool,
    pub gpu_checkpoint: bool,
    pub skip_mm_profiling: bool,
    pub fastokens: bool,
    pub speculation: Speculation,
    pub max_num_seqs: u32,
    pub prefill_budget: u32,
    pub attention: AttentionBackend,
    pub gdn_prefill: GdnPrefill,
    pub linear: Linear,
    pub kv_dtype: KvDtype,
    pub kv_bytes: u64,
    pub gpu_memory_percent: Option<u8>,
}

impl EngineProfile {
    pub fn tuned(model_in_ram: bool, fastokens: bool) -> Self {
        Self {
            graphs: Graphs::Mixed(1024),
            gdn_prefill: GdnPrefill::Auto,
            fastokens,
            speculation: Speculation::Fixed(2),
            ..Self::serving(true, model_in_ram, true)
        }
    }

    pub fn fixed_kv_fallback(self) -> Self {
        Self {
            graphs: Graphs::QuickDecode,
            gdn_prefill: GdnPrefill::Triton,
            skip_mm_profiling: true,
            gpu_memory_percent: None,
            ..self
        }
    }

    pub fn serving(fast: bool, model_in_ram: bool, gpu_checkpoint: bool) -> Self {
        let capacity = WorkerCapacity::default();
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
            max_num_seqs: capacity.max_num_seqs,
            prefill_budget: capacity.max_num_batched_tokens,
            attention: AttentionBackend::Auto,
            gdn_prefill: GdnPrefill::Triton,
            linear: Linear::Auto,
            kv_dtype: KvDtype::Nvfp4,
            kv_bytes: BASE_KV_BYTES,
            gpu_memory_percent: None,
        }
    }

    pub fn with_capacity(mut self, capacity: WorkerCapacity, vram_bytes: Option<u64>) -> Self {
        self.max_num_seqs = capacity.max_num_seqs;
        self.prefill_budget = capacity.max_num_batched_tokens;
        self.kv_bytes = capacity.kv_cache_bytes(vram_bytes);
        self
    }

    pub(super) fn decode_capture_request_sizes(self) -> Vec<u32> {
        // Larger batches still run in eager mode. Bound graph captures to
        // limit cold-start time and leave room for the KV cache.
        let graph_limit = self.max_num_seqs.min(32);
        let mut decode_sizes: Vec<_> = [1, 2, 4, 8, 12, 16, 20, 24, 32]
            .into_iter()
            .filter(|&size| size < graph_limit)
            .collect();
        decode_sizes.push(graph_limit);
        decode_sizes
    }

    pub fn compilation(self) -> Value {
        let mut config = json!({
            "cudagraph_mode": self.graph_mode(),
            "decode_cudagraph_capture_request_sizes": self.decode_capture_request_sizes(),
        });
        match self.graphs {
            Graphs::QuickDecode => config["mode"] = json!("NONE"),
            Graphs::CompiledDecode => config["mode"] = json!("VLLM_COMPILE"),
            Graphs::Mixed(max) => {
                config["mode"] = json!("NONE");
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
        if let Some(percent) = self.gpu_memory_percent {
            add(
                "--gpu-memory-utilization",
                (f64::from(percent) / 100.0).to_string(),
            );
        } else {
            add("--kv-cache-memory-bytes", self.kv_bytes.to_string());
        }
        add("--max-num-seqs", self.max_num_seqs.to_string());
        add("--max-num-batched-tokens", self.prefill_budget.to_string());
        add("--scheduling-policy", "fcfs".into());
        add("--cache-aware-admission-window", "8".into());
        add("--cache-aware-admission-threshold", "0.5".into());
        add("--long-prefill-token-threshold", "3200".into());
        if self.gdn_prefill != GdnPrefill::Auto {
            add("--gdn-prefill-backend", self.gdn_prefill.flag().into());
        }
        let mut kernel = json!({"enable_jit_warmup": false});
        kernel["enable_flashinfer_autotune"] = json!(self.graphs == Graphs::CompiledDecode);
        if self.linear != Linear::Auto {
            kernel["linear_backend"] = json!(self.linear);
        }
        add("--kernel-config", kernel.to_string());
        if self.attention != AttentionBackend::Auto {
            add("--attention-backend", self.attention.flag().into());
        }
        add("--kv-cache-dtype", self.kv_dtype.flag().into());
        add(
            "--attention-config",
            json!({"indexer_kv_dtype": "fp8"}).to_string(),
        );
        if let Speculation::Fixed(depth) | Speculation::Adaptive(depth) = self.speculation {
            add("--speculative-config", json!({
                "method":"mtp",
                "num_speculative_tokens":depth,
                "index_share_for_mtp_iteration":true,
                "rejection_sample_method":"standard",
                "enable_adaptive_verification":matches!(self.speculation, Speculation::Adaptive(_)),
            }).to_string());
        }
        args
    }
}

impl AttentionBackend {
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
            Self::Auto => "auto",
        }
    }
}

pub const SIMPLE: &[&str] = &[
    "decode_quick",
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
    "bf16_kv",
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
        "decode_quick" => baseline.graphs = Graphs::QuickDecode,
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
        "attention_flash" => baseline.attention = AttentionBackend::FlashAttention,
        "attention_flashinfer" => baseline.attention = AttentionBackend::FlashInfer,
        "attention_triton" => baseline.attention = AttentionBackend::Triton,
        "gdn_flashinfer" => baseline.gdn_prefill = GdnPrefill::FlashInfer,
        "gdn_cutedsl" => baseline.gdn_prefill = GdnPrefill::CuteDsl,
        "linear_cutlass" => baseline.linear = Linear::Cutlass,
        "linear_marlin" => baseline.linear = Linear::Marlin,
        "linear_triton" => baseline.linear = Linear::Triton,
        "fp8_kv" => baseline.kv_dtype = KvDtype::Fp8,
        "bf16_kv" => baseline.kv_dtype = KvDtype::Bf16,
        "larger_kv" if baseline.gpu_memory_percent.is_some() => {
            baseline.gpu_memory_percent = Some(97);
        }
        "larger_kv" => baseline.kv_bytes += 4 << 30,
        _ => return None,
    }
    Some(baseline)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serving_uses_worker_capacity_for_the_engine_flags() {
        let profile = EngineProfile::tuned(true, true)
            .with_capacity(WorkerCapacity::default(), Some(96 << 30));
        let flags = profile.flags();
        assert!(
            flags
                .windows(2)
                .any(|pair| pair == ["--max-num-seqs", "16"])
        );
        assert!(
            flags
                .windows(2)
                .any(|pair| pair == ["--max-num-batched-tokens", "4096"])
        );
        assert_eq!(profile.kv_bytes, 36 << 30);
        assert_eq!(
            profile.compilation()["decode_cudagraph_capture_request_sizes"],
            json!([1, 2, 4, 8, 12, 16])
        );
        let manual = profile.with_capacity(
            WorkerCapacity {
                max_num_seqs: 3,
                max_num_batched_tokens: 2048,
                kv_cache_gib: 40,
            },
            None,
        );
        assert_eq!(manual.kv_bytes, 40 << 30);
        assert_eq!(
            manual.compilation()["decode_cudagraph_capture_request_sizes"],
            json!([1, 2, 3])
        );
    }

    #[test]
    fn auto_cache_and_prefill_flags_match_serving_policy() {
        let mut profile = EngineProfile::tuned(true, true);
        profile.gpu_memory_percent = Some(95);
        let flags = profile.flags();
        for args in [
            ["--gpu-memory-utilization", "0.95"],
            ["--cache-aware-admission-window", "8"],
            ["--cache-aware-admission-threshold", "0.5"],
            ["--long-prefill-token-threshold", "3200"],
        ] {
            assert!(flags.windows(2).any(|pair| pair == args));
        }
        assert!(
            !flags
                .iter()
                .any(|arg| arg == "--kv-cache-memory-bytes" || arg == "--gdn-prefill-backend")
        );
        let larger = resolve("larger_kv", profile, None).unwrap();
        assert_eq!(larger.gpu_memory_percent, Some(97));

        let fallback = profile.fixed_kv_fallback();
        assert_eq!(fallback.graphs, Graphs::QuickDecode);
        assert_eq!(fallback.gdn_prefill, GdnPrefill::Triton);
        assert_eq!(fallback.gpu_memory_percent, None);
        assert!(fallback.skip_mm_profiling);
        assert_eq!(fallback.speculation, profile.speculation);
        assert_eq!(fallback.kv_bytes, profile.kv_bytes);
    }

    #[test]
    fn tuned_serving_enables_fixed_mtp_independently_of_verified_tokenizer() {
        let profile = EngineProfile::tuned(true, true);
        assert!(profile.fastokens);
        assert!(profile.gpu_checkpoint);
        assert_eq!(profile.kv_dtype, KvDtype::Nvfp4);
        assert_eq!(profile.speculation, Speculation::Fixed(2));
        assert_eq!(profile.graph_mode(), "FULL_AND_PIECEWISE");
        assert_eq!(profile.compilation()["mode"], "NONE");
        let flags = profile.flags();
        assert!(
            flags
                .windows(2)
                .any(|pair| pair == ["--kv-cache-dtype", "nvfp4"])
        );
        assert!(
            flags
                .iter()
                .any(|flag| flag.contains(r#""enable_flashinfer_autotune":false"#))
        );
        let quick = resolve("decode_quick", profile, None).unwrap();
        assert_eq!(quick.compilation()["mode"], "NONE");
        assert_eq!(quick.kv_dtype, KvDtype::Nvfp4);
        assert_eq!(
            resolve("bf16_kv", profile, None).unwrap().kv_dtype,
            KvDtype::Bf16
        );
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
