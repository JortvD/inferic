use crate::{
    anthropic,
    app::Shared,
    capacity::Permit,
    chat,
    http::{ApiError, api_error, internal, with_request_id},
    journal::{Journal, ReplayState},
    replay::{EventStream, Replay},
    request_timing::{RequestTiming, ms, useful},
    responses,
    store::timelines::{Metrics as StageMetrics, TimelineEvent, TimelineKind, response_id},
    worker::{Worker, WorkerEvent},
};
use axum::{
    Json,
    extract::{FromRequest, Request},
    http::{HeaderMap, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use inferic_protocol::{
    CONTEXT_LENGTH_EXCEEDED, Command, EngineError, InferenceApi, checkpoints::Policy,
};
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
    Api {
        sender: mpsc::Sender<Value>,
        streaming: bool,
    },
}

impl Events {
    async fn closed(&self) {
        match self {
            Self::Legacy(sender) => sender.closed().await,
            Self::Replay(replay) => replay.closed().await,
            Self::Api { sender, .. } => sender.closed().await,
        }
    }

    fn streams_output(&self) -> bool {
        !matches!(
            self,
            Self::Api {
                streaming: false,
                ..
            }
        )
    }

    fn delivery(&self, event: TimelineEvent) -> TimelineEvent {
        if self.streams_output() {
            event
        } else {
            event.code("json_response")
        }
    }
}
const DEADLINE: Duration = Duration::from_secs(600);
const WORKER_READY_GRACE: Duration = Duration::from_secs(60);

pub(crate) async fn serve(app: Shared, body: Request, api: InferenceApi) -> Response {
    let id = Uuid::new_v4();
    with_request_id(serve_request(app, body, api, id).await, id)
}

async fn serve_request(app: Shared, body: Request, api: InferenceApi, id: Uuid) -> Response {
    let ingress = Instant::now();
    let messages = matches!(api, InferenceApi::Messages | InferenceApi::CountTokens);
    let mut headers = body.headers().clone();
    if messages {
        anthropic::authenticate(&mut headers);
    }
    let Json(request) = match Json::<Value>::from_request(body, &app).await {
        Ok(request) => request,
        Err(error) if messages => {
            return anthropic::api_response(id, api_error(error.status(), error.body_text()));
        }
        Err(error) if api == InferenceApi::ChatCompletions => {
            return api_error(error.status(), error.body_text()).into_response();
        }
        Err(error) => return error.into_response(),
    };
    match admit(app, headers, request, api, id, ingress, Instant::now()) {
        Ok(Admitted::Response(response)) if messages && !response.status().is_success() => {
            let (parts, _) = response.into_parts();
            let mut response = (
                parts.status,
                Json(anthropic::error(
                    id,
                    parts.status,
                    "Inferic is temporarily unavailable",
                )),
            )
                .into_response();
            if let Some(retry) = parts.headers.get(axum::http::header::RETRY_AFTER) {
                response
                    .headers_mut()
                    .insert(axum::http::header::RETRY_AFTER, retry.clone());
            }
            response
        }
        Ok(Admitted::Response(response)) => response,
        Ok(Admitted::Chat(receiver, options)) => chat::reply(receiver, options).await,
        Ok(Admitted::Messages(receiver, stream)) => {
            anthropic::reply(id, receiver, stream, api == InferenceApi::CountTokens).await
        }
        Err(error) if messages => anthropic::api_response(id, error),
        Err(error) => error.into_response(),
    }
}

enum Admitted {
    Response(Response),
    Chat(mpsc::Receiver<Value>, chat::Options),
    Messages(mpsc::Receiver<Value>, bool),
}

fn admit(
    app: Shared,
    headers: HeaderMap,
    mut request: Value,
    api: InferenceApi,
    id: Uuid,
    ingress: Instant,
    body_read: Instant,
) -> Result<Admitted, ApiError> {
    let key_id = authorize(&headers, &app)?;
    let mut reservation = app.benchmark.lock().unwrap();
    let budget = crate::budget::check(&app).map_err(internal)?;
    if budget.blocked() {
        return Err(crate::budget::rejection(&budget));
    }
    if let Some((id, _)) = &reservation.current {
        return Ok(Admitted::Response(crate::benchmarks::rejection(&app, *id)));
    }
    let mut messages_stream = None;
    let mut public_instructions = None;
    let chat = match api {
        InferenceApi::Responses => {
            public_instructions = responses::prepare(&mut request)?;
            None
        }
        InferenceApi::ChatCompletions => Some(chat::prepare(&mut request)?),
        InferenceApi::Messages | InferenceApi::CountTokens => {
            messages_stream = Some(anthropic::prepare(
                &mut request,
                api == InferenceApi::CountTokens,
            )?);
            None
        }
    };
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
    if resumable && api != InferenceApi::Responses {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Inferic-Resume is available only for Responses",
        ));
    }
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
    if api == InferenceApi::Responses {
        request["store"] = json!(false);
    }
    crate::session_cache::scope_request(&mut request, &headers, &key_id, api);
    if let Some(effort) = request.pointer_mut("/reasoning/effort") {
        map_reasoning_effort(effort);
    }
    let output_limit = request["max_output_tokens"].as_u64();
    let request = serde_json::to_string(&request).map_err(|error| internal(error.into()))?;
    let Some(replay) = ReplayState::new(app.replay_budget.clone(), Arc::from(request)) else {
        let (status, body) = api_error(
            StatusCode::TOO_MANY_REQUESTS,
            "Inferic's gateway replay memory is full",
        );
        return Ok(Admitted::Response(
            (status, [(axum::http::header::RETRY_AFTER, "1")], body).into_response(),
        ));
    };
    let (output, reply) = if let Some(options) = chat {
        let (sender, receiver) = mpsc::channel(64);
        (
            Events::Api {
                sender,
                streaming: options.stream,
            },
            Admitted::Chat(receiver, options),
        )
    } else if let Some(stream) = messages_stream {
        let (sender, receiver) = mpsc::channel(64);
        (
            Events::Api {
                sender,
                streaming: stream,
            },
            Admitted::Messages(receiver, stream),
        )
    } else if resumable {
        let (replay, stream) = app.replay.create(id, key_id.clone()).ok_or_else(|| {
            api_error(
                StatusCode::TOO_MANY_REQUESTS,
                "Inferic's response replay registry is full",
            )
        })?;
        (
            Events::Replay(replay),
            Admitted::Response(responses::sse_response(id, stream)),
        )
    } else {
        let (sender, receiver) = mpsc::channel(64);
        (
            Events::Legacy(sender),
            Admitted::Response(responses::sse_response(
                id,
                Box::pin(ReceiverStream::new(receiver)),
            )),
        )
    };
    let allowed = app
        .store
        .admit_request(id, &key_id, Some((ingress, body_read)))
        .map_err(internal)
        .and_then(|allowed| allowed.then_some(()).ok_or_else(invalid_key));
    if let Err(error) = allowed {
        if let Events::Replay(replay) = &output {
            replay.discard();
        }
        return Err(error);
    }
    let has_ready_worker = app.ready.borrow().is_some();
    if app.demand.load(Ordering::Acquire) == 0
        && !has_ready_worker
        && app.current_worker_id().is_none()
        && !app.scheduled_worker()
        && !app.startup_warm_active()
    {
        reservation.cold_start_request = Some(id);
    }
    app.startup_warm.lock().unwrap().take();
    let demand = Demand::new(app.clone(), id, permit, policy, api, public_instructions);
    drop(reservation);
    let admitted = Instant::now();
    let mut timing = RequestTiming::default();
    timing.body_read_ms = ms(body_read - ingress);
    timing.admission_ms = ms(admitted - body_read);
    tokio::spawn(run(
        demand,
        Journal::new(id, replay),
        output_limit,
        output,
        ingress,
        admitted,
        timing,
    ));
    Ok(reply)
}

pub(crate) fn map_reasoning_effort(effort: &mut Value) {
    // Qwen accepts low, medium, and xhigh when thinking is enabled.
    match effort.as_str() {
        Some("minimal") => *effort = json!("low"),
        Some("high" | "max") => *effort = json!("xhigh"),
        _ => {}
    }
}

pub(crate) fn sse(events: EventStream) -> Response {
    let stream = Sse::new(events).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(10))
            .text("inferic"),
    );
    (
        [(axum::http::header::CACHE_CONTROL, "no-cache, no-transform")],
        stream,
    )
        .into_response()
}

pub(crate) fn authorize(headers: &HeaderMap, app: &Shared) -> Result<String, ApiError> {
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

struct Demand {
    app: Shared,
    id: Uuid,
    _permit: Permit,
    policy: Policy,
    api: InferenceApi,
    public_instructions: Option<Value>,
    outcome: &'static str,
    output_tokens: u64,
}

impl Demand {
    fn new(
        app: Shared,
        id: Uuid,
        permit: Permit,
        policy: Policy,
        api: InferenceApi,
        public_instructions: Option<Value>,
    ) -> Self {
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
            api,
            public_instructions,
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
    api: InferenceApi,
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
    output_tokens: u64,
    last_token: Option<Instant>,
}

impl Attempt {
    fn open(
        app: &Shared,
        worker: Arc<Worker>,
        id: Uuid,
        previous_gpu: Option<&Arc<inferic_protocol::GpuCheckpoint>>,
        number: u32,
    ) -> Option<(Self, Option<Arc<inferic_protocol::GpuCheckpoint>>)> {
        let (sender, frames) = mpsc::unbounded_channel();
        let gpu = {
            let mut checkpoints = app.checkpoint_keys.lock().unwrap();
            let state = checkpoints.get(&id)?;
            if !worker.register_attempt(id, number, sender) {
                return None;
            }
            let registered = state
                .last_worker
                .filter(|previous| state.snapshots.contains(previous))
                .and_then(|previous| checkpoints.get(&previous))
                .and_then(|cache| cache.gpu.clone());
            let state = checkpoints.get_mut(&id).unwrap();
            state.worker = Some(worker.id);
            state.last_worker = Some(worker.id);
            registered.or_else(|| previous_gpu.cloned())
        };
        app.metrics.unqueued(id);
        app.metrics.dispatched();
        Some((
            Self {
                app: app.clone(),
                worker,
                id,
                frames,
                finished: false,
                number,
                output_tokens: 0,
                last_token: None,
            },
            gpu,
        ))
    }

    async fn dispatch(
        &mut self,
        replay: &ReplayState,
        gpu: Option<Arc<inferic_protocol::GpuCheckpoint>>,
        policy: AttemptPolicy,
    ) -> Result<Dispatch, StreamError> {
        let mut first = 0;
        let mut tail = Vec::new();
        let mut bytes = 0;
        for chunk in replay.frames() {
            bytes += chunk.bytes + 128;
            tail.push(chunk);
            if bytes < inferic_protocol::REPLAY_SEGMENT_TARGET {
                continue;
            }
            let end = first + tail.len() as u64;
            let command = Command::ReplayPrefix {
                id: self.id,
                attempt: self.number,
                first,
                chunks: std::mem::take(&mut tail),
            };
            if self.worker.send.send(command).is_err() {
                return Ok(Dispatch::Interrupted {
                    engine_restart: false,
                });
            }
            loop {
                match self.frames.recv().await {
                    Some(WorkerEvent::ReplayAccepted(through)) if through == end => break,
                    Some(WorkerEvent::Wait { .. }) => {}
                    Some(WorkerEvent::EngineRestart) => {
                        return Ok(Dispatch::Interrupted {
                            engine_restart: true,
                        });
                    }
                    Some(WorkerEvent::Draining) | None => {
                        return Ok(Dispatch::Interrupted {
                            engine_restart: false,
                        });
                    }
                    _ => return Err("worker replay prefix acknowledgement is out of order".into()),
                }
            }
            first = end;
            bytes = 0;
        }
        let estimates = if gpu.is_some() && policy.mode == Policy::Auto {
            match self.app.store.checkpoint_estimates(self.worker.id) {
                Ok(estimates) => estimates,
                Err(error) => {
                    tracing::warn!(%error, "could not load checkpoint estimates");
                    None
                }
            }
        } else {
            None
        };
        if self
            .worker
            .send
            .send(Command::Infer {
                id: self.id,
                api: policy.api,
                attempt: self.number,
                request: Some(replay.request()),
                prefix_frames: first,
                tail,
                gpu: gpu.as_deref().cloned(),
                checkpoint_policy: policy.mode,
                estimates,
                resume_output_tokens: policy.output_tokens,
            })
            .is_err()
        {
            return Ok(Dispatch::Interrupted {
                engine_restart: false,
            });
        }
        crate::app::record_spot(self.app.store.cost_attempt(
            self.worker.id,
            self.id,
            self.number,
            true,
        ));
        Ok(Dispatch::Started)
    }
}

enum Dispatch {
    Started,
    Interrupted { engine_restart: bool },
}

impl Drop for Attempt {
    fn drop(&mut self) {
        if let Some(last) = self.last_token {
            self.app.store.record_timeline_at(
                self.id,
                last,
                TimelineEvent::new(TimelineKind::GenerationEnded)
                    .attempt(self.worker.id, self.number)
                    .metrics(StageMetrics {
                        output_tokens: Some(self.output_tokens),
                        ..Default::default()
                    }),
            );
        }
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

enum StreamError {
    Budget(crate::store::budget::Gate),
    Inference {
        message: String,
        engine_error: Option<EngineError>,
    },
}

impl From<String> for StreamError {
    fn from(message: String) -> Self {
        Self::Inference {
            message,
            engine_error: None,
        }
    }
}

impl From<&str> for StreamError {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

fn engine_status(message: &str, engine_error: Option<&EngineError>) -> Option<StatusCode> {
    if let Some(error) = engine_error {
        return StatusCode::from_u16(error.status).ok();
    }
    // Older workers send only a diagnostic string.
    message
        .strip_prefix("vLLM returned HTTP ")
        .and_then(|status| status.split_ascii_whitespace().next())
        .and_then(|code| code.parse::<u16>().ok())
        .and_then(|code| StatusCode::from_u16(code).ok())
}

fn invalid_engine_request(status: Option<StatusCode>) -> bool {
    status.is_some_and(|status| {
        status.is_client_error()
            && !matches!(
                status,
                StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
            )
    })
}

async fn run(
    mut demand: Demand,
    mut journal: Journal,
    output_limit: Option<u64>,
    output: Events,
    ingress: Instant,
    admitted: Instant,
    mut timing: RequestTiming,
) {
    let id = demand.id;
    let result = stream(
        &demand,
        &mut journal,
        output_limit,
        &output,
        ingress,
        admitted,
        &mut timing,
    )
    .await;
    drop(journal);
    demand.outcome = match &result {
        Ok(outcome) => outcome,
        Err(StreamError::Budget(_)) => "Budget blocked",
        Err(StreamError::Inference { .. }) => "Failed",
    };
    let health = match &result {
        Ok("Completed" | "Incomplete") => Some(false),
        Ok("Failed") => Some(true),
        Err(StreamError::Inference {
            message,
            engine_error,
        }) if !invalid_engine_request(engine_status(message, engine_error.as_ref())) => Some(true),
        _ => None,
    };
    if let Err(failure) = result {
        let (message, budget_blocked, engine_error) = match failure {
            StreamError::Budget(gate) => (gate.message(), true, None),
            StreamError::Inference {
                message,
                engine_error,
            } => (message, false, engine_error),
        };
        let status = engine_status(&message, engine_error.as_ref());
        let context_limit = match &engine_error {
            Some(error) => error.category.as_deref() == Some(CONTEXT_LENGTH_EXCEEDED),
            None => message.starts_with(
                "vLLM returned HTTP 400 Bad Request: This model's maximum context length is ",
            ),
        };
        let code = if budget_blocked {
            "inferic_spending_limit"
        } else if context_limit {
            CONTEXT_LENGTH_EXCEEDED
        } else {
            "inferic_inference_failed"
        };
        let error = match demand.api {
            InferenceApi::ChatCompletions => chat::failure(
                &message,
                code,
                status,
                engine_error
                    .as_ref()
                    .and_then(|error| error.param.as_deref()),
            ),
            InferenceApi::Messages | InferenceApi::CountTokens => anthropic::error(
                id,
                match status {
                    _ if budget_blocked => StatusCode::SERVICE_UNAVAILABLE,
                    Some(StatusCode::TOO_MANY_REQUESTS) => StatusCode::TOO_MANY_REQUESTS,
                    Some(StatusCode::SERVICE_UNAVAILABLE) => StatusCode::SERVICE_UNAVAILABLE,
                    status if invalid_engine_request(status) => StatusCode::BAD_REQUEST,
                    _ => StatusCode::BAD_GATEWAY,
                },
                if code == CONTEXT_LENGTH_EXCEEDED {
                    format!("prompt is too long: {message}")
                } else {
                    message
                },
            ),
            InferenceApi::Responses => json!({
                "type": "response.failed",
                "response": {
                    "id": response_id(id),
                    "status": "failed",
                    "error": { "code": code, "message": message }
                }
            }),
        };
        demand
            .app
            .store
            .record_timeline(id, TimelineEvent::new(TimelineKind::DeliveryStarted));
        if let Ok(Some(queued)) =
            tokio::time::timeout(Duration::from_secs(2), send(&output, &error)).await
        {
            timing.complete(ingress, queued, &error);
            demand.app.store.record_timeline_at(
                id,
                queued,
                output.delivery(TimelineEvent::new(TimelineKind::Delivered)),
            );
        }
    }
    timing.summarize();
    demand.output_tokens = timing.output_tokens;
    let (app, outcome) = (demand.app.clone(), demand.outcome);
    app.metrics.request_timing(&timing);
    drop(demand);
    let persistence = tokio::task::spawn_blocking(move || {
        app.store
            .end_with_health(id, outcome, timing.output_tokens, Some(&timing), health)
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
    journal: &mut Journal,
    output_limit: Option<u64>,
    output: &Events,
    ingress: Instant,
    admitted: Instant,
    timing: &mut RequestTiming,
) -> Result<&'static str, StreamError> {
    let app = &demand.app;
    let id = demand.id;
    let started = Instant::now();
    let mut deadline = started + DEADLINE;
    let mut recovery_started = None;
    let mut budget = app.budget.subscribe();
    let worker_wait_started = started;
    let mut ready = app.ready.subscribe();
    let mut previous_worker = None;
    let mut last_attempt_worker = None;
    let mut attempt_number = 0;
    let mut local_retry_used = false;
    let mut engine_recovery = false;
    let mut sent_client_output = false;
    let chat_identity =
        (demand.api == InferenceApi::ChatCompletions).then(|| chat::Identity::new(id));
    loop {
        let Some(replay) = journal.replay.as_ref() else {
            return Err(
                "The worker stopped after this request exceeded gateway replay memory".into(),
            );
        };
        app.store
            .record_timeline(id, TimelineEvent::new(TimelineKind::WaitingForWorker));
        let worker_deadline = deadline.max(
            recovery_started.unwrap_or(worker_wait_started)
                + Duration::from_secs(crate::runtime::WORKER_STARTUP_TIMEOUT_SECS)
                + WORKER_READY_GRACE,
        );
        let worker = tokio::select! {
            gate = crate::budget::wait_for_block(&mut budget) => return Err(StreamError::Budget(gate)),
            worker = wait_worker(&mut ready, previous_worker) => worker?,
            _ = output.closed() => return Ok("Cancelled"),
            _ = sleep_until(worker_deadline) => {
                return Err("Nebius worker did not become ready before the startup deadline".into());
            },
        };
        let queued_at = Instant::now();
        attempt_number += 1;
        let worker_id = worker.id;
        let record = |kind| TimelineEvent::new(kind).attempt(worker_id, attempt_number);
        app.store
            .record_timeline_at(id, queued_at, record(TimelineKind::WorkerAvailable));
        let permit = tokio::select! {
            gate = crate::budget::wait_for_block(&mut budget) => return Err(StreamError::Budget(gate)),
            permit = app.active.acquire() => permit.map_err(|_| "server shutting down".to_owned())?,
            changed = ready.changed() => {
                changed.map_err(|_| "server shutting down".to_owned())?;
                continue;
            },
            _ = output.closed() => return Ok("Cancelled"),
            _ = sleep_until(deadline.max(queued_at + WORKER_READY_GRACE)) => return Err(timeout().into()),
        };
        let context_window = worker
            .context()
            .unwrap_or_else(|| app.inference_limits().context_window);
        let policy = AttemptPolicy {
            api: demand.api,
            mode: demand.policy,
            output_tokens: timing.output_tokens,
        };
        let admission = app.benchmark.lock().unwrap();
        if app
            .ready
            .borrow()
            .as_ref()
            .is_none_or(|current| !Arc::ptr_eq(current, &worker))
        {
            continue;
        }
        timing.gateway_queue_ms.get_or_insert_with(|| {
            ms(started.saturating_duration_since(admitted) + queued_at.elapsed())
        });
        timing
            .worker_wait_ms
            .get_or_insert_with(|| ms(queued_at - worker_wait_started));
        let gate = app.budget.borrow().clone();
        if gate.blocked() {
            return Err(StreamError::Budget(gate));
        }
        let attempt = Attempt::open(app, worker, id, journal.gpu.as_ref(), attempt_number);
        drop(admission);
        let Some((mut attempt, gpu)) = attempt else {
            drop(permit);
            app.store.record_timeline(
                id,
                TimelineEvent::new(TimelineKind::DispatchUnavailable)
                    .attempt(worker_id, attempt_number)
                    .code("worker_unavailable"),
            );
            // The ready snapshot can outlive its transport. Wait for a new
            // publication before trying to dispatch against that snapshot again.
            tokio::select! {
                gate = crate::budget::wait_for_block(&mut budget) => return Err(StreamError::Budget(gate)),
                changed = ready.changed() => changed.map_err(|_| "server shutting down".to_owned())?,
                _ = output.closed() => return Ok("Cancelled"),
                _ = sleep_until(deadline) => return Err(timeout().into()),
            }
            continue;
        };
        let dispatch_kind = if attempt_number > 1 {
            record(TimelineKind::DispatchStarted)
                .code("replay")
                .metrics(StageMetrics {
                    replay_frames: Some(journal.next),
                    ..Default::default()
                })
        } else {
            record(TimelineKind::DispatchStarted)
        };
        app.store.record_timeline(id, dispatch_kind);
        deadline = deadline.max(Instant::now() + WORKER_READY_GRACE);
        let dispatched = tokio::select! {
            result = attempt.dispatch(replay, gpu, policy) => result?,
            gate = crate::budget::wait_for_block(&mut budget) => return Err(StreamError::Budget(gate)),
            _ = output.closed() => return Ok("Cancelled"),
            _ = sleep_until(deadline) => return Err(timeout().into()),
        };
        if let Dispatch::Interrupted { engine_restart } = dispatched {
            app.store.record_timeline(
                id,
                record(TimelineKind::DispatchInterrupted).code(if engine_restart {
                    "engine_recovery"
                } else {
                    "worker_disconnected"
                }),
            );
            previous_worker = (!engine_restart).then_some(worker_id);
            recovery_started.get_or_insert_with(Instant::now);
            continue;
        }
        previous_worker = Some(worker_id);
        let dispatch = match last_attempt_worker.replace(worker_id) {
            None => TimelineKind::Dispatched,
            Some(previous) if previous == worker_id => TimelineKind::Retried,
            Some(_) => TimelineKind::Replaced,
        };
        app.store.record_timeline(id, record(dispatch));
        if engine_recovery {
            app.store
                .record_timeline(id, record(TimelineKind::WaitEnded).code("engine_recovery"));
            engine_recovery = false;
        }
        let mut engine_timing = StageMetrics::default();
        loop {
            let event = tokio::select! {
                event = attempt.frames.recv() => event,
                _ = output.closed() => return Ok("Cancelled"),
                _ = sleep_until(deadline) => return Err(timeout().into()),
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
                    let terminal = pending.frame.chunk.is_none()
                        && pending
                            .frame
                            .events
                            .last()
                            .is_some_and(|event| terminal_kind(event).is_some());
                    let was_recoverable = journal.replay.is_some();
                    if !journal.received(ordinal, &pending, terminal) {
                        app.store.record_timeline(
                            id,
                            record(TimelineKind::AttemptFailed).code("frame_out_of_order"),
                        );
                        return Err("worker stream frame is out of order".into());
                    }
                    if was_recoverable && journal.replay.is_none() {
                        app.store
                            .record_timeline(id, record(TimelineKind::ReplayMemoryExhausted));
                    }
                    let mut events = std::mem::take(&mut pending.frame.events);
                    events.retain(|event| {
                        if event["type"] != "inferic.timing" {
                            return true;
                        }
                        let duration = |field: &str| {
                            event[field]
                                .as_f64()
                                .filter(|n| (0.0..=86_400_000.0).contains(n))
                        };
                        engine_timing.queue_ms = duration("queue_ms");
                        engine_timing.prefill_ms = duration("prefill_ms");
                        if recovery_started.is_none() && timing.first_model_token_ms.is_none() {
                            timing.vllm_queue_ms = engine_timing.queue_ms;
                            timing.vllm_prefill_ms = engine_timing.prefill_ms;
                        }
                        false
                    });
                    if let Some(identity) = &chat_identity {
                        for event in &mut events {
                            identity.normalize(event);
                        }
                    } else if demand.api == InferenceApi::Responses {
                        for event in &mut events {
                            if let Some(original) = &demand.public_instructions
                                && let Some(instructions) =
                                    event.pointer_mut("/response/instructions")
                            {
                                *instructions = original.clone();
                            }
                            responses::label_context_exhaustion(
                                event,
                                output_limit,
                                context_window,
                            );
                        }
                        journal.normalize(&mut events);
                    }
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
                WorkerEvent::Progress(progress, received) => {
                    let event = match progress {
                        inferic_protocol::RequestProgress::RequestReceived => {
                            record(TimelineKind::RequestReceived)
                        }
                        inferic_protocol::RequestProgress::EngineRequested => {
                            record(TimelineKind::EngineRequested)
                        }
                        inferic_protocol::RequestProgress::RecoveryDecision { decision } => {
                            let mut event = record(TimelineKind::RecoveryDecision);
                            event.decision = Some(decision);
                            event
                        }
                    };
                    app.store.record_timeline_at(id, received, event);
                    continue;
                }
                WorkerEvent::ReplayAccepted(_) => {
                    return Err("unexpected worker replay acknowledgement".into());
                }
                WorkerEvent::Failed {
                    message,
                    retryable: false,
                    engine_error,
                } => {
                    app.store.record_timeline(
                        id,
                        record(TimelineKind::AttemptFailed).code("request_failed"),
                    );
                    return Err(StreamError::Inference {
                        message,
                        engine_error,
                    });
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
                    engine_error,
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
                        return Err(StreamError::Inference {
                            message,
                            engine_error,
                        });
                    }
                    local_retry_used = true;
                    previous_worker = None;
                    recovery_started.get_or_insert_with(Instant::now);
                    break;
                }
            };
            if tokens > 0 {
                if attempt.last_token.is_none() {
                    app.store.record_timeline_at(
                        id,
                        received,
                        record(TimelineKind::FirstModelToken).metrics(engine_timing),
                    );
                }
                attempt.last_token = Some(received);
                attempt.output_tokens += tokens as u64;
                app.metrics.record_tokens(tokens);
                if let Some(latency_ms) = timing.tokens(ingress, received, tokens as u64) {
                    app.metrics.record_first_model_token(latency_ms);
                }
                deadline = Instant::now() + DEADLINE;
            }
            for event in &events {
                let terminal = terminal_kind(event);
                if terminal.is_some() {
                    app.store.record_timeline_at(
                        id,
                        received,
                        record(TimelineKind::DeliveryStarted),
                    );
                }
                let Some(queued) = tokio::time::timeout_at(deadline, send(output, event))
                    .await
                    .map_err(|_| timeout())?
                else {
                    return Ok("Cancelled");
                };
                let useful_output =
                    useful(event) || chat::useful(event) || anthropic::useful(event);
                if output.streams_output()
                    && !sent_client_output
                    && (useful_output || visible_model_delta(event))
                {
                    app.store.record_timeline_at(
                        id,
                        queued,
                        record(TimelineKind::FirstClientOutput),
                    );
                    sent_client_output = true;
                }
                if useful_output {
                    if timing.first_useful_output_ms.is_none() {
                        let latency_ms = ms(queued - ingress);
                        timing.first_useful_output_ms = Some(latency_ms);
                        app.metrics.record_first_output(latency_ms);
                        app.store.record_timeline_at(
                            id,
                            queued,
                            record(TimelineKind::FirstUsefulOutput),
                        );
                    }
                    if let Some(begin) = recovery_started.take() {
                        app.store
                            .record_timeline(id, record(TimelineKind::Recovered));
                        timing.recovery_ms = Some(ms(queued - begin));
                        timing.recoveries += 1;
                    }
                }
                if let Some(outcome) = terminal {
                    attempt.finished = true;
                    crate::worker::purge_checkpoints(app, id);
                    let _ = attempt.worker.send.send(Command::Completed { id });
                    timing.complete(ingress, queued, event);
                    app.store.record_timeline_at(
                        id,
                        queued,
                        output.delivery(record(TimelineKind::Delivered).metrics(StageMetrics {
                            prompt_tokens: timing.prompt_tokens,
                            cached_tokens: timing.cached_tokens,
                            ..Default::default()
                        })),
                    );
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

fn visible_model_delta(event: &Value) -> bool {
    let nonempty = |value: &Value| value.as_str().is_some_and(|text| !text.is_empty());
    match event["type"].as_str() {
        Some(
            "response.reasoning_text.delta"
            | "response.reasoning_summary_text.delta"
            | "response.function_call_arguments.delta"
            | "response.custom_tool_call_input.delta",
        ) => nonempty(&event["delta"]),
        Some("content_block_delta") => ["thinking", "partial_json"]
            .iter()
            .any(|field| nonempty(&event["delta"][field])),
        _ if event["object"] == "chat.completion.chunk" => {
            let delta = &event["choices"][0]["delta"];
            nonempty(&delta["reasoning"])
                || nonempty(&delta["reasoning_content"])
                || delta["tool_calls"]
                    .as_array()
                    .is_some_and(|calls| !calls.is_empty())
        }
        _ => false,
    }
}

fn terminal_kind(event: &Value) -> Option<&'static str> {
    if event["type"] == chat::COMPLETED {
        return Some(if event["finish_reason"] == "length" {
            "Incomplete"
        } else {
            "Completed"
        });
    }
    match event["type"].as_str()? {
        "response.completed" => Some("Completed"),
        anthropic::COUNTED => Some("Completed"),
        anthropic::COMPLETED => Some(if event["stop_reason"] == "max_tokens" {
            "Incomplete"
        } else {
            "Completed"
        }),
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
    match output {
        Events::Legacy(sender) => {
            let permit = sender.reserve().await.ok()?;
            let queued = Instant::now();
            permit.send(Ok(Event::default().event(kind).data(event.to_string())));
            Some(queued)
        }
        Events::Replay(replay) => replay.publish(kind, event.to_string()),
        Events::Api { sender, .. } => {
            let permit = sender.reserve().await.ok()?;
            let queued = Instant::now();
            permit.send(event.clone());
            Some(queued)
        }
    }
}

pub(crate) fn timeout() -> String {
    "Nebius inference made no progress for ten minutes".into()
}
