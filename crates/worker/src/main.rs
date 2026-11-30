mod docker;
mod engine;
mod staging;
mod startup_storage;
mod storage;

use anyhow::{Context, Result, ensure};
use futures::{SinkExt, StreamExt};
use inferic_protocol::{
    Chunk, Command, Frame, Report, WORKER_CONFIG_PATH, WorkerConfig as Config, WorkerMode,
};
use serde_json::Value;
use std::{collections::HashMap, path::Path, time::Duration};
use tokio::{sync::mpsc, task::JoinHandle};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig},
};
use uuid::Uuid;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().init();
    let config: Config = serde_json::from_slice(&tokio::fs::read(WORKER_CONFIG_PATH).await?)?;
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
        .max_message_size(Some(48 * 1024 * 1024))
        .max_frame_size(Some(48 * 1024 * 1024));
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
    let runner = async {
        if let Err(error) = service(config, &reports, incoming).await {
            tracing::error!(error = %format_args!("{error:#}"), "worker failed");
            let _ = reports
                .send(Report::Failed {
                    id: None,
                    message: format!("{error:#}"),
                    retryable: false,
                })
                .await;
        }
    };
    let network = async {
        let mut ping = tokio::time::interval(Duration::from_secs(15));
        let mut last_read = tokio::time::Instant::now();
        loop {
            tokio::select! {
                _ = ping.tick() => {
                    ensure!(last_read.elapsed() < Duration::from_secs(35), "worker controller stopped responding");
                    writer.send(Message::Ping(Default::default())).await?;
                }
                message = reader.next() => {
                    last_read = tokio::time::Instant::now();
                    match message.transpose()? {
                        Some(Message::Text(message)) => commands.send(serde_json::from_str(&message)?).await?,
                        Some(Message::Ping(_)) => writer.flush().await?,
                        Some(Message::Close(_)) | None => break,
                        _ => {}
                    }
                }
                report = outgoing.recv() => {
                    let Some(report) = report else { break; };
                    let failed = matches!(report, Report::Failed { id: None, .. });
                    writer.send(Message::Text(serde_json::to_string(&report)?.into())).await?;
                    if failed { break; }
                }
            }
        }
        Ok::<_, anyhow::Error>(())
    };
    tokio::pin!(runner);
    tokio::pin!(network);
    tokio::select! { result = &mut network => result, _ = &mut runner => network.await }
}

async fn service(
    config: Config,
    reports: &mpsc::Sender<Report>,
    mut commands: mpsc::Receiver<Command>,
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
    let Some(Command::Artifacts { manifest, urls }) = commands.recv().await else {
        anyhow::bail!("gateway did not send the artifact manifest");
    };
    let _docker = engine::start(&config, &storage, reports, root, manifest, &urls).await?;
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
    let mut tasks = Requests::default();
    while let Some(command) = commands.recv().await {
        tasks.0.retain(|_, task| !task.is_finished());
        match command {
            Command::Infer {
                id,
                mut request,
                prefix,
            } => {
                let previous = tasks.0.remove(&id);
                if let Some(previous) = previous {
                    previous.abort();
                }
                let client = client.clone();
                let reports = reports.clone();
                tasks.0.insert(
                    id,
                    tokio::spawn(async move {
                        let resumed_finished = prefix
                            .last()
                            .is_some_and(|chunk| chunk.finish_reason.is_some());
                        request["inferic_prefix"] =
                            serde_json::to_value(prefix).expect("serializable token prefix");
                        if let Err(error) =
                            generate(&client, &reports, id, request, resumed_finished).await
                        {
                            let status = error
                                .downcast_ref::<reqwest::Error>()
                                .and_then(reqwest::Error::status);
                            let retryable = !status.is_some_and(|status| status.is_client_error());
                            let message = status.map_or_else(
                                || error.to_string(),
                                |status| format!("vLLM returned HTTP {status}"),
                            );
                            let _ = reports
                                .send(Report::Failed {
                                    id: Some(id),
                                    message,
                                    retryable,
                                })
                                .await;
                        }
                    }),
                );
            }
            Command::Cancel { id } => {
                if let Some(task) = tasks.0.remove(&id) {
                    task.abort();
                }
            }
            Command::Artifacts { .. } => {
                anyhow::bail!("worker already received an artifact manifest")
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct Requests(HashMap<Uuid, JoinHandle<()>>);

impl Drop for Requests {
    fn drop(&mut self) {
        for (_, task) in self.0.drain() {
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
) -> Result<()> {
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
                    reports
                        .send(Report::Frame {
                            id,
                            frame: Frame {
                                chunk: Some(chunk),
                                events: std::mem::take(&mut events),
                            },
                        })
                        .await?;
                }
                Some("response.completed" | "response.incomplete" | "response.failed") => {
                    ensure!(
                        saw_checkpoint,
                        "vLLM returned a response without token checkpoints"
                    );
                    events.push(event);
                    reports
                        .send(Report::Frame {
                            id,
                            frame: Frame {
                                chunk: None,
                                events,
                            },
                        })
                        .await?;
                    return Ok(());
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
