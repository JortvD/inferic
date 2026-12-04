mod collect;
mod evidence;
mod fixtures;
mod measure;

use crate::{
    Config,
    engine::{
        ENGINE_NAME, Engine, fastokens,
        profile::{self, AttentionBackend, EngineProfile, GdnPrefill, Graphs, Linear, Speculation},
    },
};
use anyhow::{Context, Result, ensure};
use evidence::Journal;
use inferic_protocol::{
    Command, Report,
    benchmark::{self, Evidence, Mode, Scenario, Status, Terminal},
};
use reqwest::Client;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, timeout},
};
use uuid::Uuid;

pub async fn service(
    id: Uuid,
    mode: Mode,
    config: &Config,
    engine: &Engine,
    reports: &mpsc::Sender<Report>,
    commands: &mut mpsc::Receiver<Command>,
    notice: &mut watch::Receiver<Option<Instant>>,
) -> Result<()> {
    let journal = Journal::new(id, reports.clone());
    let (cancel, cancelled) = watch::channel(false);
    let client = crate::client(false)?;
    let mut session = Session {
        config,
        engine,
        reports,
        client: &client,
        journal: journal.clone(),
        mode,
        cancelled,
        planned: Vec::new(),
        attempted: Vec::new(),
        confirmed: Vec::new(),
        skipped: BTreeMap::new(),
        scopes: (0, 0),
        switched: false,
        parity: None,
        baseline_effective: Value::Null,
    };
    let run = session.run();
    let host = collect::resources(engine, &journal);
    let metrics = collect::engine_metrics(&client, &journal);
    let logs = collect::logs(engine, &journal);
    tokio::pin!(run, host, metrics, logs);
    let mut resend = tokio::time::interval(Duration::from_secs(3));
    let mut preempted = false;
    let terminal = loop {
        tokio::select! {
            biased;
            update = notice.changed(), if !preempted => {
                if update.is_ok() && notice.borrow().is_some() {
                    preempted = true;
                    break Terminal { status:Status::Interrupted, restored:false,
                        reason:Some("Worker received SIGTERM".into()) };
                }
            }
            command = commands.recv() => match command {
                Some(Command::BenchmarkAck { id: run, sequence }) if run == id => journal.acknowledge(sequence),
                Some(Command::BenchmarkCancel { id: run }) if run == id => { cancel.send_replace(true); }
                None => return Ok(()),
                _ => {}
            },
            result = &mut run => break result,
            _ = &mut host => unreachable!(),
            _ = &mut metrics => unreachable!(),
            _ = &mut logs => unreachable!(),
            _ = resend.tick() => journal.resend(),
        }
    };
    journal.put_phase(
        if preempted { "preempting" } else { "finished" },
        None,
        false,
        0,
    );
    let restored = terminal.restored;
    // Critical reports already queued remain in order. Give ACKs a bounded flush window.
    let deadline = Instant::now() + Duration::from_secs(if preempted { 15 } else { 20 });
    let send = async {
        journal.flush_drop_count().await?;
        journal.emit(Evidence::Terminal(terminal)).await
    };
    tokio::pin!(send);
    let mut terminal_sequence = None;
    loop {
        tokio::select! {
            result = &mut send, if terminal_sequence.is_none() => terminal_sequence = Some(result?),
            command = commands.recv() => match command {
                Some(Command::BenchmarkAck { id: run, sequence }) if run == id => journal.acknowledge(sequence),
                None => return Ok(()),
                _ => {}
            },
            _ = resend.tick() => journal.resend(),
            _ = tokio::time::sleep_until(deadline) => break,
        }
        if terminal_sequence.is_some_and(|sequence| journal.acknowledged(sequence)) {
            break;
        }
    }
    ensure!(
        restored || preempted,
        "benchmark could not restore the serving engine"
    );
    Ok(())
}

struct Session<'a> {
    config: &'a Config,
    engine: &'a Engine,
    reports: &'a mpsc::Sender<Report>,
    client: &'a Client,
    journal: Arc<Journal>,
    mode: Mode,
    cancelled: watch::Receiver<bool>,
    planned: Vec<&'static str>,
    attempted: Vec<String>,
    confirmed: Vec<String>,
    skipped: BTreeMap<String, String>,
    scopes: (usize, usize),
    switched: bool,
    parity: Option<bool>,
    baseline_effective: Value,
}

struct Trial {
    rows: Vec<Scenario>,
    eligible: bool,
    accepted: Option<f64>,
    ran: bool,
    elapsed_secs: f64,
}

impl Session<'_> {
    async fn run(&mut self) -> Terminal {
        let search = self.search().await;
        let restore = if self.switched {
            self.restore().await
        } else {
            // A failing baseline may have exited while the normal Docker wait was suspended.
            self.engine
                .check_serving(self.config.context, self.reports, self.client)
                .await
        };
        let coverage = self.coverage().await;
        if restore.is_err() {
            return Terminal {
                status: Status::Failed,
                restored: false,
                reason: Some("Original profile failed restoration or readiness checks".into()),
            };
        }
        if *self.cancelled.borrow() {
            return Terminal {
                status: Status::Cancelled,
                restored: true,
                reason: Some("Cancelled by operator".into()),
            };
        }
        if let Err(error) = search.and(coverage) {
            return Terminal {
                status: Status::Failed,
                restored: true,
                reason: Some(safe_failure(&error)),
            };
        }
        Terminal {
            status: Status::Completed,
            restored: true,
            reason: None,
        }
    }

    async fn coverage(&self) -> Result<()> {
        self.journal
            .emit(Evidence::Plan(json!({
                "mode":self.mode,"target_secs":self.mode.target_secs(),"planned":self.planned,
                "attempted":self.attempted,"skipped":self.skipped,"confirmed":self.confirmed,
            })))
            .await?;
        Ok(())
    }

    async fn log(&self, severity: &str, message: &str) -> Result<()> {
        self.journal
            .emit(Evidence::Log(
                json!({"source":"runner","severity":severity,"excerpt":message}),
            ))
            .await?;
        Ok(())
    }

    async fn skip(&mut self, id: &str, reason: &str) -> Result<()> {
        self.journal.put_phase("screen", Some(id), false, 0);
        self.skipped.insert(id.to_owned(), reason.to_owned());
        self.journal
            .emit(Evidence::Transition(
                json!({"state":"skipped","reason":reason}),
            ))
            .await?;
        self.coverage().await
    }

    async fn search(&mut self) -> Result<()> {
        let baseline = self.engine.baseline;
        self.planned = vec![
            "baseline",
            if baseline.fastokens {
                "fastokens_off"
            } else {
                "fastokens"
            },
        ];
        self.planned.extend_from_slice(profile::SIMPLE);
        if self.mode == Mode::Deep {
            self.planned.extend_from_slice(profile::DEEP);
            self.planned.push("combined");
        }
        self.coverage().await?;
        let mut hardware = collect::hardware().await;
        hardware["model"] = json!(self.config.model);
        hardware["weight_source"] = json!("hugging_face");
        hardware["model_revision"] = json!(self.config.revision);
        hardware["tokenizer_revision"] = json!(self.config.revision);
        hardware["context_limit"] = json!(self.config.context);
        hardware["worker_id"] = json!(self.config.id);
        hardware["pinned_image"] = json!(self.config.image);
        hardware["release"] = json!(self.config.release);
        hardware["inferic_build"] = json!({
            "version":env!("CARGO_PKG_VERSION"),
            "worker_sha256": tokio::fs::read("/proc/self/exe").await.ok()
                .map(|binary| hex::encode(Sha256::digest(binary))),
        });
        hardware["vllm_version"] = json!("0.34.0");
        hardware["local_image_id"] = json!(
            timeout(
                Duration::from_secs(2),
                self.engine.docker.output([
                    "image",
                    "inspect",
                    "--format",
                    "{{.Id}}",
                    &self.config.image
                ])
            )
            .await
            .ok()
            .and_then(Result::ok)
        );
        hardware["fastokens_bundled"] = json!(fastokens::VERSION);
        hardware["patch_sha256"] = json!(hex::encode(Sha256::digest(
            [
                include_str!("../vllm-startup.patch"),
                include_str!("../vllm-checkpoints.patch"),
                include_str!("../inferic_startup.py"),
                include_str!("../inferic_kv.py"),
            ]
            .concat()
        )));
        hardware["corpus"] =
            json!({"version":benchmark::CORPUS_VERSION,"seed":benchmark::CORPUS_SEED});
        self.journal.emit(Evidence::Hardware(hardware)).await?;
        self.baseline_effective = self.effective().await;
        if let Some(evidence) = &self.engine.tokenizer_probe {
            self.parity = Some(true);
            self.journal
                .emit(Evidence::Transition(json!({
                    "state": "tokenizer_parity", "passed": true, "evidence": evidence
                })))
                .await?;
        }
        self.scopes = measure::calibrated_contexts(self.client)
            .await
            .context("context calibration")?;
        let baseline_trial = self
            .trial("baseline", baseline, "screen", false, false, 1)
            .await?;
        ensure!(
            baseline_trial.eligible,
            "active serving baseline did not pass benchmark correctness and coverage"
        );
        if *self.cancelled.borrow() {
            return Ok(());
        }
        self.journal.put_phase("verify_weights", None, false, 0);
        self.log(
            "info",
            "Verifying the pinned model files before any restart",
        )
        .await?;
        let files = timeout(
            Duration::from_secs(300),
            self.engine.verify_weights(self.reports),
        )
        .await
        .context("weight verification safety timeout")??;
        self.journal
            .emit(Evidence::Transition(
                json!({"state":"weights_verified","rehydrated_files":files}),
            ))
            .await?;
        let initial_headroom = collect::free_mib().await;
        let compact_secs = baseline_trial.elapsed_secs.max(10.0);
        let mut estimate = compact_secs + 90.0;
        let mut screened = Vec::<(String, EngineProfile, f64, Trial)>::new();
        for id in self.planned.clone().into_iter().skip(1) {
            if *self.cancelled.borrow() {
                break;
            }
            if self.mode == Mode::Deep && screened.len() >= 21 {
                self.skip(id, "The 22-profile search limit was reached")
                    .await?;
                continue;
            }
            let elapsed = self.journal.started.elapsed().as_secs_f64();
            let confirmation =
                (estimate + compact_secs * if self.mode == Mode::Deep { 3.0 } else { 1.0 }) * 2.0
                    + 90.0;
            // Stop launching optional work early enough to allow a matched confirmation and restore.
            if elapsed + estimate + confirmation > self.mode.target_secs() as f64 {
                self.skip(id,"Estimated restart and workload time would crowd out confirmation and restoration").await?;
                continue;
            }
            let adaptive_depth = screened
                .iter()
                .filter(|(_, _, _, trial)| {
                    trial.eligible && trial.accepted.is_some_and(|n| n > 0.0)
                })
                .filter_map(|(_, profile, score, _)| match profile.speculation {
                    Speculation::Fixed(depth) if depth >= 2 => Some((depth, *score)),
                    _ => None,
                })
                .chain(match baseline.speculation {
                    Speculation::Fixed(depth)
                        if depth >= 2 && baseline_trial.accepted.is_some_and(|n| n > 0.0) =>
                    {
                        Some((depth, 1.0))
                    }
                    _ => None,
                })
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(depth, _)| depth);
            let selected = if id == "combined" {
                combine(baseline, &screened)
            } else {
                profile::resolve(id, baseline, adaptive_depth)
            };
            let Some(selected) = selected else {
                self.skip(
                    id,
                    if id == "mtp_adaptive" {
                        "No eligible fixed depth of at least two accepted draft tokens"
                    } else {
                        "No two compatible improvements were available to combine"
                    },
                )
                .await?;
                continue;
            };
            if id == "larger_kv" && initial_headroom.is_none_or(|mib| mib < 6144) {
                self.skip(
                    id,
                    "Measured free VRAM is below the 6 GiB headroom requirement",
                )
                .await?;
                continue;
            }
            let must_run_control = id == "decode_quick" || id == "decode_compiled";
            if !must_run_control
                && (selected == baseline || screened.iter().any(|(_, p, _, _)| *p == selected))
            {
                self.skip(id, "The requested profile is already covered")
                    .await?;
                continue;
            }
            if selected.fastokens && self.parity.is_none() {
                self.journal
                    .put_phase("tokenizer_parity", Some(id), false, 0);
                let evidence =
                    fastokens::prepare(&self.engine.docker, &self.engine.root, &self.config.image)
                        .await;
                let passed = evidence.as_ref().is_ok_and(fastokens::passed);
                self.journal
                    .emit(Evidence::Transition(json!({
                        "state":"tokenizer_parity","passed":passed,"evidence":evidence.ok()
                    })))
                    .await?;
                self.parity = Some(passed);
            }
            if selected.fastokens && self.parity != Some(true) {
                self.skip(
                    id,
                    "Fastokens failed tokenizer parity or did not activate on the pinned image",
                )
                .await?;
                continue;
            }
            let trial = self.trial(id, selected, "screen", true, false, 1).await?;
            if trial.ran {
                estimate = 0.6 * estimate + 0.4 * trial.elapsed_secs.max(compact_secs);
            }
            let score = benchmark::compare(&baseline_trial.rows, &trial.rows);
            let score_value = score
                .balanced
                .filter(|_| score.correct && trial.eligible)
                .unwrap_or(0.0);
            self.journal
                .emit(Evidence::Transition(
                    json!({"state":"screen_score","score":score,
                "eligible":score_value>0.0,"provisional":true}),
                ))
                .await?;
            screened.push((id.to_owned(), selected, score_value, trial));
        }
        screened.sort_by(|a, b| b.2.total_cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
        let full = self.mode == Mode::Deep;
        let max = if full { 3 } else { 1 };
        let finalists: Vec<_> = screened
            .into_iter()
            .filter(|entry| entry.2 > 0.0)
            .take(max)
            .collect();
        if finalists.is_empty() || *self.cancelled.borrow() {
            self.log(
                "info",
                "No screened profile qualified for matched confirmation",
            )
            .await?;
            return Ok(());
        }
        let estimated_lap = compact_secs * if full { 3.0 } else { 1.0 };
        let profiles = (finalists.len() + 1) as f64;
        let elapsed = self.journal.started.elapsed().as_secs_f64();
        let startup = (estimate - compact_secs).max(20.0);
        let restore = startup + 90.0;
        let available = (self.mode.target_secs() as f64 - elapsed - restore) / profiles - startup;
        let laps = (available / estimated_lap).floor().clamp(1.0, 80.0) as usize;
        self.journal.put_phase("confirm", None, false, 0);
        self.journal.emit(Evidence::Transition(json!({
            "state":"confirmation_plan","laps_per_profile":laps,"estimated_lap_secs":estimated_lap,
            "estimated_startup_secs":startup,"reserved_restoration_secs":restore,
            "finalists":finalists.iter().map(|trial|&trial.0).collect::<Vec<_>>(),
        }))).await?;
        let confirmed_base = self
            .trial("baseline", baseline, "confirm", true, full, laps)
            .await?;
        if confirmed_base.eligible {
            self.confirmed.push("baseline".into());
            self.coverage().await?;
        } else {
            self.log(
                "warn",
                "Repeated baseline did not pass confirmation. Serving settings will be retained.",
            )
            .await?;
            return Ok(());
        }
        for (index, (id, profile, _, _)) in finalists.into_iter().enumerate() {
            if *self.cancelled.borrow() {
                break;
            }
            if index > 0
                && self.journal.started.elapsed().as_secs_f64() + startup + estimated_lap + restore
                    > self.mode.target_secs() as f64
            {
                self.skip(
                    &format!("{id}/confirm"),
                    "Estimated remaining time reserved for restoration",
                )
                .await?;
                continue;
            }
            if full
                && index == 1
                && self.journal.started.elapsed().as_secs_f64()
                    + 2.0 * confirmed_base.elapsed_secs
                    + 120.0
                    < self.mode.target_secs() as f64
            {
                self.journal
                    .put_phase("confirm", Some("baseline"), false, 0);
                self.log(
                    "info",
                    "Repeating the baseline between finalists to measure drift",
                )
                .await?;
                let repeat = self
                    .trial("baseline", baseline, "confirm", true, full, 1)
                    .await?;
                if !repeat.eligible {
                    self.log("warn", "The rotated baseline failed its checks")
                        .await?;
                    break;
                }
            }
            self.journal.put_phase("confirm", Some(&id), false, 0);
            self.log(
                "info",
                "Promoted by the matched, correctness-gated screening score",
            )
            .await?;
            let available = self.mode.target_secs() as f64
                - self.journal.started.elapsed().as_secs_f64()
                - startup
                - restore;
            let remaining_laps = (available / estimated_lap).floor().max(1.0) as usize;
            let trial = self
                .trial(
                    &id,
                    profile,
                    "confirm",
                    true,
                    full,
                    laps.min(remaining_laps),
                )
                .await?;
            if trial.eligible {
                self.confirmed.push(id);
                self.coverage().await?;
            }
        }
        Ok(())
    }

    async fn effective(&self) -> Value {
        let logs = self
            .engine
            .docker
            .startup_logs(ENGINE_NAME)
            .await
            .unwrap_or_default();
        let snapshot = tokio::fs::read(self.engine.root.join("engine-profile/resolved.json")).await;
        let mut effective = snapshot
            .ok()
            .and_then(|data| serde_json::from_slice::<Value>(&data).ok())
            .or_else(|| {
                logs.lines().rev().find_map(|line| {
                    let (_, payload) = line.split_once("INFERIC_PROFILE ")?;
                    serde_json::from_str::<Value>(payload).ok()
                })
            })
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        let mut backend_lines = Vec::new();
        let mut graph_capture_ms = Vec::new();
        for line in logs.lines() {
            if let Some((_, payload)) = line.split_once("INFERIC_STARTUP ")
                && let Ok(value) = serde_json::from_str::<Value>(payload)
                && value["stage"] == "graph_capture"
                && value["status"] == "done"
                && let Some(ms) = value["elapsed_ms"].as_u64()
            {
                graph_capture_ms.push(ms);
            }
            if (line.to_ascii_lowercase().contains("backend")
                || line.to_ascii_lowercase().contains("fp8"))
                && let Some(event) = collect::diagnostic(line)
                && let Some(excerpt) = event["excerpt"].as_str()
            {
                backend_lines.push(excerpt.to_owned());
            }
        }
        backend_lines.truncate(24);
        effective["backend_log_excerpts"] = json!(backend_lines);
        effective["graph_capture_ms"] = json!(graph_capture_ms);
        effective
    }

    async fn trial(
        &mut self,
        id: &str,
        profile: EngineProfile,
        phase: &str,
        restart: bool,
        full: bool,
        laps: usize,
    ) -> Result<Trial> {
        let began = Instant::now();
        self.attempted.push(format!("{phase}/{id}"));
        self.journal.put_phase(phase, Some(id), restart, 0);
        self.journal.emit(Evidence::Transition(json!({
            "state":if restart {"intentional_restart"} else {"active_baseline"},
            "requested":profile,"sanitized_profile_arguments":profile.flags(),"measurement_scope":"worker_local",
            "full_corpus":full,"measurement_laps":laps,
        }))).await?;
        self.coverage().await?;
        if restart {
            self.switched = true;
            match self
                .engine
                .restart(self.config, profile, self.reports, self.client)
                .await
            {
                Ok(()) => {}
                Err(error) => {
                    let reason = safe_failure(&error);
                    self.journal
                        .emit(Evidence::Transition(json!({
                            "state":"failed","reason":reason,"requested":profile,
                            "effective":self.effective().await,
                        })))
                        .await?;
                    return Ok(Trial {
                        rows: Vec::new(),
                        eligible: false,
                        accepted: None,
                        ran: true,
                        elapsed_secs: began.elapsed().as_secs_f64(),
                    });
                }
            }
        }
        let effective = if restart {
            self.effective().await
        } else {
            self.baseline_effective.clone()
        };
        let gate = resolved(profile, self.engine.baseline, &effective);
        self.journal.emit(Evidence::Transition(json!({"state":"engine_ready","requested":profile,
            "effective":effective,"startup_ms":began.elapsed().as_millis(),"resolution_ok":gate.is_none(),
            "resolution_reason":gate,
        }))).await?;
        if let Some(reason) = gate.filter(|_| id != "baseline") {
            self.journal
                .emit(Evidence::Transition(
                    json!({"state":"unsupported","reason":reason}),
                ))
                .await?;
            return Ok(Trial {
                rows: Vec::new(),
                eligible: false,
                accepted: None,
                ran: true,
                elapsed_secs: began.elapsed().as_secs_f64(),
            });
        }
        let accepted_before = collect::metrics(self.client).await.and_then(|metrics| {
            metrics
                .get("spec_decode_num_accepted_tokens_total")
                .copied()
        });
        let phases = if full {
            fixtures::FULL
        } else {
            fixtures::COMPACT
        };
        let mut rows = Vec::new();
        let workloads = fixtures::CORRECTNESS
            .iter()
            .chain(std::iter::repeat_n(phases, laps).flatten());
        for &(fixture, concurrency) in workloads {
            if *self.cancelled.borrow() {
                break;
            }
            let mut cancelled = self.cancelled.clone();
            let row = tokio::select! {
                result = measure::scenario(self.client,&self.journal,fixture,concurrency,self.scopes) => result?,
                _ = cancelled.wait_for(|value|*value) => break,
            };
            rows.push(row);
        }
        if !*self.cancelled.borrow()
            && id != "baseline"
            && matches!(profile.graphs, Graphs::Mixed(_))
        {
            // vLLM emits its dispatch histogram on a two-second logging interval.
            let until = Instant::now() + Duration::from_secs(5);
            while self.journal.graph().piecewise == 0 && Instant::now() < until {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
        let dispatch = self.journal.graph();
        let measured_graphs = id == "baseline"
            || !matches!(profile.graphs, Graphs::Mixed(_))
            || dispatch.piecewise > 0;
        let accepted = collect::metrics(self.client)
            .await
            .and_then(|metrics| {
                metrics
                    .get("spec_decode_num_accepted_tokens_total")
                    .copied()
            })
            .map(|count| count - accepted_before.unwrap_or(0.0))
            .filter(|n| *n >= 0.0);
        let eligible = rows.len() == phases.len() * laps + fixtures::CORRECTNESS.len()
            && rows.iter().all(|r| r.correct)
            && rows.iter().filter(|r| r.scoreable).count() == phases.len() * laps
            && (profile.speculation == Speculation::Off || accepted.is_some_and(|n| n > 0.0))
            && measured_graphs;
        self.journal.emit(Evidence::Transition(json!({
            "state":"trial_complete","eligible":eligible,"accepted_draft_tokens":accepted,
            "graph_dispatch":dispatch,"reason":(!measured_graphs).then_some("No piecewise dispatch was observed"),
            "corpus_completed":rows.len(),"corpus_expected":phases.len()*laps+fixtures::CORRECTNESS.len(),
            "elapsed_ms":began.elapsed().as_millis(),
        }))).await?;
        Ok(Trial {
            rows,
            eligible,
            accepted,
            ran: true,
            elapsed_secs: began.elapsed().as_secs_f64(),
        })
    }

    async fn restore(&self) -> Result<()> {
        self.journal
            .put_phase("restoring", Some("baseline"), true, 0);
        self.log(
            "info",
            "Intentionally restarting the original serving profile",
        )
        .await?;
        self.engine
            .restart(self.config, self.engine.baseline, self.reports, self.client)
            .await?;
        let effective = self.effective().await;
        for key in [
            "graph_mode",
            "attention_backends",
            "kv_dtype",
            "kv_bytes",
            "gpu_memory_utilization",
            "prefill_budget",
            "handoff_connector",
            "mtp_depth",
            "speculation_method",
            "adaptive_verification",
        ] {
            ensure!(
                self.baseline_effective[key].is_null()
                    || self.baseline_effective[key] == effective[key],
                "original effective profile could not be reproduced"
            );
        }
        let result = measure::scenario(
            self.client,
            &self.journal,
            fixtures::Fixture::Context48K,
            1,
            self.scopes,
        )
        .await?;
        ensure!(
            result.correct,
            "48K context readiness check failed after restoration"
        );
        self.journal
            .emit(Evidence::Transition(
                json!({"state":"restored","effective":effective,
            "checks":["text","tool","image","context_48k"],"requested":self.engine.baseline}),
            ))
            .await?;
        Ok(())
    }
}

fn safe_failure(error: &anyhow::Error) -> String {
    let message = format!("{error:#}").to_ascii_lowercase();
    if message.contains("out of memory") || message.contains("oom") {
        "Engine or host ran out of memory"
    } else if message.contains("timeout") || message.contains("timed out") {
        "Benchmark safety timeout expired"
    } else if message.contains("calibrat") {
        "Could not calibrate the pinned context fixtures"
    } else if message.contains("baseline") {
        "Active baseline failed correctness or coverage"
    } else if message.contains("exited") {
        "Engine exited during startup"
    } else {
        "Benchmark operation failed. See the phase and sanitized diagnostics."
    }
    .into()
}

fn resolved(
    profile: EngineProfile,
    baseline: EngineProfile,
    observed: &Value,
) -> Option<&'static str> {
    if observed["graph_mode"] != profile.graph_mode() {
        return Some("Pinned runtime downgraded graph mode or did not report the resolved mode");
    }
    if profile.graphs == Graphs::CompiledDecode && observed["compile_mode"] != "VLLM_COMPILE" {
        return Some("Pinned runtime did not confirm compiled decoding");
    }
    if let Graphs::Mixed(_) = profile.graphs {
        let captures = profile.compilation();
        let expected = captures["prefill_cudagraph_capture_token_sizes"]
            .as_array()
            .unwrap();
        if !observed["prefill_capture_token_counts"]
            .as_array()
            .is_some_and(|counts| expected.iter().all(|size| counts.contains(size)))
        {
            return Some("Runtime did not capture the requested mixed-prefill sizes");
        }
    }
    if observed["prefill_budget"] != profile.prefill_budget {
        return Some("Runtime did not confirm the scheduled prefill budget");
    }
    if baseline.gpu_checkpoint && observed["handoff_connector"].as_str().is_none() {
        return Some("GPU handoff connector is unavailable for this combination");
    }
    if observed["kv_dtype"] != profile.kv_dtype.flag() {
        return Some("Runtime did not confirm the requested attention KV dtype");
    }
    if profile.gpu_memory_percent.is_none()
        && profile.kv_bytes != baseline.kv_bytes
        && observed["kv_bytes"] != profile.kv_bytes
    {
        return Some("Runtime did not confirm the larger KV budget");
    }
    if profile.gpu_memory_percent.is_none()
        && profile.kv_bytes != baseline.kv_bytes
        && observed["kv_bytes"] != profile.kv_bytes
    {
        return Some("Runtime did not confirm the larger KV budget");
    }
    if let Some(percent) = profile.gpu_memory_percent
        && observed["gpu_memory_utilization"].as_f64() != Some(f64::from(percent) / 100.0)
    {
        return Some("Runtime did not confirm the requested GPU memory target");
    }
    if let Speculation::Fixed(depth) | Speculation::Adaptive(depth) = profile.speculation
        && (observed["mtp_depth"] != depth
            || observed["speculation_method"] != "mtp"
            || observed["adaptive_verification"]
                != matches!(profile.speculation, Speculation::Adaptive(_)))
    {
        return Some("Runtime did not confirm the requested native MTP verification configuration");
    }
    if profile.speculation == Speculation::Off && observed["mtp_depth"] != 0 {
        return Some("Runtime did not confirm speculation was disabled");
    }
    if profile.attention != AttentionBackend::Auto {
        let matcher = match profile.attention {
            AttentionBackend::FlashAttention => "flashattention",
            AttentionBackend::FlashInfer => "flashinfer",
            AttentionBackend::Triton => "tritonattention",
            AttentionBackend::Auto => unreachable!(),
        };
        if !observed["attention_backends"]
            .as_array()
            .is_some_and(|backends| {
                backends
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|name| name.to_ascii_lowercase().contains(matcher))
            })
        {
            return Some("Runtime did not confirm the requested full-attention backend");
        }
    }
    let backend_logs = observed["backend_log_excerpts"].as_array();
    let has_backend = |needles: &[&str]| {
        backend_logs.is_some_and(|logs| {
            logs.iter().filter_map(Value::as_str).any(|line| {
                let line = line.to_ascii_lowercase();
                needles.iter().all(|part| line.contains(part))
                    && !line.contains("fallback")
                    && !line.contains("preferred")
            })
        })
    };
    if !matches!(profile.gdn_prefill, GdnPrefill::Auto | GdnPrefill::Triton)
        && !has_backend(&["using", "gdn", profile.gdn_prefill.flag()])
    {
        return Some("Runtime did not confirm use of the requested Gated DeltaNet prefill backend");
    }
    if profile.linear != Linear::Auto {
        let label = match profile.linear {
            Linear::Cutlass => "cutlass",
            Linear::Marlin => "marlin",
            Linear::Triton => "triton",
            Linear::Auto => unreachable!(),
        };
        if !has_backend(&["using", "fp8", label]) {
            return Some("Runtime did not confirm use of the requested FP8 linear kernel");
        }
    }
    None
}

fn combine(
    baseline: EngineProfile,
    screened: &[(String, EngineProfile, f64, Trial)],
) -> Option<EngineProfile> {
    let mut winners: Vec<_> = screened.iter().filter(|entry| entry.2 > 1.0).collect();
    winners.sort_by(|a, b| b.2.total_cmp(&a.2));
    let mut combined = baseline;
    let mut merged = 0;
    for (_, profile, _, _) in winners {
        let previous = combined;
        macro_rules! merge {
            ($field:ident) => {
                if combined.$field == baseline.$field {
                    combined.$field = profile.$field;
                }
            };
        }
        merge!(graphs);
        merge!(fastokens);
        merge!(speculation);
        merge!(prefill_budget);
        merge!(attention);
        merge!(gdn_prefill);
        merge!(linear);
        merge!(kv_dtype);
        merge!(kv_bytes);
        merge!(gpu_memory_percent);
        merged += usize::from(previous != combined);
    }
    (merged >= 2).then_some(combined)
}
