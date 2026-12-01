use super::evidence::Journal;
use crate::{
    engine::{self, ENGINE_NAME, Engine},
    resources,
};
use inferic_protocol::benchmark::Evidence;
use reqwest::Client;
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    process::Stdio,
    sync::atomic::Ordering,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, BufReader, Lines},
    process::{Child, ChildStdout, Command},
    time::{Instant, MissedTickBehavior, interval, timeout},
};

const GPU_COLS: &[&str] = &[
    "name",
    "uuid",
    "pci.device_id",
    "pci.bus_id",
    "compute_cap",
    "memory.total",
    "driver_version",
    "mig.mode.current",
];
const GPU_KEYS: &[&str] = &[
    "name",
    "device_uuid",
    "pci_device_id",
    "pci_bus_id",
    "compute_capability",
    "vram_mib",
    "driver_version",
    "mig_mode",
];
const USAGE_COLS: &[&str] = &[
    "utilization.gpu",
    "utilization.memory",
    "memory.used",
    "memory.total",
    "power.draw",
    "power.limit",
    "temperature.gpu",
    "clocks.current.sm",
    "clocks.current.memory",
    "pstate",
    "clocks_event_reasons.active",
];
const USAGE_KEYS: &[&str] = &[
    "gpu_percent",
    "memory_controller_percent",
    "vram_used_mib",
    "vram_total_mib",
    "power_w",
    "power_limit_w",
    "temperature_c",
    "sm_clock_mhz",
    "memory_clock_mhz",
    "performance_state",
    "throttle_reasons",
];

fn nvidia() -> Command {
    let mut command = Command::new("nvidia-smi");
    command.kill_on_drop(true);
    command
}

fn csv(text: &str, keys: &[&str]) -> Value {
    let mut missing = Map::new();
    let mut values = Map::new();
    let mut fields = text.split(',').map(str::trim);
    for &key in keys {
        let data = fields
            .next()
            .filter(|s| !s.is_empty() && !s.starts_with('[') && *s != "N/A");
        values.insert(
            key.into(),
            data.map_or(Value::Null, |s| {
                if key.ends_with("_mib")
                    || key.ends_with("_mhz")
                    || key.ends_with("_percent")
                    || key.ends_with("_w")
                    || key == "temperature_c"
                {
                    s.parse::<f64>().ok().map_or(Value::Null, |n| json!(n))
                } else {
                    json!(s.chars().take(150).collect::<String>())
                }
            }),
        );
        if values[key].is_null() {
            missing.insert(key.into(), json!("NVIDIA driver did not report this field"));
        }
    }
    values.insert("missing".into(), Value::Object(missing));
    Value::Object(values)
}

pub async fn hardware() -> Value {
    let gpu = async {
        let query = format!("--query-gpu={}", GPU_COLS.join(","));
        let output = timeout(
            Duration::from_secs(3),
            nvidia()
                .args([&query, "--format=csv,noheader,nounits"])
                .output(),
        )
        .await
        .ok()?
        .ok()?;
        output.status.success().then(|| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .take(16)
                .map(|line| csv(line, GPU_KEYS))
                .collect::<Vec<_>>()
        })
    };
    let cuda = async {
        let output = timeout(Duration::from_secs(3), nvidia().args(["-q", "-x"]).output())
            .await
            .ok()?
            .ok()?;
        let output = std::str::from_utf8(&output.stdout).ok()?;
        output
            .split_once("<cuda_version>")?
            .1
            .split_once("</cuda_version>")
            .map(|(version, _)| version.to_owned())
    };
    let (gpu, cuda, mem) = tokio::join!(gpu, cuda, tokio::fs::read_to_string("/proc/meminfo"));
    let ram = mem
        .ok()
        .as_deref()
        .and_then(|mem| mem_field(mem, "MemTotal:"));
    json!({
        "gpu_count":gpu.as_ref().map(Vec::len),"gpus":gpu,
        "host_vcpus":std::thread::available_parallelism().ok().map(|n|n.get()),
        "host_ram_bytes":ram,"cuda_driver_max_version":cuda,
        "missing_sources":{"gpu":gpu.is_none().then_some("nvidia-smi query unavailable"),
            "host_ram_bytes":ram.is_none().then_some("MemTotal unavailable"),
            "cuda_driver_max_version":cuda.is_none().then_some("Driver did not report CUDA version")},
    })
}

fn mem_field(text: &str, key: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix(key))?
        .split_whitespace()
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024)
}

pub async fn free_mib() -> Option<u64> {
    let output = timeout(
        Duration::from_secs(3),
        nvidia()
            .args(["--query-gpu=memory.free", "--format=csv,noheader,nounits"])
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| line.trim().parse::<u64>().ok())
        .collect::<Option<Vec<_>>>()?
        .into_iter()
        .min()
}

fn gpu_collector(columns: &[&str]) -> Option<(Child, Lines<BufReader<ChildStdout>>)> {
    let mut child = nvidia()
        .arg(format!("--query-gpu={}", columns.join(",")))
        .args(["--format=csv,noheader,nounits", "--loop-ms=1000"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let lines = BufReader::new(child.stdout.take()?).lines();
    Some((child, lines))
}

pub async fn resources(engine: &Engine, journal: &Journal) {
    let mut gpu = gpu_collector(USAGE_COLS);
    let mut tried_without_throttle = false;
    let mut last_cpu = None;
    let mut scope = None;
    let mut previous_usage = None;
    let mut scope_generation = u64::MAX;
    let mut interval = interval(Duration::from_secs(1));
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        interval.tick().await;
        let phase = journal.phase.borrow().clone();
        let reading = async {
            let (_, lines) = gpu.as_mut()?;
            timeout(Duration::from_millis(700), lines.next_line())
                .await
                .ok()
                .and_then(Result::ok)
        };
        let (gpu_data, stat, mem, load, disk) = tokio::join!(
            reading,
            tokio::fs::read_to_string("/proc/stat"),
            tokio::fs::read_to_string("/proc/meminfo"),
            tokio::fs::read_to_string("/proc/loadavg"),
            tokio::fs::read_to_string("/proc/diskstats"),
        );
        if matches!(gpu_data, Some(None)) && !tried_without_throttle {
            gpu = gpu_collector(&USAGE_COLS[..USAGE_COLS.len() - 1]);
            tried_without_throttle = true;
        }
        let gpu_data = gpu_data.flatten().map(|line| csv(&line, USAGE_KEYS));
        let cpu = stat.ok().as_deref().and_then(resources::cpu_ticks);
        let cpu_percent = cpu
            .zip(last_cpu)
            .and_then(|(new, old)| resources::cpu_percent(new, old));
        last_cpu = cpu;
        if scope_generation != phase.generation {
            scope = None;
            previous_usage = None;
            scope_generation = phase.generation;
        }
        if scope.is_none() && phase.name != "starting" && phase.name != "restoring" {
            scope = cgroup_path(engine).await;
        }
        let (engine_cpu, engine_rss) = match scope.as_deref() {
            Some(scope) => {
                let (cpu, mem) = tokio::join!(
                    tokio::fs::read_to_string(scope.join("cpu.stat")),
                    tokio::fs::read_to_string(scope.join("memory.stat")),
                );
                let at = Instant::now();
                let usage = cpu
                    .ok()
                    .as_deref()
                    .and_then(|s| find_number(s, "usage_usec "));
                let percent =
                    usage
                        .zip(previous_usage)
                        .and_then(|(current, (prior, previous_at))| {
                            let span: Duration = at - previous_at;
                            (span.as_secs_f64() > 0.0)
                                .then(|| {
                                    current
                                        .checked_sub(prior)
                                        .map(|n| n as f64 / span.as_secs_f64() / 10_000.0)
                                })
                                .flatten()
                        });
                previous_usage = usage.map(|n| (n, at));
                (
                    percent,
                    mem.ok().as_deref().and_then(|s| find_number(s, "anon ")),
                )
            }
            None => (None, None),
        };
        let run_queue = load.ok().as_deref().and_then(|load| {
            load.split_whitespace()
                .nth(3)
                .and_then(|r| r.split_once('/'))
                .and_then(|(running, _)| running.parse::<u32>().ok())
        });
        if journal.phase.borrow().generation == phase.generation {
            journal.sample(Evidence::Resource(json!({
                "engine_generation":phase.generation,"gpu":gpu_data,"host_cpu_percent":cpu_percent,
                "engine_cpu_percent":engine_cpu,"engine_rss_bytes":engine_rss,
                "available_ram_bytes":mem.ok().as_deref().and_then(|m|mem_field(m,"MemAvailable:")),
                "host_run_queue":run_queue,"disks":disk.ok().as_deref().map(disk_io),
                "target_concurrency":phase.concurrency,"in_flight":journal.in_flight.load(Ordering::Acquire),
                "sampling_ms":1000,"engine_rss_method":"cgroup v2 anonymous bytes, approximate",
                "missing_fields_reason":"unavailable procfs/cgroup data, first sample or engine restarting; GPU fields depend on driver",
            })));
        }
    }
}

fn find_number(text: &str, prefix: &str) -> Option<u64> {
    text.lines()
        .find_map(|line| line.strip_prefix(prefix))?
        .trim()
        .parse()
        .ok()
}

async fn cgroup_path(engine: &Engine) -> Option<std::path::PathBuf> {
    let pid = timeout(
        Duration::from_secs(1),
        engine
            .docker
            .output(["inspect", "--format", "{{.State.Pid}}", ENGINE_NAME]),
    )
    .await
    .ok()?
    .ok()?
    .trim()
    .parse::<u32>()
    .ok()
    .filter(|p| *p > 0)?;
    let cgroup = tokio::fs::read_to_string(format!("/proc/{pid}/cgroup"))
        .await
        .ok()?;
    let group = cgroup.lines().find_map(|line| line.strip_prefix("0::/"))?;
    (!group.is_empty()).then(|| std::path::Path::new("/sys/fs/cgroup").join(group))
}

fn disk_io(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            let device = *fields.get(2)?;
            if device.starts_with("loop") || device.starts_with("ram") {
                return None;
            }
            Some(
                json!({"device":device, "read_sectors":fields.get(5)?.parse::<u64>().ok()?,
            "written_sectors":fields.get(9)?.parse::<u64>().ok()?,
            "io_ms":fields.get(12)?.parse::<u64>().ok()?}),
            )
        })
        .take(32)
        .collect()
}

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
    let url = engine::responses_url().replace("/v1/responses", "/metrics");
    let response = client
        .get(url)
        .timeout(Duration::from_millis(900))
        .send()
        .await
        .ok()?;
    let text = response.error_for_status().ok()?.text().await.ok()?;
    Some(parse_metrics(&text))
}

fn parse_metrics(text: &str) -> BTreeMap<String, f64> {
    let mut metrics = BTreeMap::new();
    for line in text.lines().filter_map(|line| line.strip_prefix("vllm:")) {
        let Some((series, number)) = line.rsplit_once(' ') else {
            continue;
        };
        let name = series.split('{').next().unwrap_or_default();
        if METRIC_NAMES.contains(&name)
            && let Ok(n) = number.parse::<f64>()
            && n.is_finite()
        {
            *metrics.entry(name.to_owned()).or_default() += n;
        }
    }
    metrics
}

pub async fn engine_metrics(client: &Client, journal: &Journal) {
    let mut interval = interval(Duration::from_secs(2));
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut previous = None::<(u64, Instant, BTreeMap<String, f64>)>;
    let mut epoch = 0_u64;
    loop {
        interval.tick().await;
        let generation = journal.phase.borrow().generation;
        let counters = metrics(client).await;
        if journal.phase.borrow().generation != generation {
            continue;
        }
        let now = Instant::now();
        let mut rates = BTreeMap::new();
        let mut reset = false;
        if let (Some(counters), Some((old_generation, old_at, old))) = (&counters, &previous) {
            reset = *old_generation != generation
                || counters.iter().any(|(key, val)| {
                    key.ends_with("_total") && old.get(key).is_some_and(|old| old > val)
                });
            if reset {
                epoch += 1;
            }
            if !reset {
                for key in ["generation_tokens_total", "prompt_tokens_total"] {
                    if let Some((current, previous)) = counters.get(key).zip(old.get(key)) {
                        rates.insert(key, (current - previous) / (now - *old_at).as_secs_f64());
                    }
                }
            }
        }
        if let Some(counters) = &counters {
            previous = Some((generation, now, counters.clone()));
        }
        journal.sample(Evidence::Metrics(json!({
            "engine_generation":generation,"counter_epoch":epoch,"counter_reset":reset,
            "counters":counters,"rates_per_second":rates,"sampling_ms":2000,
            "missing_reason":"vLLM did not export the metric, or the engine was restarting"
        })));
    }
}

pub fn graph_row(line: &str) -> Option<Value> {
    let values: Vec<_> = line
        .trim()
        .strip_prefix('|')?
        .strip_suffix('|')?
        .split('|')
        .map(str::trim)
        .collect();
    if values.len() != 5
        || !matches!(
            values[3],
            "FULL" | "PIECEWISE" | "NONE" | "FULL_DECODE_ONLY"
        )
    {
        return None;
    }
    Some(json!({"scheduled_tokens":values[0].parse::<u64>().ok()?,
        "padded_tokens":values[1].parse::<u64>().ok()?,
        "padding_tokens":values[2].parse::<u64>().ok()?,
        "dispatch":values[3],"count":values[4].parse::<u64>().ok()?}))
}

pub fn diagnostic(line: &str) -> Option<Value> {
    let (engine_utc, line) = line
        .split_once(' ')
        .filter(|(stamp, _)| stamp.ends_with('Z') && stamp.contains('T'))
        .map_or((None, line), |(stamp, line)| (Some(stamp), line));
    if let Some(graph) = graph_row(line) {
        return Some(
            json!({"source":"vllm","severity":"info","engine_utc":engine_utc,"graph":graph}),
        );
    }
    let lower = line.to_ascii_lowercase();
    if lower.contains("://")
        || [
            "authorization",
            "bearer ",
            "password",
            "secret",
            "token_ids",
            "input_ids",
            "prompt=",
            "prompt: ",
            "api_key",
            "x-amz-",
            "signed_url",
            "request body",
            "data:image",
        ]
        .iter()
        .any(|word| lower.contains(word))
    {
        return None;
    }
    let relevant = [
        "backend",
        "cuda graph",
        "cudagraph",
        "inferic_startup",
        "inferic_profile",
        "captur",
        "warmup",
        "out of memory",
        "engine core",
        "runtimeerror",
        "speculative",
        "loading model",
        "fp8",
    ];
    if !relevant.iter().any(|word| lower.contains(word)) {
        return None;
    }
    let severity = if line.contains("ERROR") || lower.contains("out of memory") {
        "error"
    } else if line.contains("WARNING") {
        "warning"
    } else {
        "info"
    };
    let excerpt: String = line.chars().filter(|c| !c.is_control()).take(480).collect();
    Some(
        json!({"source":"vllm","severity":severity,"engine_utc":engine_utc,"excerpt":excerpt,
        "truncated":line.len()>excerpt.len()}),
    )
}

pub async fn logs(engine: &Engine, journal: &Journal) {
    let mut interval = interval(Duration::from_secs(2));
    interval.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut seen = HashSet::new();
    let mut current = String::new();
    loop {
        interval.tick().await;
        let phase = journal.phase.borrow().clone();
        let container = timeout(
            Duration::from_secs(1),
            engine
                .docker
                .output(["inspect", "--format", "{{.Id}}", ENGINE_NAME]),
        )
        .await
        .ok()
        .and_then(Result::ok);
        let Some(container) = container else { continue };
        if current != container {
            current = container;
            seen.clear();
        }
        let Some(logs) = engine.docker.startup_logs(&current).await else {
            continue;
        };
        if journal.phase.borrow().generation != phase.generation {
            continue;
        }
        if seen.len() > 16_000 {
            seen.clear();
            journal.sample(Evidence::Dropped(
                json!({"reason":"engine log deduplication window reset"}),
            ));
        }
        for line in logs.lines() {
            let hash = std::hash::BuildHasher::hash_one(seen.hasher(), line);
            if seen.insert(hash)
                && let Some(mut event) = diagnostic(line)
            {
                event["engine_generation"] = json!(phase.generation);
                if let Some(graph) = event.get("graph") {
                    journal.observe_graph(phase.generation, graph);
                }
                journal.sample(Evidence::Log(event));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_rows_explain_missing_fields_and_only_parse_allowlisted_metrics() {
        let gpu = csv("80, [Not Supported], 4000", USAGE_KEYS);
        assert_eq!(gpu["gpu_percent"], 80.0);
        assert!(gpu["memory_controller_percent"].is_null());
        assert!(gpu["missing"]["memory_controller_percent"].is_string());
        let metrics = parse_metrics(
            "vllm:num_requests_running{engine=\"0\"} 4\nvllm:other{data=\"hidden\"} 16\nvllm:prompt_tokens_total 100",
        );
        assert_eq!(metrics.len(), 2);
        assert_eq!(metrics["num_requests_running"], 4.0);
    }

    #[test]
    fn engine_diagnostics_drop_sensitive_lines_and_keep_numeric_dispatch() {
        assert!(diagnostic("ERROR CUDA backend HF token_ids=[1,2,3]").is_none());
        assert!(
            diagnostic("WARNING backend URL https://example.invalid/?X-Amz-Signature=abc")
                .is_none()
        );
        let graph =
            diagnostic("2026-01-01T00:00:00.0Z | 219 | 256 | 37 | PIECEWISE | 21 |").unwrap();
        assert_eq!(graph["graph"]["padding_tokens"], 37);
        assert_eq!(graph["graph"]["count"], 21);
        assert_eq!(graph["engine_utc"], "2026-01-01T00:00:00.0Z");
    }
}
