mod checkpoint;
mod docker;
mod engine;
mod gpu_checkpoint;
mod resources;
mod staging;
mod startup_storage;
mod storage;
mod telemetry;

use anyhow::{Context, Result, ensure};
use futures::{SinkExt, StreamExt, TryStreamExt, stream};
use inferic_protocol::{
    CheckpointBatch, CheckpointObject, Chunk, Command, Frame, GpuCheckpoint, GuestExit,
    PendingFrame, Report, WORKER_COMMAND_LIMIT, WORKER_CONFIG_PATH, WorkerConfig as Config,
    WorkerMode,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use telemetry::{Phase, transfer};
use tokio::{
    sync::{Mutex, Notify, mpsc, watch},
    task::JoinHandle,
    time::{Instant, timeout_at},
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig},
};
use uuid::Uuid;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().init();
    let config: Config = serde_json::from_slice(&tokio::fs::read(WORKER_CONFIG_PATH).await?)?;
    if let [command, result, code, status] = std::env::args().skip(1).collect::<Vec<_>>().as_slice()
        && command == "report-exit"
    {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(2))
            .build()?
            .post(format!("{}/worker/{}/exit", config.origin, config.id))
            .bearer_auth(config.token)
            .json(&GuestExit {
                result: result.clone(),
                code: code.clone(),
                status: status.clone(),
            })
            .send()
            .await?
            .error_for_status()?;
        return Ok(());
    }
    tracing::info!(worker_id = %config.id, model = %config.model, "connecting worker to gateway");
    let address = format!(
        "{}/worker/{}/connect",
        config.origin.replacen("https://", "wss://", 1),
        config.id
    );
    let mut request = address.into_client_request()?;
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {}", config.token).parse()?);
    let socket_config = WebSocketConfig::default()
        .max_message_size(Some(WORKER_COMMAND_LIMIT))
        .max_frame_size(Some(WORKER_COMMAND_LIMIT));
    let (socket, _) = tokio::time::timeout(
        Duration::from_secs(30),
        connect_async_with_config(request, Some(socket_config), false),
    )
    .await
    .context("worker WebSocket connection timed out")?
    .context("connect worker WebSocket")?;
    tracing::info!("worker connected to gateway");
    let (mut writer, mut reader) = socket.split();
    let (reports, mut outgoing) = mpsc::channel::<Report>(128);
    let (commands, incoming) = mpsc::channel::<Command>(16);
    let (notice, notified) = watch::channel(None);
    let inference = config.mode == WorkerMode::Infer;
    if inference {
        let reports = reports.clone();
        tokio::spawn(async move { resources::sample(&reports).await });
    }
    let runner = async {
        if let Err(error) = service(config, &reports, incoming, notified).await {
            tracing::error!(error = %format_args!("{error:#}"), "worker failed");
            let _ = reports
                .send(Report::Failed {
                    id: None,
                    message: format!("{error:#}"),
                    retryable: false,
                })
                .await;
            return Err(error);
        }
        Ok(())
    };
    let network = async {
        let mut ping = tokio::time::interval(Duration::from_secs(15));
        let mut last_read = tokio::time::Instant::now();
        #[cfg(unix)]
        let mut termination =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        #[cfg(unix)]
        let mut preempted = false;
        loop {
            tokio::select! {
                _ = async {
                    #[cfg(unix)]
                    if !preempted {
                        termination.recv().await;
                        return;
                    }
                    std::future::pending::<()>().await;
                } => {
                    #[cfg(unix)]
                    { preempted = true; }
                    if !inference {
                        break;
                    }
                    tracing::info!("received SIGTERM; starting shutdown handoff");
                    let _ = notice.send(Some(Instant::now()));
                    writer.send(Message::Text(serde_json::to_string(&Report::Preempting)?.into())).await?;
                }
                _ = ping.tick() => {
                    ensure!(last_read.elapsed() < Duration::from_secs(35), "worker controller stopped responding");
                    writer.send(Message::Ping(Default::default())).await?;
                }
                message = reader.next() => {
                    last_read = tokio::time::Instant::now();
                    match message.transpose()? {
                        Some(Message::Text(message)) => commands.send(serde_json::from_str(&message)?).await?,
                        Some(Message::Ping(_)) => writer.flush().await?,
                        Some(Message::Close(_)) | None if inference => {
                            anyhow::bail!("gateway WebSocket closed before worker handoff");
                        }
                        Some(Message::Close(_)) | None => break,
                        _ => {}
                    }
                }
                report = outgoing.recv() => {
                    let Some(report) = report else { break; };
                    let runner_failed_report = matches!(report, Report::Failed { id: None, .. });
                    let handed_off = matches!(report, Report::Handoff { .. });
                    writer.send(Message::Text(serde_json::to_string(&report)?.into())).await?;
                    if runner_failed_report {
                        anyhow::bail!("worker stopped after reporting a fatal service error");
                    }
                    if handed_off { break; }
                }
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::pin!(runner);
    tokio::pin!(network);
    tokio::select! {
        result = &mut network => result,
        result = &mut runner => {
            let network = network.await;
            result.and(network)
        }
    }
}

async fn service(
    config: Config,
    reports: &mpsc::Sender<Report>,
    mut commands: mpsc::Receiver<Command>,
    mut notice: watch::Receiver<Option<Instant>>,
) -> Result<()> {
    let root = Path::new("/var/lib/inferic");
    tokio::fs::create_dir_all(root).await?;
    let storage = storage::Storage::new(&config)?;
    if config.mode == WorkerMode::Stage {
        let manifest = staging::stage(&config, &storage, reports, root).await?;
        reports.send(Report::Staged { manifest }).await?;
        while commands.recv().await.is_some() {}
        return Ok(());
    }
    tracing::info!("waiting for artifact manifest");
    let Some(Command::Artifacts {
        manifest,
        urls,
        owner,
    }) = commands.recv().await
    else {
        anyhow::bail!("gateway did not send the artifact manifest");
    };
    let cache = gpu_checkpoint::prepare(root).await?;
    let (docker, gpu_checkpoint) =
        engine::start(&config, &storage, reports, root, manifest, &urls).await?;
    tracing::info!(context = config.context, "worker is ready for inference");
    reports
        .send(Report::Ready {
            context: config.context,
        })
        .await?;
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(605))
        .no_proxy()
        .build()?;
    let inference = Inference {
        storage: checkpoint::Storage::new(&config, owner)?,
        reports: reports.clone(),
        client,
        cache: gpu_checkpoint.then_some(cache),
        importing: Arc::default(),
        finished: Arc::default(),
    };
    let mut tasks = Requests::default();
    let mut outgoing = None;
    let mut export_task: Option<JoinHandle<Option<GpuCheckpoint>>> = None;
    let engine_exit = engine::wait_for_exit(&docker);
    tokio::pin!(engine_exit);
    loop {
        tasks.0.retain(|_, (task, _)| !task.is_finished());
        let command = tokio::select! {
            error = &mut engine_exit => return Err(error),
            command = commands.recv() => match command {
                Some(command) => command,
                None => return Ok(()),
            },
            _ = inference.finished.notified(), if outgoing.is_some() => continue,
            Ok(()) = notice.changed(), if outgoing.is_none() => {
                outgoing = *notice.borrow_and_update();
                continue;
            }
            result = async {
                match export_task.as_mut() {
                    Some(task) => task.await,
                    None => std::future::pending().await,
                }
            } => {
                let gpu = result.context("join GPU checkpoint export")?;
                reports.send(Report::Handoff { gpu }).await?;
                return Ok(());
            }
            _ = async {
                if let Some(noticed) = outgoing {
                    if !tasks.0.is_empty() {
                        tokio::time::sleep_until(noticed + Duration::from_secs(30)).await;
                    }
                } else {
                    std::future::pending::<()>().await;
                }
            }, if export_task.is_none() => {
                if tasks.0.is_empty() || inference.cache.is_none() {
                    let reason = if tasks.0.is_empty() {
                        "No inference requests were active at handoff."
                    } else {
                        "GPU checkpoint export is unavailable for this inference runtime."
                    };
                    Phase::start(&inference.reports, "gpu_export", "Save GPU checkpoint", None, None)
                        .await.skipped(reason.into()).await;
                    reports.send(Report::Handoff { gpu: None }).await?;
                    return Ok(());
                }
                let inference = inference.clone();
                let deadline = outgoing.unwrap() + Duration::from_secs(48);
                export_task = Some(tokio::spawn(async move { inference.export_gpu(deadline).await }));
                continue;
            }
        };
        match command {
            Command::Infer {
                id,
                request,
                input,
                batches,
                tail,
                gpu,
            } if outgoing.is_none() => {
                let previous = tasks.0.remove(&id);
                if let Some((previous, _)) = previous {
                    previous.abort();
                }
                let inference = inference.clone();
                let flow = checkpoint::Flow::new();
                let attempt = InferenceRequest {
                    id,
                    request,
                    input,
                    batches,
                    tail,
                    gpu,
                    flow: flow.clone(),
                };
                let task = tokio::spawn(inference.execute(attempt));
                tasks.0.insert(id, (task, flow));
            }
            Command::Infer { id, .. } => {
                reports.send(Report::Draining { id }).await?;
            }
            Command::Cancel { id } => {
                if let Some((task, _)) = tasks.0.remove(&id) {
                    task.abort();
                }
            }
            Command::Consumed { id, end } => {
                if let Some((_, flow)) = tasks.0.get(&id) {
                    flow.consumed(end);
                }
            }
            Command::Artifacts { .. } => {
                anyhow::bail!("worker already received an artifact manifest")
            }
        }
    }
}

#[derive(Clone)]
struct Inference {
    storage: checkpoint::Storage,
    reports: mpsc::Sender<Report>,
    client: reqwest::Client,
    cache: Option<PathBuf>,
    importing: Arc<Mutex<()>>,
    finished: Arc<Notify>,
}

struct InferenceRequest {
    id: Uuid,
    request: Option<Value>,
    input: Option<CheckpointObject>,
    batches: Vec<CheckpointBatch>,
    tail: Vec<PendingFrame>,
    gpu: Option<GpuCheckpoint>,
    flow: checkpoint::Flow,
}

impl Inference {
    async fn execute(self, attempt: InferenceRequest) {
        let id = attempt.id;
        if let Err(error) = self.run(attempt).await {
            let status = error
                .downcast_ref::<reqwest::Error>()
                .and_then(reqwest::Error::status);
            let checkpoint_failed = error.is::<checkpoint::Failure>();
            let retryable =
                !checkpoint_failed && !status.is_some_and(|status| status.is_client_error());
            let message = if checkpoint_failed {
                format!("{error:#}")
            } else {
                status.map_or_else(
                    || error.to_string(),
                    |status| format!("vLLM returned HTTP {status}"),
                )
            };
            let _ = self
                .reports
                .send(Report::Failed {
                    id: Some(id),
                    message,
                    retryable,
                })
                .await;
        }
        self.finished.notify_one();
    }

    async fn run(&self, attempt: InferenceRequest) -> Result<()> {
        let InferenceRequest {
            id,
            request,
            input,
            batches,
            tail,
            gpu,
            flow,
        } = attempt;
        let needs_backup = input.is_none();
        let restoring_gpu = gpu.is_some();
        let restore = async {
            if let Some(gpu) = gpu {
                self.restore_gpu(id, &gpu).await;
            }
            Ok::<_, anyhow::Error>(())
        };
        let load = async {
            self.load_request(id, request, input, batches)
                .await
                .context(checkpoint::Failure)
        };
        let ((request, (mut prefix, ordinal)), ()) = tokio::try_join!(load, restore)?;
        prefix.extend(
            tail.iter()
                .filter_map(|pending| pending.frame.chunk.clone()),
        );
        let next = ordinal + tail.len() as u64;
        let mut writer =
            checkpoint::Writer::new(self.storage.clone(), self.reports.clone(), id, flow);
        let stream = async {
            let mut input = request.clone();
            writer
                .replay(ordinal, tail)
                .await
                .context(checkpoint::Failure)?;
            let finished = prefix
                .last()
                .is_some_and(|chunk| chunk.finish_reason.is_some());
            input["inferic_prefix"] = serde_json::to_value(prefix)?;
            generate(
                &self.client,
                &self.reports,
                id,
                input,
                finished,
                next,
                &mut writer,
            )
            .await
        };
        let backup = async {
            if needs_backup {
                let object = self
                    .storage
                    .put(id, &request)
                    .await
                    .context(checkpoint::Failure)?;
                self.reports.send(Report::InputSaved { id, object }).await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        let ((ordinal, frame), ()) = tokio::try_join!(stream, backup)?;
        let cached_tokens = frame.events.last().and_then(|terminal| {
            terminal["response"]["usage"]["input_tokens_details"]["cached_tokens"].as_u64()
        });
        self.reports
            .send(Report::Frame {
                id,
                ordinal,
                pending: PendingFrame { frame, bytes: 0 },
            })
            .await?;
        if restoring_gpu && let Some(tokens) = cached_tokens {
            report_phase(
                &self.reports,
                "resumed_prompt_cache",
                Duration::ZERO,
                None,
                Some(format!("{tokens} cached prompt tokens")),
            )
            .await;
        }
        Ok(())
    }

    async fn load_request(
        &self,
        id: Uuid,
        request: Option<Value>,
        input: Option<CheckpointObject>,
        batches: Vec<CheckpointBatch>,
    ) -> Result<(Value, (Vec<Chunk>, u64))> {
        if input.is_none() && batches.is_empty() {
            return Ok((request.context("missing request")?, (Vec::new(), 0)));
        }
        let total = input
            .iter()
            .map(|object| object.bytes)
            .chain(batches.iter().map(|batch| batch.object.bytes))
            .sum::<usize>() as u64;
        let files = batches.len() + usize::from(input.is_some());
        let phase = Phase::start(
            &self.reports,
            format!("request_restore/{id}"),
            "Recover request checkpoint",
            Some("Read the request and committed output from Object Storage.".into()),
            transfer(0, total, 0, files),
        )
        .await;
        let request = async {
            match (request, input) {
                (Some(request), None) => Ok(request),
                (None, Some(object)) => self.storage.get(id, &object).await,
                _ => anyhow::bail!("invalid checkpoint request"),
            }
        };
        let result = tokio::try_join!(request, self.read_prefix(id, batches));
        match &result {
            Ok(_) => {
                phase
                    .done(
                        Some(
                            "Verified saved request data and the committed token sequence.".into(),
                        ),
                        transfer(total, total, files, files),
                    )
                    .await
            }
            Err(error) => phase.failed(error).await,
        }
        result
    }

    async fn read_prefix(
        &self,
        id: Uuid,
        batches: Vec<CheckpointBatch>,
    ) -> Result<(Vec<Chunk>, u64)> {
        let mut reads = stream::iter(batches)
            .map(|batch| async move {
                let frames: Vec<Frame> = self.storage.get(id, &batch.object).await?;
                Ok::<_, anyhow::Error>((batch, frames))
            })
            .buffered(12);
        let mut prefix = Vec::new();
        let mut ordinal = 0;
        while let Some((batch, frames)) = reads.try_next().await? {
            ensure!(
                batch.first == ordinal
                    && batch.end > ordinal
                    && frames.len() as u64 == batch.end - ordinal,
                "checkpoint batch gap"
            );
            prefix.extend(frames.into_iter().filter_map(|frame| frame.chunk));
            ordinal = batch.end;
        }
        Ok((prefix, ordinal))
    }

    async fn export_gpu(&self, deadline: Instant) -> Option<GpuCheckpoint> {
        let cache = self.cache.as_ref()?;
        let detail =
            "Export available attention and recurrent state to Object Storage before shutdown.";
        let phase = Phase::start(
            &self.reports,
            "gpu_export",
            "Save GPU checkpoint",
            Some(detail.into()),
            None,
        )
        .await;
        match gpu_checkpoint::export(cache, &self.storage, deadline, |progress| {
            phase.progress(Some(detail.into()), Some(progress));
        })
        .await
        {
            Ok(Some(gpu)) => {
                let bytes = gpu.files.iter().map(|file| file.object.bytes as u64).sum();
                phase
                    .done(
                        Some("Published cache blocks for the replacement worker.".into()),
                        transfer(bytes, bytes, gpu.files.len(), gpu.files.len()),
                    )
                    .await;
                Some(gpu)
            }
            Ok(None) => {
                phase.skipped("The save window closed before usable blocks from both cache groups were available. The replacement can replay the token prefix.".into()).await;
                None
            }
            Err(error) => {
                phase
                    .failed(
                        &error.context(
                            "export GPU checkpoint; replacement can replay the token prefix",
                        ),
                    )
                    .await;
                None
            }
        }
    }

    async fn restore_gpu(&self, id: Uuid, gpu: &GpuCheckpoint) {
        let started = Instant::now();
        let title = "Restore GPU checkpoint";
        let request = id.simple().to_string();
        let phase = Phase::start(
            &self.reports,
            format!("gpu_import/{id}"),
            title,
            Some(format!(
                "Check the cache layout and load compatible blocks for request {}.",
                &request[..8]
            )),
            None,
        )
        .await;
        let result = timeout_at(started + Duration::from_secs(20), async {
            let cache = self
                .cache
                .as_ref()
                .context("GPU checkpoint connector is unavailable")?;
            let _importing = self.importing.lock().await;
            gpu_checkpoint::import(cache, &self.storage, id, gpu, |progress| {
                phase.progress(
                    Some("Load verified blocks for vLLM prefix lookup.".into()),
                    Some(progress),
                );
            })
            .await
        })
        .await;
        match result {
            Ok(Ok(progress)) => {
                phase
                    .done(
                        Some("Compatible blocks are available for vLLM prefix lookup.".into()),
                        Some(progress),
                    )
                    .await
            }
            Ok(Err(error)) => {
                phase
                    .skipped(format!("Recomputing the prefix. {error:#}"))
                    .await
            }
            Err(_) => phase
                .skipped(
                    "Restore reached the 20-second limit. vLLM will recompute the missing prefix."
                        .into(),
                )
                .await,
        }
    }
}

#[derive(Default)]
struct Requests(HashMap<Uuid, (JoinHandle<()>, checkpoint::Flow)>);

impl Drop for Requests {
    fn drop(&mut self) {
        for (_, (task, _)) in self.0.drain() {
            task.abort();
        }
    }
}

async fn generate(
    client: &reqwest::Client,
    reports: &mpsc::Sender<Report>,
    id: Uuid,
    request: Value,
    finished_prefix: bool,
    mut ordinal: u64,
    writer: &mut checkpoint::Writer,
) -> Result<(u64, Frame)> {
    let mut response = storage::checked(
        client
            .post(engine::responses_url())
            .json(&request)
            .send()
            .await?,
    )
    .await?;
    let mut decoder = SseDecoder::default();
    let mut events = Vec::new();
    let mut saw_checkpoint = finished_prefix;
    while let Some(bytes) = response.chunk().await? {
        for event in decoder.push(&bytes)? {
            match event["type"].as_str() {
                Some("inferic.checkpoint") => {
                    saw_checkpoint = true;
                    let chunk = serde_json::from_value::<Chunk>(event)?;
                    writer
                        .frame(
                            reports,
                            id,
                            ordinal,
                            Frame {
                                chunk: Some(chunk),
                                events: std::mem::take(&mut events),
                            },
                        )
                        .await
                        .context(checkpoint::Failure)?;
                    ordinal += 1;
                }
                Some("response.completed" | "response.incomplete" | "response.failed") => {
                    ensure!(
                        saw_checkpoint,
                        "vLLM returned a response without token checkpoints"
                    );
                    events.push(event);
                    writer.finish().await.context(checkpoint::Failure)?;
                    return Ok((
                        ordinal,
                        Frame {
                            chunk: None,
                            events,
                        },
                    ));
                }
                Some("error") => anyhow::bail!("vLLM reported a generation error"),
                Some(_) => events.push(event),
                None => anyhow::bail!("vLLM sent an invalid Responses event"),
            }
        }
    }
    anyhow::bail!("vLLM stream ended before completion")
}

#[derive(Default)]
struct SseDecoder {
    partial: Vec<u8>,
    data: Vec<u8>,
}

impl SseDecoder {
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<Value>> {
        self.partial.extend_from_slice(bytes);
        ensure!(
            self.partial.len() + self.data.len() <= 32 * 1024 * 1024,
            "vLLM response frame is too large"
        );
        let mut events = Vec::new();
        let mut consumed = 0;
        while let Some(end) = self.partial[consumed..]
            .iter()
            .position(|byte| *byte == b'\n')
        {
            let end = consumed + end;
            let line = &self.partial[consumed..end];
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            if line.is_empty() && !self.data.is_empty() {
                events.push(serde_json::from_slice(&self.data).context("invalid vLLM SSE data")?);
                self.data.clear();
            } else if let Some(data) = line.strip_prefix(b"data:") {
                if !self.data.is_empty() {
                    self.data.push(b'\n');
                }
                self.data
                    .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
            }
            consumed = end + 1;
        }
        self.partial.drain(..consumed);
        Ok(events)
    }
}

fn client(redirect: bool) -> Result<reqwest::Client> {
    let policy = if redirect {
        reqwest::redirect::Policy::limited(5)
    } else {
        reqwest::redirect::Policy::none()
    };
    Ok(reqwest::Client::builder()
        .redirect(policy)
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(40))
        .build()?)
}

async fn phase(reports: &mpsc::Sender<Report>, phase: &str, elapsed: Duration, bytes: Option<u64>) {
    report_phase(reports, phase, elapsed, bytes, None).await;
}

async fn report_phase(
    reports: &mpsc::Sender<Report>,
    phase: &str,
    elapsed: Duration,
    bytes: Option<u64>,
    detail: Option<String>,
) {
    tracing::info!(
        phase,
        elapsed_ms = elapsed.as_millis() as u64,
        bytes,
        ?detail,
        "worker phase"
    );
    let _ = reports
        .send(Report::Phase {
            phase: phase.into(),
            elapsed_ms: elapsed.as_millis() as u64,
            bytes,
            detail,
        })
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_multiline_sse_and_split_utf8() {
        let mut decoder = SseDecoder::default();
        let body = "event: response.output_text.delta\r\ndata: {\"type\":\"response.output_text.delta\",\r\ndata: \"delta\":\"é\"}\r\n\r\n";
        let split = body.find('é').unwrap() + 1;
        assert!(decoder.push(&body.as_bytes()[..split]).unwrap().is_empty());
        let events = decoder.push(&body.as_bytes()[split..]).unwrap();
        assert_eq!(events[0]["delta"], "é");
    }
}
