use crate::{
    app::Shared,
    http::{ApiError, api_error, internal},
    journal::Journal,
    worker::{Worker, WorkerEvent},
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use inferic_artifacts::CONTEXT_LIMIT;
use inferic_protocol::Command;
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{
    sync::{OwnedSemaphorePermit, mpsc, watch},
    time::{Instant, sleep_until},
};
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

type Events = mpsc::Sender<Result<Event, Infallible>>;
const DEADLINE: Duration = Duration::from_secs(600);

pub async fn models(
    State(app): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    authorize(&headers, &app)?;
    Ok(Json(
        json!({"object":"list","data":[{"id":"inferic","object":"model","created":0,
        "owned_by":"inferic","max_model_len":CONTEXT_LIMIT}]}),
    ))
}

pub async fn responses(
    State(app): State<Shared>,
    headers: HeaderMap,
    Json(mut request): Json<Value>,
) -> Result<Response, ApiError> {
    let key_id = authorize(&headers, &app)?;
    validate(&request)?;
    if app.paused.load(Ordering::Acquire) || app.manifest.lock().unwrap().is_none() {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Inferic is paused or artifact staging is incomplete",
        ));
    }
    let permit = app.admission.clone().try_acquire_owned().map_err(|_| {
        api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "Inferic's inference queue is full",
        )
    })?;
    let id = Uuid::new_v4();
    if !app.store.admit_request(id, &key_id).map_err(internal)? {
        return Err(invalid_key());
    }
    request["store"] = json!(false);
    let (sender, receiver) = mpsc::channel(64);
    let demand = Demand::new(app, id, permit);
    tokio::spawn(run(demand, id, request, sender));
    let stream = Sse::new(ReceiverStream::new(receiver)).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(10))
            .text("inferic"),
    );
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-cache, no-transform")],
        stream,
    )
        .into_response())
}

fn authorize(headers: &HeaderMap, app: &Shared) -> Result<String, ApiError> {
    let key = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("Bearer"))
        .map(|(_, key)| key)
        .ok_or_else(invalid_key)?;
    app.store
        .authenticate_api_key(key)
        .map_err(internal)?
        .ok_or_else(invalid_key)
}

fn invalid_key() -> ApiError {
    api_error(StatusCode::UNAUTHORIZED, "invalid Inferic API key")
}

fn validate(request: &Value) -> Result<(), ApiError> {
    let invalid = |message| api_error(StatusCode::BAD_REQUEST, message);
    if request["model"] != "inferic" || request["stream"] != true || request["input"].is_null() {
        return Err(invalid(
            "expected a streaming inferic Responses request with inline input",
        ));
    }
    if request["background"] == true
        || !request["previous_response_id"].is_null()
        || !request["conversation"].is_null()
    {
        return Err(invalid("this provider requires self-contained requests"));
    }
    if !inline_images(&request["input"]) {
        return Err(invalid(
            "image inputs must be inline PNG, JPEG, WEBP, or GIF data URLs",
        ));
    }
    if let Some(tools) = request["tools"].as_array()
        && let Some(tool) = tools.iter().find(|tool| !client_tool(tool))
    {
        let kind = tool["type"].as_str().unwrap_or("missing");
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            format!("unsupported tool type: {kind}"),
        ));
    }
    Ok(())
}

fn client_tool(tool: &Value) -> bool {
    match tool["type"].as_str() {
        Some("function" | "custom") => true,
        Some("namespace") => tool["tools"].as_array().is_some_and(|tools| {
            tools
                .iter()
                .all(|tool| matches!(tool["type"].as_str(), Some("function" | "custom")))
        }),
        _ => false,
    }
}

fn inline_images(value: &Value) -> bool {
    match value {
        Value::Array(values) => values.iter().all(inline_images),
        Value::Object(fields) => {
            if fields.get("type").and_then(Value::as_str) == Some("input_image") {
                return fields
                    .get("image_url")
                    .and_then(Value::as_str)
                    .is_some_and(|url| {
                        [
                            "data:image/png;base64,",
                            "data:image/jpeg;base64,",
                            "data:image/webp;base64,",
                            "data:image/gif;base64,",
                        ]
                        .iter()
                        .any(|prefix| url.starts_with(prefix))
                    });
            }
            fields.values().all(inline_images)
        }
        _ => true,
    }
}

struct Demand {
    app: Shared,
    id: Uuid,
    _permit: OwnedSemaphorePermit,
    outcome: &'static str,
    output_tokens: u64,
}

impl Demand {
    fn new(app: Shared, id: Uuid, permit: OwnedSemaphorePermit) -> Self {
        app.checkpoint_keys
            .lock()
            .unwrap()
            .insert(id, Default::default());
        app.demand.fetch_add(1, Ordering::AcqRel);
        app.wake.notify_one();
        Self {
            app,
            id,
            _permit: permit,
            outcome: "Cancelled",
            output_tokens: 0,
        }
    }
}

impl Drop for Demand {
    fn drop(&mut self) {
        if self.outcome == "Cancelled" {
            tracing::info!(request = %self.id, output_tokens = self.output_tokens, "client response stream closed before completion");
        }
        crate::worker::purge_checkpoints(&self.app, self.id);
        self.app.demand.fetch_sub(1, Ordering::AcqRel);
        self.app.wake.notify_one();
        if let Err(error) = self
            .app
            .store
            .end(self.id, self.outcome, self.output_tokens)
        {
            tracing::error!(%error, "could not record request outcome");
        }
    }
}

struct Attempt {
    app: Shared,
    worker: Arc<Worker>,
    id: Uuid,
    frames: mpsc::UnboundedReceiver<WorkerEvent>,
    finished: bool,
}

impl Attempt {
    fn open(
        app: &Shared,
        worker: Arc<Worker>,
        id: Uuid,
        request: Option<Value>,
        journal: &Journal<'_>,
    ) -> Option<Self> {
        let (sender, frames) = mpsc::unbounded_channel();
        {
            let mut checkpoints = app.checkpoint_keys.lock().unwrap();
            let state = checkpoints.get_mut(&id)?;
            if !worker.register(id, sender) {
                return None;
            }
            state.worker = Some(worker.id);
        }
        app.metrics.dispatched();
        let attempt = Self {
            app: app.clone(),
            worker,
            id,
            frames,
            finished: false,
        };
        attempt
            .worker
            .send
            .send(Command::Infer {
                id,
                request,
                input: journal.input.clone(),
                batches: journal.batches.clone(),
                tail: journal.tail.iter().cloned().collect(),
                gpu: journal.gpu.as_deref().cloned(),
            })
            .ok()?;
        Some(attempt)
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        self.worker.unregister(self.id);
        self.app.metrics.undispatched();
        if let Some(state) = self.app.checkpoint_keys.lock().unwrap().get_mut(&self.id)
            && state.worker == Some(self.worker.id)
        {
            state.worker = None;
        }
        if !self.finished {
            let _ = self.worker.send.send(Command::Cancel { id: self.id });
        }
    }
}

async fn run(mut demand: Demand, id: Uuid, request: Value, output: Events) {
    let result = stream(&demand.app, id, request, &output, &mut demand.output_tokens).await;
    demand.outcome = match &result {
        Ok(outcome) => outcome,
        Err(_) => "Failed",
    };
    if let Err(message) = result {
        let error = json!({"type":"error","code":"inferic_inference_failed","message":message});
        let _ = tokio::time::timeout(Duration::from_secs(2), send(&output, &error)).await;
    }
}

async fn stream(
    app: &Shared,
    id: Uuid,
    request: Value,
    output: &Events,
    output_tokens: &mut u64,
) -> Result<&'static str, String> {
    let started = Instant::now();
    let mut deadline = started + DEADLINE;
    let mut first_output = false;
    let mut recovery_started = None;
    let _permit = tokio::select! {
        permit = app.active.acquire() => permit.map_err(|_| "server shutting down".to_owned())?,
        _ = output.closed() => return Ok("Cancelled"),
        _ = sleep_until(deadline) => return Err(timeout()),
    };
    let mut ready = app.ready.subscribe();
    let mut previous_worker = None;
    let mut journal = Journal::new(id, &app.metrics);
    let mut request = Some(request);
    loop {
        let worker = tokio::select! {
            worker = wait_worker(&mut ready, previous_worker) => worker?,
            _ = output.closed() => return Ok("Cancelled"),
            _ = sleep_until(deadline) => return Err(timeout()),
        };
        previous_worker = Some(worker.id);
        let Some(mut attempt) = Attempt::open(app, worker, id, request.clone(), &journal) else {
            continue;
        };
        loop {
            let event = tokio::select! {
                event = attempt.frames.recv() => event,
                _ = output.closed() => return Ok("Cancelled"),
                _ = sleep_until(deadline) => return Err(timeout()),
            };
            let Some(event) = event else {
                recovery_started.get_or_insert_with(Instant::now);
                break;
            };
            let frame = match event {
                WorkerEvent::Frame { ordinal, pending } => {
                    let mut frame = pending.frame.clone();
                    if !journal.received(ordinal, pending) {
                        return Err("worker checkpoint frame is out of order".into());
                    }
                    journal.normalize(&mut frame);
                    frame
                }
                WorkerEvent::CacheSaved(gpu) => {
                    journal.gpu = Some(gpu);
                    continue;
                }
                WorkerEvent::InputSaved(object) => {
                    journal.input = Some(object);
                    request = None;
                    continue;
                }
                WorkerEvent::BatchSaved(batch) => {
                    if !journal.saved(batch) {
                        return Err("worker checkpoint acknowledgement is out of order".into());
                    }
                    continue;
                }
                WorkerEvent::Failed {
                    message,
                    retryable: false,
                } => return Err(message),
                WorkerEvent::Draining => {
                    recovery_started.get_or_insert_with(Instant::now);
                    break;
                }
                WorkerEvent::Failed {
                    retryable: true,
                    message,
                } => {
                    app.ready.send_if_modified(|ready| {
                        if ready
                            .as_ref()
                            .is_some_and(|worker| Some(worker.id) == previous_worker)
                        {
                            ready.take();
                            true
                        } else {
                            false
                        }
                    });
                    if let Some(slot) = app
                        .slot
                        .lock()
                        .unwrap()
                        .as_ref()
                        .filter(|slot| Some(slot.record.id) == previous_worker)
                    {
                        slot.reports.failed(message);
                    }
                    app.wake.notify_one();
                    recovery_started.get_or_insert_with(Instant::now);
                    break;
                }
            };
            let tokens = frame.chunk.as_ref().map_or(0, |chunk| chunk.tokens.len());
            if tokens > 0 {
                app.metrics.record_tokens(tokens);
                *output_tokens += tokens as u64;
                deadline = Instant::now() + DEADLINE;
            }
            let has_output = frame.events.iter().any(|event| {
                event["type"].as_str().is_some_and(|kind| {
                    kind.ends_with(".delta") || kind == "response.output_item.done"
                })
            });
            if has_output {
                if !first_output {
                    app.store
                        .first_output(id, started.elapsed())
                        .map_err(|error| {
                            let _ = internal(error);
                            "could not record first output".to_owned()
                        })?;
                    first_output = true;
                }
                if let Some(begin) = recovery_started.take() {
                    app.store.recovered(id, begin.elapsed()).map_err(|error| {
                        let _ = internal(error);
                        "could not record recovery".to_owned()
                    })?;
                }
            }
            for event in &frame.events {
                if !tokio::time::timeout_at(deadline, send(output, event))
                    .await
                    .map_err(|_| timeout())?
                {
                    return Ok("Cancelled");
                }
                if matches!(
                    event["type"].as_str(),
                    Some(
                        "response.completed" | "response.incomplete" | "response.failed" | "error"
                    )
                ) {
                    attempt.finished = true;
                    return Ok(match event["type"].as_str() {
                        Some("response.completed") => "Completed",
                        Some("response.incomplete") => "Incomplete",
                        _ => "Failed",
                    });
                }
            }
            let _ = attempt.worker.send.send(Command::Consumed {
                id,
                end: journal.next,
            });
        }
    }
}

async fn wait_worker(
    ready: &mut watch::Receiver<Option<Arc<Worker>>>,
    previous: Option<Uuid>,
) -> Result<Arc<Worker>, String> {
    loop {
        let candidate = ready.borrow_and_update().clone();
        if let Some(candidate) = candidate.filter(|worker| Some(worker.id) != previous) {
            return Ok(candidate);
        }
        ready
            .changed()
            .await
            .map_err(|_| "server shutting down".to_owned())?;
    }
}

async fn send(output: &Events, event: &Value) -> bool {
    let kind = event["type"].as_str().unwrap_or("error");
    output
        .send(Ok(Event::default().event(kind).data(event.to_string())))
        .await
        .is_ok()
}

fn timeout() -> String {
    "Nebius inference made no progress for ten minutes".into()
}
