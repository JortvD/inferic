use crate::{
    docker::EngineDocker,
    telemetry::{Phase, transfer},
};
use inferic_protocol::{PhaseStatus, Report, Transfer, WorkerPhase};
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::mpsc;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Event {
    StartModel,
    CheckpointFilesystem(bool),
    Shards {
        percent: u8,
        count: Option<(usize, usize)>,
    },
    ShardsLoaded(u64),
    ModelLoaded(u64),
    GraphProgress(u8),
    GraphsCaptured(u64),
    ProfileComplete(u64),
    StartApi,
    Tokenizer(&'static str),
}

fn duration_ms(tail: &str) -> Option<u64> {
    let tail = tail.trim_start();
    let end = tail.find(|c: char| !c.is_ascii_digit() && c != '.')?;
    let unit = tail[end..].trim_start();
    if !unit.starts_with('s') {
        return None;
    }
    let duration = Duration::try_from_secs_f64(tail[..end].parse().ok()?).ok()?;
    u64::try_from(duration.as_millis()).ok()
}

fn parse(line: &str) -> Option<Event> {
    let line = line.to_ascii_lowercase();
    if line.contains("rustfrontend") && line.contains("tiktoken.model") {
        if line.contains("loading tokenizer with riptoken") {
            return Some(Event::Tokenizer("riptoken"));
        }
        if line.contains("loading tokenizer with tiktoken-rs")
            || line.contains("falling back to tiktoken-rs")
        {
            return Some(Event::Tokenizer("tiktoken-rs"));
        }
    }
    if line.contains("starting to load model") || line.contains("loading model from scratch") {
        return Some(Event::StartModel);
    }
    for (marker, build) in [
        (
            "loading weights took ",
            Event::ShardsLoaded as fn(u64) -> Event,
        ),
        ("capture cuda graph took ", Event::GraphsCaptured),
        ("graph capturing finished in ", Event::GraphsCaptured),
        ("graph capture finished in ", Event::GraphsCaptured),
    ] {
        if let Some((_, tail)) = line.split_once(marker) {
            return duration_ms(tail).map(build);
        }
    }
    if line.contains("init engine (") {
        return duration_ms(line.split_once(" took ")?.1).map(Event::ProfileComplete);
    }
    if line.contains("model loading took ") || line.contains("model loading consumed ") {
        let (_, tail) = line
            .rsplit_once(" and ")
            .or_else(|| line.split_once("model loading took "))?;
        return duration_ms(tail).map(Event::ModelLoaded);
    }
    if let Some((_, tail)) = line.split_once("filesystem type for checkpoints: ") {
        return Some(Event::CheckpointFilesystem(tail.starts_with("tmpfs.")));
    }
    if let Some((_, tail)) = line
        .split_once("loading safetensors checkpoint shards")
        .or_else(|| line.split_once("multi-thread loading shards"))
    {
        let (_, tail) = tail.split_once(':')?;
        let (percent, rest) = tail.split_once('%')?;
        let percent = percent
            .trim()
            .parse::<u8>()
            .ok()
            .filter(|value| *value <= 100)?;
        let count = rest.split_whitespace().find_map(|token| {
            let (done, total) = token.trim_matches('|').split_once('/')?;
            let (done, total) = (done.parse().ok()?, total.parse().ok()?);
            (total > 0 && done <= total).then_some((done, total))
        });
        return Some(Event::Shards { percent, count });
    }
    if line.contains("capturing cuda graph") {
        let label = line.split_once("capturing cuda graph")?.1;
        let (header, _) = label.split_once('%')?;
        let digits = header
            .trim_end()
            .rsplit(|c: char| !c.is_ascii_digit())
            .next()?;
        return digits
            .parse::<u8>()
            .ok()
            .filter(|value| *value <= 100)
            .map(Event::GraphProgress);
    }
    if line.contains("starting vllm api server") || line.contains("application startup complete") {
        return Some(Event::StartApi);
    }
    None
}

fn milestones(log: &str) -> Vec<(u64, Event)> {
    let mut events = Vec::new();
    for line in log.lines() {
        let Some((stamp, text)) = line.split_once(' ') else {
            continue;
        };
        let Ok(at) = OffsetDateTime::parse(stamp, &Rfc3339) else {
            continue;
        };
        let Ok(at) = u64::try_from(at.unix_timestamp_nanos() / 1_000_000) else {
            continue;
        };
        events.extend(text.split('\r').filter_map(parse).map(|event| (at, event)));
    }
    events.sort_by_key(|(at, _)| *at);
    events
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Clone, Copy)]
enum Stage {
    Container,
    Device,
    Model,
    Filesystem,
    Weights,
    Profile,
    Graphs,
    Api,
}

impl Stage {
    const ALL: [Self; 8] = [
        Self::Container,
        Self::Device,
        Self::Model,
        Self::Filesystem,
        Self::Weights,
        Self::Profile,
        Self::Graphs,
        Self::Api,
    ];

    fn labels(self) -> (&'static str, &'static str) {
        match self {
            Self::Container => ("container", "Launch the vLLM container"),
            Self::Device => ("device", "Initialize vLLM and CUDA"),
            Self::Model => ("load_model", "Load the model onto the GPU"),
            Self::Filesystem => ("filesystem", "Verify the checkpoint filesystem"),
            Self::Weights => ("shards", "Read safetensors checkpoint shards"),
            Self::Profile => ("profile", "Profile, allocate KV cache, and warm up"),
            Self::Graphs => ("graphs", "Capture CUDA graphs"),
            Self::Api => ("endpoint", "Wait for the model endpoint"),
        }
    }
}

struct Step {
    started: u64,
    detail: String,
    transfer: Option<Transfer>,
    status: PhaseStatus,
}

#[derive(serde::Deserialize)]
struct ExactTiming<'a> {
    stage: &'a str,
    start_ms: u64,
    elapsed_ms: u64,
    status: PhaseStatus,
}

impl<'a> ExactTiming<'a> {
    fn parse(line: &'a str) -> Option<Self> {
        let (_, payload) = line.split_once("INFERIC_STARTUP ")?;
        serde_json::from_str(payload).ok()
    }

    fn title(&self) -> Option<&'static str> {
        match self.stage {
            "cuda_init" => Some("Initialize CUDA and GPU worker"),
            "model_construct" => Some("Construct model"),
            "load_weights" => Some("Load model weights"),
            "wait_weights" => Some("Wait for verified model weights"),
            "vision_profile" => Some("Profile multimodal memory"),
            "text_profile" => Some("Profile text generation"),
            "text_profile_forward" => Some("Run the text profile forward pass"),
            "text_profile_sampler" => Some("Run the text profile sampler"),
            "text_profile_sampler_logits" => Some("Compute text profile logits"),
            "text_profile_sampler_default" => Some("Sample with default parameters"),
            "text_profile_sampler_warmup" => Some("Sample with warmup parameters"),
            "text_profile_sync" => Some("Synchronize the text profile with the GPU"),
            "text_profile_cleanup" => Some("Release text profile buffers"),
            "kv_allocate" => Some("Allocate KV cache"),
            "kv_initialize" => Some("Initialize KV cache layout"),
            "connector" => Some("Register checkpoint connector"),
            "warmup" => Some("Warm up GPU execution"),
            "graph_capture" => Some("Capture CUDA graphs"),
            _ => None,
        }
    }
}

pub(super) struct Startup<'a> {
    reports: &'a mpsc::Sender<Report>,
    key: &'static str,
    parent: &'a Phase<'a>,
    steps: [Option<Step>; Stage::ALL.len()],
    seen: HashSet<(u64, Event)>,
    graph_pass: usize,
    exact: HashMap<String, (u64, PhaseStatus, u64)>,
    tokenizer: Option<(u64, &'static str)>,
}

impl<'a> Startup<'a> {
    pub(super) fn new(
        reports: &'a mpsc::Sender<Report>,
        key: &'static str,
        parent: &'a Phase<'a>,
    ) -> Self {
        Self {
            reports,
            key,
            parent,
            steps: Default::default(),
            seen: HashSet::new(),
            graph_pass: 1,
            exact: HashMap::new(),
            tokenizer: None,
        }
    }

    pub(super) async fn launch(&mut self, at: u64) {
        self.start(
            Stage::Container,
            at,
            "Starting the vLLM image on the selected Docker daemon.",
        )
        .await;
    }

    pub(super) async fn container_started(&mut self, at: u64) {
        self.complete(Stage::Container, at, None, "Docker started the container.")
            .await;
        self.start(
            Stage::Device,
            at,
            "Waiting for vLLM to initialize its engine and start loading the model.",
        )
        .await;
    }

    async fn emit(&self, stage: Stage, at: u64, progress: bool) {
        let Some(step) = &self.steps[stage as usize] else {
            return;
        };
        let (suffix, title) = stage.labels();
        let (key, title) = if matches!(stage, Stage::Graphs) && self.graph_pass > 1 {
            (
                format!("{}/{suffix}_{}", self.key, self.graph_pass),
                format!("{title} · pass {}", self.graph_pass),
            )
        } else {
            (format!("{}/{suffix}", self.key), title.to_owned())
        };
        let update = WorkerPhase {
            key,
            title,
            status: step.status,
            elapsed_ms: at.saturating_sub(step.started),
            measured_start_ms: Some(step.started),
            detail: Some(step.detail.clone()),
            transfer: step.transfer,
        };
        tracing::info!(
            profile = self.key,
            milestone = suffix,
            graph_pass = ?matches!(stage, Stage::Graphs).then_some(self.graph_pass),
            ?update.status,
            elapsed_ms = update.elapsed_ms,
            observed_at_ms = at,
            ?update.transfer,
            detail = %step.detail,
            "vLLM startup milestone"
        );
        let report = Report::WorkerPhase { update };
        if progress {
            let _ = self.reports.try_send(report);
        } else {
            let _ = self.reports.send(report).await;
        }
    }

    async fn start(&mut self, stage: Stage, at: u64, detail: &str) {
        if self.steps[stage as usize].is_none() {
            self.steps[stage as usize] = Some(Step {
                started: at,
                detail: detail.into(),
                transfer: None,
                status: PhaseStatus::Running,
            });
            self.parent.progress(Some(detail.into()), None);
            self.emit(stage, at, false).await;
        }
    }

    async fn complete(&mut self, stage: Stage, at: u64, duration: Option<u64>, detail: &str) {
        let slot = &mut self.steps[stage as usize];
        if slot
            .as_ref()
            .is_some_and(|step| step.status != PhaseStatus::Running)
        {
            return;
        }
        let step = slot.get_or_insert_with(|| Step {
            started: at,
            detail: String::new(),
            status: PhaseStatus::Running,
            transfer: None,
        });
        if let Some(ms) = duration {
            step.started = at.saturating_sub(ms);
        }
        step.status = PhaseStatus::Done;
        step.detail = detail.into();
        if matches!(stage, Stage::Weights)
            && let Some(transfer) = &mut step.transfer
        {
            transfer.files = transfer.total_files;
        }
        self.emit(stage, at, false).await;
    }

    async fn progress(
        &mut self,
        stage: Stage,
        at: u64,
        detail: String,
        transfer: Option<Transfer>,
    ) {
        if let Some(step) = &mut self.steps[stage as usize]
            && step.status == PhaseStatus::Running
            && step.detail != detail
        {
            step.detail = detail.clone();
            step.transfer = transfer;
            self.parent.progress(Some(detail), None);
            self.emit(stage, at, true).await;
        }
    }

    pub(super) async fn sample(&mut self, docker: &EngineDocker, container: &str) {
        if let Some(log) = docker.startup_logs(container).await {
            for timing in log.lines().filter_map(ExactTiming::parse) {
                self.observe_exact(timing).await;
            }
            for (at, event) in milestones(&log) {
                if self.seen.insert((at, event)) {
                    self.observe(at, event).await;
                }
            }
        }
    }

    async fn observe_exact(&mut self, timing: ExactTiming<'_>) {
        let Some(title) = timing.title() else { return };
        let observed = (timing.start_ms, timing.status, timing.elapsed_ms);
        let key = format!("{}/timing/{}", self.key, timing.stage);
        if self.exact.get(&key).is_some_and(|entry| {
            *entry == observed
                || entry.0 > timing.start_ms
                || (entry.0 == timing.start_ms && entry.1 != PhaseStatus::Running)
        }) {
            return;
        }
        self.exact.insert(key.clone(), observed);
        tracing::info!(
            attempt = self.key, stage = timing.stage, elapsed_ms = timing.elapsed_ms,
            status = ?timing.status, "vLLM startup timing"
        );
        let _ = self
            .reports
            .send(Report::WorkerPhase {
                update: WorkerPhase {
                    key,
                    title: title.into(),
                    status: timing.status,
                    elapsed_ms: timing.elapsed_ms,
                    measured_start_ms: Some(timing.start_ms),
                    detail: (timing.status == PhaseStatus::Skipped)
                        .then(|| "Multimodal profiling is disabled for this attempt.".into()),
                    transfer: None,
                },
            })
            .await;
    }

    async fn observe(&mut self, at: u64, event: Event) {
        use Stage::*;
        if matches!(event, Event::GraphProgress(_) | Event::GraphsCaptured(_))
            && self.steps[Graphs as usize]
                .as_ref()
                .is_some_and(|step| step.status == PhaseStatus::Done)
        {
            self.steps[Graphs as usize] = None;
            self.graph_pass += 1;
        }
        match event {
            Event::StartModel | Event::Shards { .. } => {
                self.complete(Device, at, None, "vLLM began loading the model.")
                    .await;
                self.start(
                    Model,
                    at,
                    "vLLM is loading the model and preparing its weights.",
                )
                .await;
                if let Event::Shards { percent, count } = event {
                    self.start(Weights, at, "vLLM is reading safetensors shards.")
                        .await;
                    let counters = count.and_then(|(done, total)| transfer(0, 0, done, total));
                    self.progress(
                        Weights,
                        at,
                        format!("Loading safetensors shards · {percent}%"),
                        counters,
                    )
                    .await;
                }
            }
            Event::CheckpointFilesystem(tmpfs) => {
                let detail = if tmpfs {
                    "vLLM confirmed that it is reading checkpoints from tmpfs."
                } else {
                    "vLLM reported a checkpoint filesystem other than tmpfs."
                };
                self.complete(Filesystem, at, None, detail).await;
            }
            Event::ShardsLoaded(ms) => {
                self.complete(
                    Weights,
                    at,
                    Some(ms),
                    &format!(
                        "vLLM reported {:.2}s to read the weights.",
                        ms as f64 / 1000.0
                    ),
                )
                .await;
            }
            Event::ModelLoaded(ms) => {
                if self.steps[Weights as usize].is_some() {
                    self.complete(Weights, at, None, "vLLM finished reading the shards.")
                        .await;
                }
                self.complete(
                    Model,
                    at,
                    Some(ms),
                    &format!(
                        "vLLM reported {:.2}s to load the model.",
                        ms as f64 / 1000.0
                    ),
                )
                .await;
                self.start(
                    Profile,
                    at,
                    "Profiling GPU memory, allocating KV cache, and warming up the model.",
                )
                .await;
            }
            Event::GraphProgress(percent) => {
                self.start(Graphs, at, "vLLM is capturing CUDA graphs.")
                    .await;
                self.progress(
                    Graphs,
                    at,
                    format!("Capturing CUDA graphs · current pass {percent}%"),
                    None,
                )
                .await;
            }
            Event::GraphsCaptured(ms) => {
                self.complete(
                    Graphs,
                    at,
                    Some(ms),
                    &format!(
                        "vLLM reported {:.2}s for CUDA graph capture.",
                        ms as f64 / 1000.0
                    ),
                )
                .await;
            }
            Event::ProfileComplete(ms) => {
                self.complete(Profile, at, Some(ms), &format!("vLLM reported {:.2}s for profiling, KV cache allocation, and warmup. This interval can include CUDA graph capture.", ms as f64 / 1000.0)).await;
                self.start(
                    Api,
                    at,
                    "vLLM completed warmup. Waiting for the model endpoint.",
                )
                .await;
            }
            Event::StartApi => {
                self.start(
                    Api,
                    at,
                    "The vLLM HTTP server is starting. Checking the model and context window.",
                )
                .await;
            }
            Event::Tokenizer(backend) => self.tokenizer = Some((at, backend)),
        }
    }

    pub(super) async fn finish(&mut self, at: u64, ready: bool) {
        if ready {
            self.complete(
                Stage::Api,
                at,
                None,
                "The model endpoint responded with the configured context window.",
            )
            .await;
            if let Some((started, backend)) = self.tokenizer {
                let _ = self
                    .reports
                    .send(Report::WorkerPhase {
                        update: WorkerPhase {
                            key: format!("{}/tokenizer", self.key),
                            title: "Load the Rust tokenizer".into(),
                            status: PhaseStatus::Done,
                            elapsed_ms: at.saturating_sub(started),
                            measured_start_ms: Some(started),
                            detail: Some(format!(
                                "The Rust frontend loaded tiktoken.model with {backend}."
                            )),
                            transfer: None,
                        },
                    })
                    .await;
            }
        }
        for stage in Stage::ALL {
            if let Some(step) = &mut self.steps[stage as usize]
                && step.status == PhaseStatus::Running
            {
                step.status = if ready {
                    PhaseStatus::Skipped
                } else {
                    PhaseStatus::Interrupted
                };
                step.detail.push_str(" No completion marker was recorded.");
                self.emit(stage, at, false).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifies_rust_backend_evidence_for_qwen_native_tiktoken() {
        assert_eq!(
            parse(
                "(RustFrontend pid=4) INFO loading tokenizer with riptoken (BPE file) path=/model/tiktoken.model"
            ),
            Some(Event::Tokenizer("riptoken"))
        );
        assert_eq!(
            parse(
                "(RustFrontend pid=4) WARNING failed to load tokenizer with riptoken; falling back to tiktoken-rs path=/model/tiktoken.model"
            ),
            Some(Event::Tokenizer("tiktoken-rs"))
        );
        assert_eq!(
            parse("loading tokenizer with riptoken (BPE file) path=/model/tiktoken.model"),
            None
        );
    }

    #[test]
    fn recognizes_vllm_startup_log_formats() {
        assert_eq!(
            parse("(EngineCore pid=156) INFO Starting to load model /model..."),
            Some(Event::StartModel)
        );
        assert_eq!(
            parse("Loading model from scratch..."),
            Some(Event::StartModel)
        );
        assert_eq!(
            parse(
                "Loading safetensors checkpoint shards (eager):  50% Completed | 3/6 [00:27<00:27, 9.0s/it]"
            ),
            Some(Event::Shards {
                percent: 50,
                count: Some((3, 6))
            })
        );
        assert_eq!(
            parse("Loading safetensors checkpoint shards: 100%"),
            Some(Event::Shards {
                percent: 100,
                count: None
            })
        );
        assert_eq!(
            parse("Loading weights took 12.25 seconds"),
            Some(Event::ShardsLoaded(12_250))
        );
        assert_eq!(
            parse("Model loading took 28.9 GiB memory and 15.125000 seconds"),
            Some(Event::ModelLoaded(15_125))
        );
        assert_eq!(
            parse("Capturing CUDA graphs (decode, FULL):  50%|█████| 2/4"),
            Some(Event::GraphProgress(50))
        );
        assert_eq!(
            parse("capture cuda graph took 1.5s"),
            Some(Event::GraphsCaptured(1500))
        );
        assert_eq!(
            parse("Graph capturing finished in 5 secs, took 0.21 GiB"),
            Some(Event::GraphsCaptured(5000))
        );
        assert_eq!(
            parse(
                "init engine (profile, create kv cache, warmup model) took 37.25 s (compilation: 1.5 s)"
            ),
            Some(Event::ProfileComplete(37_250))
        );
        assert_eq!(
            parse(
                "Filesystem type for checkpoints: TMPFS. Checkpoint size: 28.75 GiB. Available RAM: 121.40 GiB."
            ),
            Some(Event::CheckpointFilesystem(true))
        );
        assert_eq!(parse("Loading safetensors checkpoint shards: 124%"), None);
        assert_eq!(
            parse("Multi-thread loading shards:  50%|###| 3/6 [00:02<?, ?it/s]"),
            Some(Event::Shards {
                percent: 50,
                count: Some((3, 6))
            })
        );
    }

    #[tokio::test]
    async fn milestones_use_container_timestamps_and_keep_graph_passes_separate() {
        let log = concat!(
            "2026-12-01T10:00:20.123456789Z init engine (profile, create kv cache, warmup model) took 8 s\n",
            "2026-12-01T10:00:01.123456789Z Starting to load model /model...\n",
            "2026-12-01T10:00:05.123456789Z Loading safetensors checkpoint shards (eager):  50% Completed | 3/6 [00:02<?, ?it/s]\n",
            "2026-12-01T10:00:10.123456789Z Loading weights took 8.5 seconds\n",
            "2026-12-01T10:00:12.123456789Z Model loading took 15.2 GiB and 11.0 seconds\n",
            "2026-12-01T10:00:17.123456789Z Graph capturing finished in 2 secs, took 0.2 GiB\n",
            "2026-12-01T10:00:19.123456789Z Graph capturing finished in 1 secs, took 0.4 GiB\n",
        );
        let observed = milestones(log);
        assert_eq!(observed[0].1, Event::StartModel);
        let (reports, mut incoming) = mpsc::channel(64);
        let phase = Phase::start(&reports, "engine_fast", "Start vLLM", None, None).await;
        let mut startup = Startup::new(&reports, "engine_fast", &phase);
        startup.container_started(observed[0].0 - 750).await;
        for &(at, event) in &observed {
            startup.observe(at, event).await;
        }
        startup.finish(observed.last().unwrap().0 + 500, true).await;
        let mut phases = Vec::new();
        while let Ok(Report::WorkerPhase { update }) = incoming.try_recv() {
            phases.push(update);
        }
        let shards = phases
            .iter()
            .find(|p| {
                p.key == "engine_fast/shards"
                    && p.transfer.is_some()
                    && p.status == PhaseStatus::Running
            })
            .unwrap();
        let progress = shards.transfer.unwrap();
        assert_eq!((progress.files, progress.total_files), (3, 6));
        let completed = |key| {
            phases
                .iter()
                .find(|p| p.key == key && p.status == PhaseStatus::Done)
                .unwrap()
        };
        assert_eq!(completed("engine_fast/shards").elapsed_ms, 8500);
        let profile = completed("engine_fast/profile");
        assert_eq!(profile.elapsed_ms, 8000);
        assert_eq!(
            profile.measured_start_ms,
            Some(observed.last().unwrap().0 - 8000)
        );
        assert_eq!(completed("engine_fast/graphs").elapsed_ms, 2000);
        assert_eq!(completed("engine_fast/graphs_2").elapsed_ms, 1000);
        assert_eq!(completed("engine_fast/endpoint").elapsed_ms, 500);
    }
}
