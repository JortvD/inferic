use crate::{
    app::{App, Shared, record_spot},
    env,
    http::{ApiError, api_error, auth},
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json,
    extract::{
        Path, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures::{SinkExt, StreamExt};
use inferic_artifacts as artifacts;
use inferic_installer as installer;
use inferic_protocol::{Command, Frame, Report};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::mpsc;
use uuid::Uuid;

pub(crate) struct Slot {
    pub(crate) record: SlotRecord,
    pub(crate) token: String,
    pub(crate) reports: SlotReports,
    pub(crate) connected: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct SlotRecord {
    pub(crate) id: Uuid,
    pub(crate) project: String,
    pub(crate) staging: bool,
}

#[derive(Clone)]
pub(crate) enum SlotReports {
    Staging(installer::StagingReporter),
    Inference(mpsc::UnboundedSender<SlotEvent>),
}

impl SlotReports {
    async fn closed(&self) {
        match self {
            Self::Staging(reports) => reports.closed().await,
            Self::Inference(reports) => reports.closed().await,
        }
    }

    pub(crate) fn failed(&self, message: String) {
        match self {
            Self::Staging(reports) => reports.send(installer::StagingEvent::Failed(message)),
            Self::Inference(reports) => {
                let _ = reports.send(SlotEvent::Failed(message));
            }
        }
    }

    fn disconnected(&self) {
        match self {
            Self::Staging(reports) => reports.send(installer::StagingEvent::Disconnected),
            Self::Inference(reports) => {
                let _ = reports.send(SlotEvent::Disconnected);
            }
        }
    }
}

pub(crate) enum SlotEvent {
    Connected(Arc<Worker>),
    Disconnected,
    Failed(String),
}

pub(crate) struct Worker {
    pub(crate) id: Uuid,
    pub(crate) send: mpsc::UnboundedSender<Command>,
    pub(crate) pending: Mutex<HashMap<Uuid, mpsc::Sender<WorkerEvent>>>,
}

pub(crate) enum WorkerEvent {
    Frame(Frame),
    Failed { message: String, retryable: bool },
}

fn authorize_worker(app: &App, id: Uuid, headers: &HeaderMap) -> Result<bool, ApiError> {
    app.slot
        .lock()
        .unwrap()
        .as_ref()
        .filter(|slot| slot.record.id == id && auth(headers, &slot.token))
        .map(|slot| slot.record.staging)
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "invalid worker credentials"))
}

fn worker_binary_path() -> String {
    env("INFERIC_WORKER_BINARY", "/opt/inferic/inferic-linux-amd64")
}

pub(crate) async fn require_worker_binary() -> Result<()> {
    use tokio::io::AsyncReadExt;
    let mut file = tokio::fs::File::open(worker_binary_path())
        .await
        .context("the Linux AMD64 worker binary is missing; rebuild the Compose image")?;
    let mut header = [0; 20];
    file.read_exact(&mut header)
        .await
        .context("worker executable has a truncated ELF header")?;
    ensure!(
        &header[..6] == b"\x7fELF\x02\x01" && header[18..20] == [0x3e, 0],
        "worker executable is not Linux AMD64; rebuild the Compose image"
    );
    Ok(())
}

pub(crate) async fn worker_file(
    State(app): State<Shared>,
    Path((id, name)): Path<(Uuid, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    authorize_worker(&app, id, &headers)?;
    if name != "inferic" {
        return Err(api_error(StatusCode::NOT_FOUND, "unknown worker file"));
    }
    let path = worker_binary_path();
    let accepts_gzip = headers
        .get_all(axum::http::header::ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|coding| coding.trim().eq_ignore_ascii_case("gzip"));
    let mut response_headers = HeaderMap::new();
    response_headers.insert(
        axum::http::header::CACHE_CONTROL,
        "no-store".parse().unwrap(),
    );
    response_headers.insert(
        axum::http::header::CONTENT_TYPE,
        "application/octet-stream".parse().unwrap(),
    );
    response_headers.insert(axum::http::header::VARY, "Accept-Encoding".parse().unwrap());
    let bytes = if accepts_gzip && let Ok(bytes) = tokio::fs::read(format!("{path}.gz")).await {
        response_headers.insert(
            axum::http::header::CONTENT_ENCODING,
            "gzip".parse().unwrap(),
        );
        bytes
    } else {
        tokio::fs::read(path).await.map_err(|_| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Linux AMD64 worker binary is unavailable",
            )
        })?
    };
    if let Some(slot) = app
        .slot
        .lock()
        .unwrap()
        .as_ref()
        .filter(|slot| slot.record.id == id)
        && let SlotReports::Staging(reports) = &slot.reports
    {
        reports.binary_requested();
    }
    Ok((response_headers, bytes).into_response())
}

pub(crate) async fn sign_artifact(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(request): Json<artifacts::SignRequest>,
) -> Result<Response, ApiError> {
    let staging = authorize_worker(&app, id, &headers)?;
    let cloud = app
        .installed
        .lock()
        .await
        .clone()
        .ok_or_else(|| api_error(StatusCode::SERVICE_UNAVAILABLE, "Nebius is unavailable"))?;
    let url = cloud
        .artifacts
        .sign(&request, staging)
        .map_err(|error| api_error(StatusCode::FORBIDDEN, error))?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(json!({"url": url})),
    )
        .into_response())
}

pub(crate) async fn connect(
    State(app): State<Shared>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    authorize_worker(&app, id, &headers)?;
    Ok(ws
        .max_message_size(48 * 1024 * 1024)
        .max_frame_size(48 * 1024 * 1024)
        .on_upgrade(move |socket| worker_socket(app, id, socket)))
}

async fn worker_socket(app: Shared, id: Uuid, socket: WebSocket) {
    let (events, staging) = {
        let mut slot = app.slot.lock().unwrap();
        let Some(slot) = slot
            .as_mut()
            .filter(|slot| slot.record.id == id && !slot.connected)
        else {
            return;
        };
        slot.connected = true;
        (slot.reports.clone(), slot.record.staging)
    };
    let (send, mut commands) = mpsc::unbounded_channel();
    let worker = Arc::new(Worker {
        id,
        send,
        pending: Mutex::new(HashMap::new()),
    });
    if let SlotReports::Staging(reports) = &events {
        reports.send(installer::StagingEvent::Connected);
    } else {
        record_spot(app.store.worker_log(
            id,
            "info",
            "Worker connected to the gateway",
            None,
            None,
        ));
        let manifest = app.manifest.lock().unwrap().clone();
        let Some(manifest) = manifest else {
            events.failed("the gateway has no verified artifact manifest".into());
            return;
        };
        let cloud = app.installed.lock().await.clone();
        let urls = match cloud {
            Some(cloud) => cloud
                .artifacts
                .download_urls(&manifest)
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "worker will request artifact URLs individually");
                    Default::default()
                }),
            None => Default::default(),
        };
        let _ = worker.send.send(Command::Artifacts { manifest, urls });
    }
    let (mut sink, mut source) = socket.split();
    let writer = async {
        let mut ping = tokio::time::interval(Duration::from_secs(15));
        loop {
            let message = tokio::select! {
                _ = ping.tick() => Message::Ping(Default::default()),
                command = commands.recv() => {
                    let Some(command) = command else { break; };
                    let Ok(encoded) = serde_json::to_string(&command) else { break; };
                    Message::Text(encoded.into())
                }
            };
            if sink.send(message).await.is_err() {
                break;
            }
        }
    };
    let reader = async {
        while let Ok(Some(Ok(message))) =
            tokio::time::timeout(Duration::from_secs(35), source.next()).await
        {
            match message {
                Message::Text(message) => {
                    let Ok(report) = serde_json::from_str::<Report>(&message) else {
                        break;
                    };
                    match report {
                        Report::Ready { context } => {
                            if let SlotReports::Inference(reports) = &events
                                && context == artifacts::CONTEXT_LIMIT
                            {
                                let _ = reports.send(SlotEvent::Connected(worker.clone()));
                            } else {
                                events.failed(
                                    "worker context window differs from the configured profile"
                                        .into(),
                                );
                                break;
                            }
                        }
                        Report::Phase {
                            phase,
                            elapsed_ms,
                            bytes,
                            detail,
                        } => {
                            if !staging {
                                let mut label = phase.replace('_', " ");
                                if let Some(detail) =
                                    detail.as_deref().filter(|text| !text.is_empty())
                                {
                                    label.push_str(" · ");
                                    label.extend(
                                        detail.chars().filter(|c| !c.is_control()).take(512),
                                    );
                                }
                                record_spot(app.store.worker_log(
                                    id,
                                    "phase",
                                    &label,
                                    Some(elapsed_ms),
                                    bytes,
                                ));
                            }
                            let mut status = app.status.lock().unwrap();
                            if status.phases.len() == 64 {
                                status.phases.remove(0);
                            }
                            status
                                .phases
                                .push(json!({"phase":phase,"elapsed_ms":elapsed_ms,"bytes":bytes}));
                        }
                        Report::StageProgress { step, transfer } if staging => {
                            app.status.lock().unwrap().staging_step(step, transfer);
                        }
                        Report::StageProgress { .. } => {}
                        Report::Staged { .. } => match &events {
                            SlotReports::Staging(reports) => {
                                reports.send(installer::StagingEvent::Published)
                            }
                            SlotReports::Inference(_) => break,
                        },
                        Report::Failed {
                            id: None, message, ..
                        } => {
                            events.failed(message);
                            break;
                        }
                        Report::Failed {
                            id: Some(id),
                            message,
                            retryable,
                        } => {
                            deliver(&worker, id, WorkerEvent::Failed { message, retryable }).await;
                        }
                        Report::Frame { id, frame } => {
                            deliver(&worker, id, WorkerEvent::Frame(frame)).await
                        }
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    };
    tokio::select! { _ = writer => {}, _ = reader => {}, _ = events.closed() => {} }
    worker.pending.lock().unwrap().clear();
    app.ready.send_if_modified(|ready| {
        if ready.as_ref().is_some_and(|ready| ready.id == id) {
            ready.take();
            true
        } else {
            false
        }
    });
    events.disconnected();
}

pub(crate) async fn deliver(worker: &Worker, id: Uuid, event: WorkerEvent) {
    let sender = worker.pending.lock().unwrap().get(&id).cloned();
    if let Some(sender) = sender {
        let _ = sender.send(event).await;
    }
}
