use crate::engine::metrics::EngineMetrics;
use inferic_protocol::{Report, WorkerResources};
use std::time::Duration;
use tokio::{
    process::Command,
    sync::{mpsc, watch},
    time::Instant,
};

pub async fn sample(
    reports: &mpsc::Sender<Report>,
    client: reqwest::Client,
    mut serving: watch::Receiver<bool>,
    max_num_seqs: u32,
) {
    let mut timer = tokio::time::interval(Duration::from_secs(5));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut previous = None;
    let mut last_counters = None;
    loop {
        timer.tick().await;
        if serving.has_changed().unwrap_or(false) {
            last_counters = None;
        }
        let serving_now = *serving.borrow_and_update();
        let (cpu, memory, gpu, counters) = tokio::join!(
            tokio::fs::read_to_string("/proc/stat"),
            tokio::fs::read_to_string("/proc/meminfo"),
            gpu(),
            async {
                if !serving_now {
                    None
                } else {
                    crate::engine::metrics::live_metrics(&client)
                        .await
                        .map(|counters| (Instant::now(), counters))
                }
            },
        );
        let current = cpu.ok().and_then(|text| cpu_ticks(&text));
        let cpu_percent = current
            .zip(previous)
            .and_then(|(current, old)| cpu_percent(current, old));
        previous = current;
        let (ram_used_bytes, ram_total_bytes) = memory
            .ok()
            .and_then(|text| ram_bytes(&text))
            .map_or((None, None), |(used, total)| (Some(used), Some(total)));
        let (gpu_percent, vram_used_bytes, vram_total_bytes) = gpu
            .map_or((None, None, None), |(gpu, used, total)| {
                (Some(gpu), Some(used), Some(total))
            });
        let counters = counters.filter(|_| !serving.has_changed().unwrap_or(false));
        let [
            output_tokens_per_second,
            prompt_tokens_per_second,
            prefill_tokens_per_second,
        ] = token_rates(last_counters.as_ref(), counters.as_ref());
        let kv_cache_percent = counters
            .as_ref()
            .and_then(|(_, metrics)| metrics.kv_cache_percent);
        let engine = counters.as_ref().map(|(_, metrics)| {
            let mut engine =
                metrics.engine_since(last_counters.as_ref().map(|(_, previous)| previous));
            engine.max_num_seqs = Some(max_num_seqs);
            engine
        });
        last_counters = counters;
        let sample = WorkerResources {
            cpu_percent,
            gpu_percent,
            ram_used_bytes,
            ram_total_bytes,
            vram_used_bytes,
            vram_total_bytes,
            output_tokens_per_second,
            prefill_tokens_per_second,
            prompt_tokens_per_second,
            kv_cache_percent,
            engine,
        };
        if matches!(
            reports.try_send(Report::Resources { sample }),
            Err(mpsc::error::TrySendError::Closed(_))
        ) {
            return;
        }
    }
}

type Counters = (Instant, EngineMetrics);

fn token_rates(previous: Option<&Counters>, current: Option<&Counters>) -> [Option<f64>; 3] {
    let Some(((before, old), (now, new))) = previous.zip(current) else {
        return [None; 3];
    };
    new.rates_since(old, (*now - *before).as_secs_f64())
}

pub(crate) fn cpu_ticks(text: &str) -> Option<(u64, u64)> {
    let values = text
        .lines()
        .next()?
        .strip_prefix("cpu ")?
        .split_whitespace()
        .take(8)
        .map(str::parse::<u64>)
        .collect::<Result<Vec<_>, _>>()
        .ok()?;
    Some((
        values.iter().sum(),
        values.get(3)? + values.get(4).unwrap_or(&0),
    ))
}

pub(crate) fn cpu_percent(
    (total, idle): (u64, u64),
    (old_total, old_idle): (u64, u64),
) -> Option<f64> {
    let duration = total.checked_sub(old_total)?;
    let busy = duration.checked_sub(idle.checked_sub(old_idle)?)?;
    (duration > 0).then(|| 100. * busy as f64 / duration as f64)
}

fn ram_bytes(text: &str) -> Option<(u64, u64)> {
    let read = |field: &str| -> Option<u64> {
        let value = text.lines().find_map(|line| line.strip_prefix(field))?;
        value
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?
            .checked_mul(1024)
    };
    let total = read("MemTotal:")?;
    Some((total.checked_sub(read("MemAvailable:")?)?, total))
}

pub(crate) async fn gpu() -> Option<(f64, u64, u64)> {
    let output = tokio::time::timeout(
        Duration::from_secs(2),
        Command::new("nvidia-smi")
            .args([
                "--query-gpu=utilization.gpu,memory.used,memory.total",
                "--format=csv,noheader,nounits",
            ])
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    gpu_values(std::str::from_utf8(&output.stdout).ok()?)
}

fn gpu_values(text: &str) -> Option<(f64, u64, u64)> {
    // Inferic places one GPU per worker.
    let mut values = text.lines().next()?.split(',').map(str::trim);
    let load = values.next()?.parse::<f64>().ok()?;
    let used = values
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024 * 1024)?;
    let total = values
        .next()?
        .parse::<u64>()
        .ok()?
        .checked_mul(1024 * 1024)?;
    ((0. ..=100.).contains(&load) && used <= total && total > 0).then_some((load, used, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measures_linux_host_and_nvidia_usage() {
        assert_eq!(cpu_ticks("cpu  4 0 2 12 1 0 1 0 4 0\n"), Some((20, 13)));
        assert_eq!(
            ram_bytes("MemTotal: 1024 kB\nMemAvailable: 256 kB"),
            Some((786432, 1048576))
        );
        assert_eq!(
            gpu_values("75, 512, 1024"),
            Some((75., 536870912, 1073741824))
        );
        assert_eq!(gpu_values("N/A, 512, 1024"), None);
    }
}
