use crate::{
    app::Shared,
    capacity::Permit,
    http::{ApiError, api_error, internal},
    journal::Journal,
    replay::{AttachError, EventStream, Replay},
    request_timing::{RequestTiming, ms, useful},
    store::timelines::{TimelineEvent, TimelineKind, parse_response_id, response_id},
    worker::{Worker, WorkerEvent},
};
use axum::{
    Json,
    extract::{FromRequest, Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use inferic_protocol::{Command, checkpoints::Policy};
use serde_json::{Value, json};
use std::{
    convert::Infallible,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, sleep_until},
};
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

enum Events {
    Legacy(mpsc::Sender<Result<Event, Infallible>>),
    Replay(Replay),
}

impl Events {
    async fn closed(&self) {
        match self {
            Self::Legacy(sender) => sender.closed().await,
            Self::Replay(replay) => replay.closed().await,
        }
    }
}
const DEADLINE: Duration = Duration::from_secs(600);
const CONTEXT_LENGTH_EXCEEDED: &str = "context_length_exceeded";

pub async fn models(
    State(app): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    authorize(&headers, &app)?;
    let context_window = app.inference_limits().context_window;
    Ok(Json(
        json!({"object":"list","data":[{"id":"inferic","object":"model","created":0,
        "owned_by":"inferic","max_model_len":context_window}]}),
    ))
}

pub async fn resume(
    State(app): State<Shared>,
    Path(response): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let key_id = authorize(&headers, &app)?;
    let id = parse_response_id(&response)
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Response is unavailable"))?;
    let cursor = headers
        .get("last-event-id")
        .map(|value| {
            value
                .to_str()
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "Invalid Last-Event-ID"))
        })
        .transpose()?
        .unwrap_or_default();
    let stream = app
        .replay
        .attach(id, &key_id, cursor)
        .map_err(|error| match error {
            AttachError::Missing => api_error(StatusCode::NOT_FOUND, "Response is unavailable"),
            AttachError::Active => {
                api_error(StatusCode::CONFLICT, "Response already has a subscriber")
            }
            AttachError::Gone => {
                api_error(StatusCode::GONE, "Requested events are no longer buffered")
            }
            AttachError::Cursor => api_error(
                StatusCode::BAD_REQUEST,
                "Last-Event-ID is beyond the response",
            ),
        })?;
    app.metrics.stream_reconnected();
    Ok(sse_response(id, stream))
}

pub async fn responses(State(app): State<Shared>, body: Request) -> Response {
    let ingress = Instant::now();
    let headers = body.headers().clone();
    let Json(request) = match Json::<Value>::from_request(body, &app).await {
        Ok(request) => request,
        Err(error) => return error.into_response(),
    };
    admit(app, headers, request, ingress, Instant::now()).into_response()
}

fn admit(
    app: Shared,
    headers: HeaderMap,
    mut request: Value,
    ingress: Instant,
    body_read: Instant,
) -> Result<Response, ApiError> {
    let key_id = authorize(&headers, &app)?;
    let mut reservation = app.benchmark.lock().unwrap();
    if let Some((id, _)) = &reservation.current {
        return Ok(crate::benchmarks::rejection(&app, *id));
    }
    validate(&request)?;
    let policy = match headers.get("inferic-checkpoint-policy") {
        None => Policy::Auto,
        Some(value) => match value.to_str().ok() {
            Some("auto") => Policy::Auto,
            Some("import") => Policy::Import,
            Some("recompute") => Policy::Recompute,
            _ => {
                return Err(api_error(
                    StatusCode::BAD_REQUEST,
                    "Checkpoint policy must be auto, import, or recompute",
                ));
            }
        },
    };
    let resumable = match headers.get("inferic-resume").map(|value| value.to_str()) {
        None | Some(Ok("false")) => false,
        Some(Ok("true")) => true,
        _ => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "Inferic-Resume must be true or false",
            ));
        }
    };
    if app.paused.load(Ordering::Acquire) {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Inferic is paused. An administrator can select Allow launches in Settings → Worker.",
        ));
    }
    if app.manifest.lock().unwrap().is_none() {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Inferic artifact staging is incomplete",
        ));
    }
    let permit = app.admission.try_acquire().map_err(|_| {
        api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "Inferic's inference queue is full",
        )
    })?;
    let id = Uuid::new_v4();
    let (output, events): (Events, EventStream) = if resumable {
        let (replay, stream) = app.replay.create(id, key_id.clone()).ok_or_else(|| {
            api_error(
                StatusCode::TOO_MANY_REQUESTS,
                "Inferic's response replay registry is full",
            )
        })?;
        (Events::Replay(replay), stream)
    } else {
        let (sender, receiver) = mpsc::channel(64);
        (
            Events::Legacy(sender),
            Box::pin(ReceiverStream::new(receiver)),
        )
    };
    let allowed = app
        .store
        .admit_request(id, &key_id)
        .map_err(internal)
        .and_then(|allowed| allowed.then_some(()).ok_or_else(invalid_key));
    if let Err(error) = allowed {
        if let Events::Replay(replay) = &output {
            replay.discard();
        }
        return Err(error);
    }
    request["store"] = json!(false);
    if let Some(effort) = request.pointer_mut("/reasoning/effort") {
        // Qwen accepts low, medium, and xhigh when thinking is enabled.
        match effort.as_str() {
            Some("minimal") => *effort = json!("low"),
            Some("high" | "max") => *effort = json!("xhigh"),
            _ => {}
        }
    }
    let has_ready_worker = app.ready.borrow().is_some();
    if app.demand.load(Ordering::Acquire) == 0
        && !has_ready_worker
        && app.current_worker_id().is_none()
        && !app.scheduled_worker()
    {
        reservation.cold_start_request = Some(id);
    }
    let demand = Demand::new(app.clone(), id, permit, policy);
    drop(reservation);
    let admitted = Instant::now();
    let mut timing = RequestTiming::default();
    timing.body_read_ms = ms(body_read - ingress);
    timing.admission_ms = ms(admitted - body_read);
    tokio::spawn(run(demand, id, request, output, ingress, admitted, timing));
    Ok(sse_response(id, events))
}

fn sse_response(id: Uuid, events: EventStream) -> Response {
    let stream = Sse::new(events).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(10))
            .text("inferic"),
    );
    let mut response = (
        [(axum::http::header::CACHE_CONTROL, "no-cache, no-transform")],
        stream,
    )
        .into_response();
    response.headers_mut().insert(
        "inferic-response-id",
        HeaderValue::from_str(&response_id(id)).expect("response IDs are HTTP header values"),
    );
    response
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
    _permit: Permit,
    policy: Policy,
    outcome: &'static str,
    output_tokens: u64,
}

impl Demand {
    fn new(app: Shared, id: Uuid, permit: Permit, policy: Policy) -> Self {
        app.checkpoint_keys
            .lock()
            .unwrap()
            .insert(id, Default::default());
        app.metrics.queued(id);
        app.demand.fetch_add(1, Ordering::AcqRel);
        app.wake.notify_one();
        Self {
            app,
            id,
            _permit: permit,
            policy,
            outcome: "Cancelled",
            output_tokens: 0,
        }
    }
}

impl Drop for Demand {
    fn drop(&mut self) {
        let output_tokens = self.output_tokens;
        if self.outcome == "Cancelled" {
            tracing::info!(request = %self.id, output_tokens, "client response stream closed before completion");
        }
        self.app.metrics.unqueued(self.id);
        crate::worker::purge_checkpoints(&self.app, self.id);
        {
            let mut reservation = self.app.benchmark.lock().unwrap();
            if self.app.demand.fetch_sub(1, Ordering::AcqRel) == 1 {
                reservation.idle_since = Some(Instant::now());
                reservation.cold_start_request = None;
            }
        }
        self.app.wake.notify_one();
    }
}

struct AttemptPolicy {
    mode: Policy,
    output_tokens: u64,
}

struct Attempt {
    app: Shared,
    worker: Arc<Worker>,
    id: Uuid,
    frames: mpsc::UnboundedReceiver<WorkerEvent>,
    finished: bool,
    number: u32,
}

impl Attempt {
    fn open(
        app: &Shared,
        worker: Arc<Worker>,
        id: Uuid,
        request: Option<Arc<Value>>,
        journal: &Journal<'_>,
        number: u32,
        policy: AttemptPolicy,
    ) -> Option<Self> {
        let (sender, frames) = mpsc::unbounded_channel();
        {
            let mut checkpoints = app.checkpoint_keys.lock().unwrap();
            let state = checkpoints.get_mut(&id)?;
            if !worker.register_attempt(id, number, sender) {
                return None;
            }
            state.worker = Some(worker.id);
        }
        app.metrics.unqueued(id);
        app.metrics.dispatched();
        let attempt = Self {
            app: app.clone(),
            worker,
            id,
            frames,
            finished: false,
            number,
        };
        let estimates = if journal.gpu.is_some() && policy.mode == Policy::Auto {
            match app.store.checkpoint_estimates(attempt.worker.id) {
                Ok(estimates) => estimates,
                Err(error) => {
                    tracing::warn!(%error, "could not load checkpoint estimates");
                    None
                }
            }
        } else {
            None
        };
        attempt
            .worker
            .send
            .send(Command::Infer {
                id,
                attempt: number,
                request,
                input: journal.input.clone(),
                batches: journal.batches.clone(),
                tail: journal.tail.iter().cloned().collect(),
                gpu: journal.gpu.as_deref().cloned(),
                checkpoint_policy: policy.mode,
                estimates,
                resume_output_tokens: policy.output_tokens,
            })
            .ok()?;
        crate::app::record_spot(app.store.cost_attempt(attempt.worker.id, id, number, true));
        Some(attempt)
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        crate::app::record_spot(self.app.store.cost_attempt(
            self.worker.id,
            self.id,
            self.number,
            false,
        ));
        self.app.metrics.remove_checkpoint_pressure(self.id);
        self.worker.unregister(self.id);
        if !self.finished {
            self.app.metrics.queued(self.id);
        }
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

async fn run(
    mut demand: Demand,
    id: Uuid,
    request: Value,
    output: Events,
    ingress: Instant,
    admitted: Instant,
    mut timing: RequestTiming,
) {
    let result = stream(&demand, request, &output, ingress, admitted, &mut timing).await;
    demand.outcome = match &result {
        Ok(outcome) => outcome,
        Err(_) => "Failed",
    };
    if let Err(message) = result {
        // The worker forwards vLLM validation errors as text on the control
        // connection, including workers running v0.1.1.
        let code = if message.starts_with(
            "vLLM returned HTTP 400 Bad Request: This model's maximum context length is ",
        ) {
            CONTEXT_LENGTH_EXCEEDED
        } else {
            "inferic_inference_failed"
        };
        let error = json!({
            "type": "response.failed",
            "response": {
                "id": response_id(id),
                "status": "failed",
                "error": { "code": code, "message": message }
            }
        });
        if let Ok(Some(queued)) =
            tokio::time::timeout(Duration::from_secs(2), send(&output, &error)).await
        {
            timing.complete(ingress, queued, &error);
        }
    }
    timing.summarize();
    demand.output_tokens = timing.output_tokens;
    let (app, outcome) = (demand.app.clone(), demand.outcome);
    app.metrics.request_timing(&timing);
    drop(demand);
    let persistence = tokio::task::spawn_blocking(move || {
        app.store
            .end_with_timing(id, outcome, timing.output_tokens, Some(&timing))
    });
    match persistence.await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::error!(%error, "could not record request outcome"),
        Err(error) => tracing::error!(%error, "request outcome persistence task stopped"),
    }
    if let Events::Replay(replay) = &output {
        replay.finish();
    }
}

async fn stream(
    demand: &Demand,
    request: Value,
    output: &Events,
    ingress: Instant,
    admitted: Instant,
    timing: &mut RequestTiming,
) -> Result<&'static str, String> {
    let app = &demand.app;
    let id = demand.id;
    let started = Instant::now();
    let mut deadline = started + DEADLINE;
    let mut recovery_started = None;
    let _permit = tokio::select! {
        permit = app.active.acquire() => permit.map_err(|_| "server shutting down".to_owned())?,
        _ = output.closed() => return Ok("Cancelled"),
        _ = sleep_until(deadline) => return Err(timeout()),
    };
    let worker_wait_started = Instant::now();
    timing.gateway_queue_ms = Some(ms(worker_wait_started - admitted));
    let mut ready = app.ready.subscribe();
    let mut previous_worker = None;
    let mut last_attempt_worker = None;
    let mut attempt_number = 0;
    let mut local_retry_used = false;
    let mut engine_recovery = false;
    let mut journal = Journal::new(id, &app.metrics);
    let context_window = app.inference_limits().context_window;
    let output_limit = request["max_output_tokens"].as_u64();
    let mut request = Some(Arc::new(request));
    loop {
        app.store
            .record_timeline(id, TimelineEvent::new(TimelineKind::WaitingForWorker));
        let worker = tokio::select! {
            worker = wait_worker(&mut ready, previous_worker) => worker?,
            _ = output.closed() => return Ok("Cancelled"),
            _ = sleep_until(deadline) => return Err(timeout()),
        };
        attempt_number += 1;
        let worker_id = worker.id;
        let policy = AttemptPolicy {
            mode: demand.policy,
            output_tokens: timing.output_tokens,
        };
        let Some(mut attempt) = Attempt::open(
            app,
            worker,
            id,
            request.clone(),
            &journal,
            attempt_number,
            policy,
        ) else {
            app.store.record_timeline(
                id,
                TimelineEvent::new(TimelineKind::DispatchUnavailable)
                    .attempt(worker_id, attempt_number)
                    .code("worker_unavailable"),
            );
            // The ready snapshot can outlive its transport. Wait for a new
            // publication before trying to dispatch against that snapshot again.
            tokio::select! {
                changed = ready.changed() => changed.map_err(|_| "server shutting down".to_owned())?,
                _ = output.closed() => return Ok("Cancelled"),
                _ = sleep_until(deadline) => return Err(timeout()),
            }
            continue;
        };
        previous_worker = Some(worker_id);
        let dispatch = match last_attempt_worker.replace(worker_id) {
            None => TimelineKind::Dispatched,
            Some(previous) if previous == worker_id => TimelineKind::Retried,
            Some(_) => TimelineKind::Replaced,
        };
        let record = |kind| TimelineEvent::new(kind).attempt(worker_id, attempt_number);
        app.store.record_timeline(id, record(dispatch));
        if engine_recovery {
            app.store
                .record_timeline(id, record(TimelineKind::WaitEnded).code("engine_recovery"));
            engine_recovery = false;
        }
        let mut checkpoint_saved = false;
        timing
            .worker_wait_ms
            .get_or_insert_with(|| ms(worker_wait_started.elapsed()));
        loop {
            let event = tokio::select! {
                event = attempt.frames.recv() => event,
                _ = output.closed() => return Ok("Cancelled"),
                _ = sleep_until(deadline) => return Err(timeout()),
            };
            let Some(event) = event else {
                app.store.record_timeline(
                    id,
                    record(TimelineKind::Recovering).code("worker_disconnected"),
                );
                recovery_started.get_or_insert_with(Instant::now);
                break;
            };
            let (events, tokens, received) = match event {
                WorkerEvent::Frame {
                    ordinal,
                    mut pending,
                    received,
                } => {
                    let tokens = pending
                        .frame
                        .chunk
                        .as_ref()
                        .map_or(0, |chunk| chunk.tokens.len());
                    let mut events = if pending.bytes == 0
                        && pending.frame.chunk.is_none()
                        && pending
                            .frame
                            .events
                            .last()
                            .is_some_and(|event| terminal_kind(event).is_some())
                    {
                        // Terminal frames aren't uploaded or replayed by the worker.
                        std::mem::take(&mut pending.frame.events)
                    } else {
                        pending.frame.events.clone()
                    };
                    if !journal.received(ordinal, pending) {
                        app.store.record_timeline(
                            id,
                            record(TimelineKind::AttemptFailed).code("frame_out_of_order"),
                        );
                        return Err("worker checkpoint frame is out of order".into());
                    }
                    events.retain(|event| {
                        if event["type"] != "inferic.timing" {
                            return true;
                        }
                        if recovery_started.is_none() && timing.first_model_token_ms.is_none() {
                            timing.vllm_queue_ms = event["queue_ms"].as_f64().filter(|n| *n >= 0.0);
                            timing.vllm_prefill_ms =
                                event["prefill_ms"].as_f64().filter(|n| *n >= 0.0);
                        }
                        false
                    });
                    for event in &mut events {
                        label_context_exhaustion(event, output_limit, context_window);
                    }
                    journal.normalize(&mut events);
                    (events, tokens, received)
                }
                WorkerEvent::CacheSaved(gpu) => {
                    app.store
                        .record_timeline(id, record(TimelineKind::GpuCheckpointSaved));
                    journal.gpu = Some(gpu);
                    continue;
                }
                WorkerEvent::CheckpointMeasurement { pressure, recovery } => {
                    app.metrics.checkpoint_pressure(id, pressure);
                    crate::app::record_spot(app.store.checkpoint_measurement(
                        id,
                        attempt_number,
                        worker_id,
                        pressure,
                        recovery,
                    ));
                    continue;
                }
                WorkerEvent::InputSaved(object) => {
                    app.store
                        .record_timeline(id, record(TimelineKind::InputSaved));
                    journal.input = Some(object);
                    request = None;
                    continue;
                }
                WorkerEvent::BatchSaved(batch) => {
                    if !journal.saved(batch) {
                        app.metrics.checkpoint_failed();
                        app.store.record_timeline(
                            id,
                            record(TimelineKind::AttemptFailed).code("checkpoint_ack_out_of_order"),
                        );
                        return Err("worker checkpoint acknowledgement is out of order".into());
                    }
                    if !checkpoint_saved {
                        app.store
                            .record_timeline(id, record(TimelineKind::CheckpointSaved));
                        checkpoint_saved = true;
                    }
                    continue;
                }
                WorkerEvent::Failed {
                    message,
                    retryable: false,
                } => {
                    app.store.record_timeline(
                        id,
                        record(TimelineKind::AttemptFailed).code("request_failed"),
                    );
                    return Err(message);
                }
                WorkerEvent::Draining => {
                    app.store.record_timeline(
                        id,
                        record(TimelineKind::Recovering).code("worker_draining"),
                    );
                    recovery_started.get_or_insert_with(Instant::now);
                    break;
                }
                WorkerEvent::Wait { kind, active } => {
                    app.store.record_timeline(
                        id,
                        record(if active {
                            TimelineKind::WaitStarted
                        } else {
                            TimelineKind::WaitEnded
                        })
                        .code(kind.code()),
                    );
                    continue;
                }
                WorkerEvent::EngineRestart => {
                    app.store.record_timeline(
                        id,
                        record(TimelineKind::WaitStarted).code("engine_recovery"),
                    );
                    engine_recovery = true;
                    previous_worker = None;
                    recovery_started.get_or_insert_with(Instant::now);
                    break;
                }
                WorkerEvent::Failed {
                    retryable: true,
                    message,
                } => {
                    app.store.record_timeline(
                        id,
                        record(TimelineKind::Recovering).code("worker_retryable_failure"),
                    );
                    if local_retry_used {
                        app.store.record_timeline(
                            id,
                            record(TimelineKind::AttemptFailed).code("request_retry_exhausted"),
                        );
                        return Err(message);
                    }
                    local_retry_used = true;
                    previous_worker = None;
                    recovery_started.get_or_insert_with(Instant::now);
                    break;
                }
            };
            if tokens > 0 {
                app.metrics.record_tokens(tokens);
                if let Some(latency_ms) = timing.tokens(ingress, received, tokens as u64) {
                    app.metrics.record_first_model_token(latency_ms);
                }
                deadline = Instant::now() + DEADLINE;
            }
            for event in &events {
                let Some(queued) = tokio::time::timeout_at(deadline, send(output, event))
                    .await
                    .map_err(|_| timeout())?
                else {
                    return Ok("Cancelled");
                };
                if useful(event) {
                    if timing.first_useful_output_ms.is_none() {
                        let latency_ms = ms(queued - ingress);
                        timing.first_useful_output_ms = Some(latency_ms);
                        app.metrics.record_first_output(latency_ms);
                        app.store
                            .record_timeline(id, record(TimelineKind::FirstUsefulOutput));
                    }
                    if let Some(begin) = recovery_started.take() {
                        app.store
                            .record_timeline(id, record(TimelineKind::Recovered));
                        timing.recovery_ms = Some(ms(queued - begin));
                        timing.recoveries += 1;
                    }
                }
                if let Some(outcome) = terminal_kind(event) {
                    attempt.finished = true;
                    crate::worker::purge_checkpoints(app, id);
                    let _ = attempt.worker.send.send(Command::Completed { id });
                    timing.complete(ingress, queued, event);
                    if let Some(begin) = recovery_started.take() {
                        app.store
                            .record_timeline(id, record(TimelineKind::Recovered));
                        timing.recovery_ms = Some(ms(queued - begin));
                        timing.recoveries += 1;
                    }
                    return Ok(outcome);
                }
            }
            let _ = attempt.worker.send.send(Command::Consumed {
                id,
                end: journal.next,
            });
        }
    }
}

fn label_context_exhaustion(event: &mut Value, output_limit: Option<u64>, context_window: u32) {
    if event["type"] != "response.incomplete"
        || event["response"]["incomplete_details"]["reason"] != "max_output_tokens"
    {
        return;
    }

    let usage = &event["response"]["usage"];
    let (Some(input), Some(output)) = (
        usage["input_tokens"].as_u64(),
        usage["output_tokens"].as_u64(),
    ) else {
        return;
    };
    if input.saturating_add(output) < u64::from(context_window)
        || output_limit.is_some_and(|limit| output >= limit)
    {
        return;
    }

    event["type"] = json!("response.failed");
    let response = event["response"].as_object_mut().unwrap();
    response.remove("incomplete_details");
    response.insert("status".into(), json!("failed"));
    response.insert(
        "error".into(),
        json!({
            "code": CONTEXT_LENGTH_EXCEEDED,
            "message": "Inferic exhausted the model context window. Compact the conversation or reduce the input before continuing."
        }),
    );
}

fn terminal_kind(event: &Value) -> Option<&'static str> {
    match event["type"].as_str()? {
        "response.completed" => Some("Completed"),
        "response.incomplete" => Some("Incomplete"),
        "response.failed" | "error" => Some("Failed"),
        _ => None,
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

async fn send(output: &Events, event: &Value) -> Option<Instant> {
    let kind = event["type"].as_str().unwrap_or("error");
    let data = event.to_string();
    match output {
        Events::Legacy(sender) => {
            let permit = sender.reserve().await.ok()?;
            let queued = Instant::now();
            permit.send(Ok(Event::default().event(kind).data(data)));
            Some(queued)
        }
        Events::Replay(replay) => replay.publish(kind, data),
    }
}

fn timeout() -> String {
    "Nebius inference made no progress for ten minutes".into()
}
