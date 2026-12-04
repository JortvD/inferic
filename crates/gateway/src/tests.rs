use crate::{
    admin::{admin_router, remote_dashboard_router},
    app::{App, Dashboard, Shared},
    http::public_router,
    metrics, store,
    worker::{Slot, SlotEvent, SlotRecord, SlotReports, Worker, WorkerEvent, deliver},
};
use axum::http::StatusCode;
use axum::{
    body::{Body, to_bytes},
    http::Request,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures::{SinkExt, StreamExt};
use inferic_artifacts as artifacts;
use inferic_artifacts::MAX_CONTEXT_WINDOW;
use inferic_protocol::{self as protocol, CONTEXT_LENGTH_EXCEEDED, Command, EngineError, Report};
use protocol::{Chunk, Frame};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::{Notify, mpsc, watch};
use tower::ServiceExt;
use uuid::Uuid;

mod anthropic;
mod chat_completions;
mod loopback_gateway;
mod responses;

pub(super) const TOKEN: &str = "inf_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const CONTEXT_REJECTION: &str = concat!(
    "vLLM returned HTTP 400 Bad Request: This model's maximum context length is 65536 tokens. ",
    "However, your prompt contains at least 65537 input tokens, which exceeds this limit ",
    "even without any output tokens. Please reduce the length of the input prompt. ",
    "(parameter=input_tokens, value=65537)"
);

fn assert_request_headers(response: &axum::response::Response, id: Uuid) {
    let expected = id.simple().to_string();
    assert_eq!(
        response.headers()["x-request-id"].to_str().unwrap(),
        expected
    );
    assert_eq!(
        response.headers()["request-id"],
        response.headers()["x-request-id"]
    );
}

pub(super) struct TestDir(pub(super) std::path::PathBuf);

impl TestDir {
    pub(super) fn new() -> Self {
        let path = std::env::temp_dir().join(format!("inferic-test-{}", Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn test_manifest() -> artifacts::Manifest {
    artifacts::Manifest {
        release: artifacts::RELEASE.into(),
        revision: artifacts::REVISION.into(),
        image: artifacts::IMAGE.into(),
        files: [
            artifacts::RUNTIME_PATH,
            "model/config.json",
            "model/model.safetensors",
        ]
        .into_iter()
        .map(|path| artifacts::Artifact {
            path: path.into(),
            sha256: "a".repeat(64),
            bytes: 1,
            range_sha256: Vec::new(),
        })
        .collect(),
    }
}

pub(super) fn app(dir: &TestDir) -> Shared {
    let store = store::Store::open(&dir.0.join("fixture.sqlite")).unwrap();
    store.seed_api_key(TOKEN, None).unwrap();
    app_with_store(store)
}

fn app_with_store(store: store::Store) -> Shared {
    let capacity = crate::capacity::CapacitySettings::default();
    let paused = store.get("paused").unwrap().unwrap_or(false);
    Arc::new(App {
        store,
        benchmark: Mutex::default(),
        metrics: metrics::LiveMetrics::default(),
        replay: crate::replay::ReplayHub::default(),
        encryption_key: [0; 32],
        origin: "https://inferic.example.test".into(),
        owner: Uuid::new_v4(),
        installed: tokio::sync::Mutex::new(None),
        checkpoint_keys: Mutex::default(),
        handoff_receipts: Mutex::default(),
        slot: Mutex::new(None),
        candidate: Mutex::default(),
        draining: Mutex::default(),
        migration: Mutex::new(crate::runtime::migration::State::default()),
        ready: watch::channel(None).0,
        manifest: Mutex::new(Some(test_manifest())),
        demand: AtomicUsize::new(0),
        wake: Notify::new(),
        capacity: Mutex::new(capacity),
        replay_budget: Arc::new(crate::journal::ReplayBudget::new(capacity.replay_bytes())),
        inference: Mutex::default(),
        admission: crate::capacity::Limit::new(capacity.total_requests),
        active: crate::capacity::Limit::new(capacity.active_requests),
        paused: AtomicBool::new(paused),
        budget: watch::channel(Default::default()).0,
        installing: AtomicBool::new(false),
        checkpoints_ready: AtomicBool::new(true),
        staging_requested: AtomicBool::new(false),
        idle_secs: Mutex::new(900),
        startup_warm_secs: Mutex::new(crate::startup_warm::DEFAULT_SECONDS),
        startup_warm: Mutex::default(),
        allocation_timeout_secs: Mutex::new(crate::runtime::DEFAULT_ALLOCATION_TIMEOUT_SECS),
        handoff: Mutex::default(),
        warm_schedule: Mutex::new(
            crate::warm_schedule::ScheduleSettings::default()
                .build()
                .unwrap(),
        ),
        status: Mutex::new(Dashboard::default()),
    })
}

fn worker(app: &Shared) -> (Arc<Worker>, mpsc::UnboundedReceiver<Command>) {
    let (send, commands) = mpsc::unbounded_channel();
    let worker = Arc::new(Worker::new(Uuid::new_v4(), send));
    app.ready.send_replace(Some(worker.clone()));
    (worker, commands)
}

fn prepared_request(request: &str) -> Value {
    serde_json::from_str(request).unwrap()
}

fn request() -> Request<Body> {
    Request::post("/v1/responses")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::from(
            json!({"model":"inferic", "stream":true, "input":"say hello"}).to_string(),
        ))
        .unwrap()
}

#[tokio::test]
async fn responses_translate_codex_effort_for_qwen() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (_, mut commands) = worker(&app);
    let router = public_router(app);
    for (effort, expected) in [
        ("minimal", "low"),
        ("high", "xhigh"),
        ("max", "xhigh"),
        ("none", "none"),
        ("low", "low"),
        ("medium", "medium"),
        ("xhigh", "xhigh"),
    ] {
        let body = json!({
            "model": "inferic",
            "stream": true,
            "input": "say hello",
            "reasoning": {"effort": effort, "summary": "auto"}
        });
        let (parts, _) = request().into_parts();
        let response = router
            .clone()
            .oneshot(Request::from_parts(parts, Body::from(body.to_string())))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let Command::Infer { request, .. } = receive(&mut commands).await else {
            panic!("expected inference");
        };
        assert_eq!(
            prepared_request(&request.unwrap())["reasoning"],
            json!({"effort": expected, "summary": "auto"})
        );
        drop(response);
        assert!(matches!(
            receive(&mut commands).await,
            Command::Cancel { .. }
        ));
    }
}

#[tokio::test]
async fn context_exhaustion_is_distinct_from_an_output_limit() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (worker, mut commands) = worker(&app);
    let router = public_router(app);
    for (limit, input, expected) in [
        (None, MAX_CONTEXT_WINDOW - 536, "response.failed"),
        (Some(1_000), MAX_CONTEXT_WINDOW - 536, "response.failed"),
        (Some(536), MAX_CONTEXT_WINDOW - 536, "response.incomplete"),
        (None, 1_000, "response.incomplete"),
    ] {
        let body = json!({
            "model": "inferic",
            "stream": true,
            "input": "say hello",
            "max_output_tokens": limit
        });
        let (parts, _) = request().into_parts();
        let response = router
            .clone()
            .oneshot(Request::from_parts(parts, Body::from(body.to_string())))
            .await
            .unwrap();
        let Command::Infer { id, .. } = receive(&mut commands).await else {
            panic!("expected inference");
        };
        frame(
            &worker,
            id,
            0,
            None,
            vec![json!({
                "type": "response.incomplete",
                "response": {
                    "id": "fixture",
                    "status": "incomplete",
                    "incomplete_details": {"reason": "max_output_tokens"},
                    "usage": {"input_tokens": input, "output_tokens": 536}
                }
            })],
        )
        .await;
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let events = sse_data(&body);
        assert_eq!(events[0]["type"], expected);
        assert_eq!(
            events[0]["response"]["id"],
            store::timelines::response_id(id)
        );
        if expected == "response.failed" {
            assert_eq!(events[0]["response"]["status"], "failed");
            assert_eq!(
                events[0]["response"]["error"]["code"],
                "context_length_exceeded"
            );
        }
        assert!(matches!(
            receive(&mut commands).await,
            Command::Completed { .. }
        ));
    }
}

#[tokio::test]
async fn model_listing_and_recovered_context_exhaustion_use_the_serving_limit() {
    let dir = TestDir::new();
    let app = app(&dir);
    let router = public_router(app.clone());
    let models = || async {
        let response = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/models")
                    .header("authorization", format!("Bearer {TOKEN}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice::<Value>(&body).unwrap()["data"][0]["max_model_len"]
            .as_u64()
            .unwrap()
    };
    assert_eq!(models().await, u64::from(MAX_CONTEXT_WINDOW));
    let (first, mut first_commands) = worker(&app);
    first.set_context(1_048_576);
    assert_eq!(models().await, 1_048_576);

    let response = router.clone().oneshot(request()).await.unwrap();
    let Command::Infer { id, .. } = receive(&mut first_commands).await else {
        panic!("expected first attempt");
    };
    first.disconnect();
    let (replacement, mut replacement_commands) = worker(&app);
    replacement.set_context(196_608);
    assert_eq!(models().await, 196_608);
    assert!(matches!(
        receive(&mut replacement_commands).await,
        Command::Infer { attempt: 2, .. }
    ));
    frame(
        &replacement,
        id,
        0,
        None,
        vec![json!({
            "type":"response.incomplete",
            "response":{"status":"incomplete",
                "incomplete_details":{"reason":"max_output_tokens"},
                "usage":{"input_tokens":196_600,"output_tokens":8}}
        })],
    )
    .await;
    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        sse_data(&body)[0]["response"]["error"]["code"],
        "context_length_exceeded"
    );
    assert_eq!(app.inference_limits().auto_compact_token_limit, 229_376);
}

#[tokio::test]
async fn vllm_context_rejection_is_a_terminal_context_error() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (worker, mut commands) = worker(&app);
    let router = public_router(app);
    for (message, code, engine_error) in [
        (CONTEXT_REJECTION, CONTEXT_LENGTH_EXCEEDED, None),
        (
            "vLLM returned HTTP 400 Bad Request: Invalid image URL",
            "inferic_inference_failed",
            None,
        ),
        (
            "Fixture token limit",
            CONTEXT_LENGTH_EXCEEDED,
            Some(EngineError {
                status: 400,
                category: Some(CONTEXT_LENGTH_EXCEEDED.into()),
                param: Some("input_tokens".into()),
            }),
        ),
    ] {
        let response = router.clone().oneshot(request()).await.unwrap();
        let Command::Infer { id, .. } = receive(&mut commands).await else {
            panic!("expected inference");
        };
        assert_request_headers(&response, id);
        deliver(
            &worker,
            id,
            WorkerEvent::Failed {
                message: message.into(),
                retryable: false,
                engine_error,
            },
        )
        .await;

        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert_eq!(
            sse_data(&body),
            vec![json!({
                "type": "response.failed",
                "response": {
                    "id": store::timelines::response_id(id),
                    "status": "failed",
                    "error": {"code": code, "message": message}
                }
            })]
        );
        assert!(matches!(
            receive(&mut commands).await,
            Command::Cancel { id: cancelled } if cancelled == id
        ));
    }
}

#[tokio::test]
async fn request_retries_same_worker_when_transport_detaches_before_dispatch() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (active, mut commands) = worker(&app);
    active.online(false);

    let response = public_router(app.clone()).oneshot(request()).await.unwrap();
    let response_id = response.headers()["inferic-response-id"].to_str().unwrap();
    let id = store::timelines::parse_response_id(response_id).unwrap();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let timeline = app.store.request_timeline(id, None).unwrap().unwrap();
            let entries = serde_json::to_value(timeline).unwrap();
            if entries["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["kind"] == "dispatch_unavailable")
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("dispatch should reach the detached worker");

    app.ready.send_replace(None);
    tokio::task::yield_now().await;
    active.online(true);
    app.ready.send_replace(Some(active));
    assert!(matches!(
        receive(&mut commands).await,
        Command::Infer { id: actual, attempt: 2, .. } if actual == id
    ));
}

fn pending(chunk: Option<Chunk>, events: Vec<Value>) -> inferic_protocol::PendingFrame {
    let frame = Frame { chunk, events };
    let bytes = serde_json::to_vec(&frame).unwrap().len();
    inferic_protocol::PendingFrame { frame, bytes }
}

async fn frame(worker: &Worker, id: Uuid, ordinal: u64, chunk: Option<Chunk>, events: Vec<Value>) {
    deliver(
        worker,
        id,
        WorkerEvent::Frame {
            ordinal,
            pending: pending(chunk, events),
            received: tokio::time::Instant::now(),
        },
    )
    .await;
}

fn text_delta(text: &str) -> Value {
    json!({"type":"response.output_text.delta","delta":text,"output_index":0,"content_index":0,"item_id":"temporary"})
}

fn chunk(tokens: Vec<u32>, text: &str) -> Chunk {
    Chunk {
        tokens,
        text: text.into(),
        stop_reason: None,
        finish_reason: None,
    }
}

async fn receive(commands: &mut mpsc::UnboundedReceiver<Command>) -> Command {
    tokio::time::timeout(Duration::from_secs(5), commands.recv())
        .await
        .unwrap()
        .unwrap()
}

fn sse_data(bytes: &[u8]) -> Vec<Value> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

async fn dashboard_cookie(
    router: &axum::Router,
    origin: &str,
    username: &str,
    password: &str,
) -> String {
    let host = origin.split_once("://").unwrap().1;
    let response = router
        .clone()
        .oneshot(
            Request::post("/api/auth/login")
                .header("host", host)
                .header("origin", origin)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"username": username, "password": password}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let cookie = response.headers()["set-cookie"].to_str().unwrap();
    assert!(cookie.contains("HttpOnly") && cookie.contains("SameSite=Strict"));
    assert_eq!(cookie.contains("; Secure"), origin.starts_with("https://"));
    cookie.split(';').next().unwrap().to_owned()
}

#[tokio::test]
async fn remote_dashboard_requires_its_own_login_and_a_same_origin_for_writes() {
    let dir = TestDir::new();
    let app = app(&dir);
    let password = "separate-dashboard-password";
    let router = public_router(app.clone()).merge(remote_dashboard_router(app, password));
    let host = "inferic.example.test";
    let login =
        dashboard_cookie(&router, "https://inferic.example.test", "inferic", password).await;
    let get = |host: &str, cookie: &str| {
        Request::get("/api/status")
            .header("host", host)
            .header("cookie", cookie)
            .body(Body::empty())
            .unwrap()
    };
    let response = router
        .clone()
        .oneshot(
            Request::get("/api/status")
                .header("host", host)
                .header("authorization", format!("Bearer {TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(!response.headers().contains_key("www-authenticate"));
    let response = router.clone().oneshot(get(host, &login)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    let response = router
        .clone()
        .oneshot(get("another.example.test", &login))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    for (origin, expected) in [
        (None, StatusCode::FORBIDDEN),
        (Some("https://another.example.test"), StatusCode::FORBIDDEN),
        (Some("https://inferic.example.test"), StatusCode::NO_CONTENT),
    ] {
        let mut request = Request::post("/api/worker/settings")
            .header("host", host)
            .header("cookie", &login)
            .header("content-type", "application/json");
        if let Some(origin) = origin {
            request = request.header("origin", origin);
        }
        let response = router
            .clone()
            .oneshot(request.body(Body::from(r#"{"idle_seconds":120}"#)).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    let models = Request::get("/v1/models")
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        router.oneshot(models).await.unwrap().status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn dashboard_invites_scope_keys_and_disabling_revokes_access() {
    use crate::{admin::dashboard_router, dashboard_auth::Auth};
    let dir = TestDir::new();
    let app = app(&dir);
    let password = "separate-dashboard-password";
    let origin = "http://127.0.0.1:8781";
    let host = "127.0.0.1:8781";
    let router = public_router(app.clone()).merge(dashboard_router(
        app.clone(),
        Auth::new(password.to_owned(), None),
        false,
    ));
    async fn call(
        router: &axum::Router,
        origin: &str,
        path: &str,
        cookie: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value, Option<String>) {
        let mut request = Request::builder()
            .uri(path)
            .header("host", origin.split_once("://").unwrap().1);
        if let Some(cookie) = cookie {
            request = request.header("cookie", cookie);
        }
        let body = if let Some(payload) = body {
            request = request
                .method("POST")
                .header("origin", origin)
                .header("content-type", "application/json");
            Body::from(payload.to_string())
        } else {
            Body::empty()
        };
        let response = router
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let cookie = response.headers().get("set-cookie").map(|cookie| {
            cookie
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_owned()
        });
        let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            cookie,
        )
    }

    assert_eq!(
        call(&router, origin, "/api/status", None, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let admin = dashboard_cookie(&router, origin, "inferic", password).await;
    let signup = |username: &str, token: &str| json!({"username": username, "password": "my-long-passphrase", "token": token});
    let mut users = Vec::new();
    for username in ["alice", "bob"] {
        let (status, invite, _) = call(
            &router,
            origin,
            "/api/invites",
            Some(&admin),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED);
        let url = invite["url"].as_str().unwrap();
        let token = url
            .strip_prefix(&format!("{origin}/signup#invite="))
            .unwrap();
        let (status, account, cookie) = call(
            &router,
            origin,
            "/api/auth/signup",
            None,
            Some(signup(username, token)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(account["username"], username);
        assert_eq!(account["role"], "user");
        assert_eq!(
            call(
                &router,
                origin,
                "/api/auth/signup",
                None,
                Some(signup("other", token))
            )
            .await
            .0,
            StatusCode::GONE
        );
        users.push(cookie.unwrap());
    }

    for path in [
        "/api/status",
        "/api/metrics",
        "/api/workers",
        "/api/workers/history",
        "/api/benchmarks",
        "/api/worker/placement",
        "/api/users",
    ] {
        assert_eq!(
            call(&router, origin, path, Some(&users[0]), None).await.0,
            StatusCode::FORBIDDEN,
            "{path}"
        );
    }
    let (_, first_key, _) = call(
        &router,
        origin,
        "/api/keys",
        Some(&users[0]),
        Some(json!({"name":"Alice's key"})),
    )
    .await;
    let key_id = first_key["id"].as_str().unwrap();
    let key = first_key["key"].as_str().unwrap();
    let (_, bob_keys, _) = call(&router, origin, "/api/keys", Some(&users[1]), None).await;
    assert_eq!(bob_keys, json!([]));
    let (_, admin_keys, _) = call(&router, origin, "/api/keys", Some(&admin), None).await;
    assert!(
        admin_keys
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == key_id && entry["owner"] == "alice")
    );
    assert_eq!(
        call(
            &router,
            origin,
            &format!("/api/keys/{key_id}"),
            Some(&users[1]),
            Some(json!({"name":"Other"}))
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(
            &router,
            origin,
            &format!("/api/keys/{key_id}/revoke"),
            Some(&users[1]),
            Some(json!({}))
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );
    assert!(app.store.authenticate_api_key(key).unwrap().is_some());
    let (status, quick, _) = call(
        &router,
        origin,
        "/api/keys/codex",
        Some(&users[0]),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, alice_keys, _) = call(&router, origin, "/api/keys", Some(&users[0]), None).await;
    assert_eq!(status, StatusCode::OK);
    let list = alice_keys.as_array().unwrap();
    let regular = list.iter().find(|row| row["id"] == key_id).unwrap();
    assert_eq!(regular["revoke_on_inactive"], false);
    let quick_row = list.iter().find(|row| row["id"] == quick["id"]).unwrap();
    assert_eq!(quick_row["owner"], "alice");
    assert_eq!(quick_row["kind"], "codex");
    assert_eq!(quick_row["revoke_on_inactive"], true);
    assert!(quick_row.get("key").is_none());
    assert_eq!(
        call(&router, origin, "/api/keys/codex", None, Some(json!({})))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    let (status, scoped, _) = call(&router, origin, "/api/keys", Some(&users[1]), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(scoped, json!([]));
    let (status, opt_in, _) = call(
        &router,
        origin,
        "/api/keys",
        Some(&users[1]),
        Some(json!({"name":"Short-lived","revoke_on_inactive":true})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, bob_keys, _) = call(&router, origin, "/api/keys", Some(&users[1]), None).await;
    assert_eq!(bob_keys[0]["id"], opt_in["id"]);
    assert_eq!(bob_keys[0]["revoke_on_inactive"], true);

    let batch = "/api/keys/revoke-batch";
    for inaccessible in [opt_in["id"].clone(), json!(Uuid::new_v4())] {
        assert_eq!(
            call(
                &router,
                origin,
                batch,
                Some(&users[0]),
                Some(json!({"ids":[quick["id"], inaccessible]}))
            )
            .await
            .0,
            StatusCode::NOT_FOUND
        );
        assert!(
            app.store
                .authenticate_api_key(quick["key"].as_str().unwrap())
                .unwrap()
                .is_some()
        );
    }
    assert_eq!(
        call(
            &router,
            origin,
            batch,
            Some(&users[0]),
            Some(json!({"ids":[]}))
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    let response = router
        .clone()
        .oneshot(
            Request::post(batch)
                .header("host", host)
                .header("cookie", &users[0])
                .header("origin", "https://other.example.test")
                .header("content-type", "application/json")
                .body(Body::from(json!({"ids":[quick["id"]]}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    for _ in 0..2 {
        assert_eq!(
            call(
                &router,
                origin,
                batch,
                Some(&users[0]),
                Some(json!({"ids":[quick["id"]]}))
            )
            .await
            .0,
            StatusCode::NO_CONTENT
        );
    }
    assert_eq!(
        call(
            &router,
            origin,
            batch,
            Some(&admin),
            Some(json!({"ids":[quick["id"], opt_in["id"]]}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    for key in [&quick, &opt_in] {
        assert!(
            app.store
                .authenticate_api_key(key["key"].as_str().unwrap())
                .unwrap()
                .is_none()
        );
    }

    let alice_request = Uuid::new_v4();
    assert!(
        app.store
            .admit_request(alice_request, key_id, None)
            .unwrap()
    );
    assert!(
        app.store
            .revoke_api_key(Uuid::parse_str(key_id).unwrap(), Some("alice"))
            .unwrap()
    );
    let bob_key = app
        .store
        .create_api_key("Bob's key", None, false, Some("bob"))
        .unwrap()
        .unwrap();
    let bob_request = Uuid::new_v4();
    assert!(
        app.store
            .admit_request(bob_request, &bob_key.id.to_string(), None)
            .unwrap()
    );
    let unowned_request = Uuid::new_v4();
    app.store.begin(unowned_request).unwrap();
    for (cookie, id, key_name) in [
        (&users[0], alice_request, "Alice's key"),
        (&users[1], bob_request, "Bob's key"),
    ] {
        let (status, page, _) = call(
            &router,
            origin,
            "/api/requests?page=1&snapshot=9999",
            Some(cookie),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(page["total"], 1);
        assert_eq!(page["requests"][0]["id"], id.to_string());
        assert_eq!(page["requests"][0]["api_key_name"], key_name);
        assert_eq!(page["requests"].as_array().unwrap().len(), 1);
    }
    let other_key_filter = format!("/api/requests?key={}", bob_key.id);
    let (status, page, _) = call(&router, origin, &other_key_filter, Some(&users[0]), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["total"], 0);
    let worker_filter = format!("/api/requests?worker={}", Uuid::new_v4());
    assert_eq!(
        call(&router, origin, &worker_filter, Some(&users[0]), None)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    app.store.end(alice_request, "Completed", 1).unwrap();
    app.store.end(bob_request, "Completed", 1).unwrap();
    let (status, costs, _) = call(&router, origin, "/api/costs", Some(&users[0]), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(costs["inference"]["completed"], 1);
    assert!(costs["rates"].is_null());
    assert_eq!(costs["keys"].as_object().unwrap().len(), 1);
    assert!(costs["keys"][bob_key.id.to_string()].is_null());
    assert_eq!(costs["turns"][alice_request.to_string()]["completed"], 1);
    assert_eq!(
        call(
            &router,
            origin,
            "/api/costs/rates",
            Some(&users[0]),
            Some(json!({}))
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let timeline_path = format!("/api/requests/{alice_request}/timeline");
    let (status, timeline, _) = call(&router, origin, &timeline_path, Some(&users[0]), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(timeline["entries"][0]["kind"], "admitted");
    assert_eq!(
        call(&router, origin, &timeline_path, Some(&users[1]), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let lookup = format!(
        "/api/requests?response_id={}",
        store::timelines::response_id(alice_request)
    );
    assert_eq!(
        call(&router, origin, &lookup, Some(&users[0]), None)
            .await
            .1["total"],
        1
    );
    assert_eq!(
        call(&router, origin, &lookup, Some(&users[1]), None)
            .await
            .1["total"],
        0
    );
    let (_, page, _) = call(&router, origin, "/api/requests", Some(&admin), None).await;
    assert_eq!(page["total"], 3);
    assert_eq!(
        call(&router, origin, "/api/requests", None, None).await.0,
        StatusCode::UNAUTHORIZED
    );

    let alice_active = app
        .store
        .create_api_key("Active", None, false, Some("alice"))
        .unwrap()
        .unwrap();

    let cross_origin = Request::post("/api/keys")
        .header("host", host)
        .header("origin", "http://localhost:8781")
        .header("cookie", &users[0])
        .header("content-type", "application/json")
        .body(Body::from(r#"{"name":"Cross-origin"}"#))
        .unwrap();
    assert_eq!(
        router.clone().oneshot(cross_origin).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    let second_login = dashboard_cookie(&router, origin, "Alice", "my-long-passphrase").await;
    assert_eq!(
        call(
            &router,
            origin,
            "/api/auth/logout",
            Some(&second_login),
            Some(json!({}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(
            &router,
            origin,
            "/api/auth/session",
            Some(&second_login),
            None
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(
            &router,
            origin,
            "/api/users/alice/disable",
            Some(&admin),
            Some(json!({}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        call(&router, origin, "/api/auth/session", Some(&users[0]), None)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
    assert!(
        app.store
            .authenticate_api_key(&alice_active.key)
            .unwrap()
            .is_none()
    );
    assert!(app.store.authenticate_api_key(TOKEN).unwrap().is_some());

    let expired = "A".repeat(43);
    let expired_digest = <sha2::Sha256 as sha2::Digest>::digest(expired.as_bytes());
    app.store
        .create_invite(
            &expired_digest,
            &Uuid::new_v4().to_string(),
            store::now() as i64,
        )
        .unwrap();
    assert_eq!(
        call(
            &router,
            origin,
            "/api/auth/signup",
            None,
            Some(signup("expired", &expired))
        )
        .await
        .0,
        StatusCode::GONE
    );

    let (_, invite, _) = call(
        &router,
        origin,
        "/api/invites",
        Some(&admin),
        Some(json!({})),
    )
    .await;
    let (_, entries, _) = call(&router, origin, "/api/users", Some(&admin), None).await;
    let pending = entries["invites"]
        .as_array()
        .unwrap()
        .iter()
        .find(|invite| {
            invite["redeemed_by"].is_null() && invite["expires_at"].as_u64().unwrap() > store::now()
        })
        .unwrap();
    assert_eq!(
        call(
            &router,
            origin,
            &format!("/api/invites/{}/revoke", pending["id"].as_str().unwrap()),
            Some(&admin),
            Some(json!({}))
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let revoked = invite["url"]
        .as_str()
        .unwrap()
        .split_once("#invite=")
        .unwrap()
        .1;
    assert_eq!(
        call(
            &router,
            origin,
            "/api/auth/signup",
            None,
            Some(signup("revoked", revoked))
        )
        .await
        .0,
        StatusCode::GONE
    );
}

#[tokio::test(start_paused = true)]
async fn dashboard_session_expires() {
    use crate::{admin::dashboard_router, dashboard_auth::Auth};
    let dir = TestDir::new();
    let password = "separate-dashboard-password";
    let router = dashboard_router(app(&dir), Auth::new(password.to_owned(), None), false);
    let cookie = dashboard_cookie(&router, "http://localhost:8781", "inferic", password).await;
    let request = || {
        Request::get("/api/auth/session")
            .header("host", "localhost:8781")
            .header("cookie", &cookie)
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        router.clone().oneshot(request()).await.unwrap().status(),
        StatusCode::OK
    );
    tokio::time::advance(Duration::from_secs(86_400)).await;
    assert_eq!(
        router.oneshot(request()).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn api_keys_require_dashboard_access_and_only_return_secret_at_creation() {
    let dir = TestDir::new();
    let app = app(&dir);
    let router = public_router(app.clone()).merge(crate::admin::remote_dashboard_router(
        app.clone(),
        "dashboard-test-password",
    ));
    let login = dashboard_cookie(
        &router,
        "https://inferic.example.test",
        "inferic",
        "dashboard-test-password",
    )
    .await;
    let host = "inferic.example.test";
    let send = |path: &str, auth: Option<&str>, origin: &str, body: Value| {
        let mut request = Request::post(path)
            .header("host", host)
            .header("origin", origin)
            .header("content-type", "application/json");
        if let Some(auth) = auth {
            request = request.header("cookie", auth);
        }
        request.body(Body::from(body.to_string())).unwrap()
    };
    let same_origin = "https://inferic.example.test";
    let settings = json!({"name":"Shared client", "expires_at":store::now()+3600});
    for (auth, origin, expected) in [
        (None, same_origin, StatusCode::UNAUTHORIZED),
        (
            Some(login.as_str()),
            "https://another.example.test",
            StatusCode::FORBIDDEN,
        ),
    ] {
        assert_eq!(
            router
                .clone()
                .oneshot(send("/api/keys", auth, origin, settings.clone()))
                .await
                .unwrap()
                .status(),
            expected
        );
    }
    let response = router
        .clone()
        .oneshot(send("/api/keys", Some(&login), same_origin, settings))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    let created: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
    let key = created["key"].as_str().unwrap();
    let id = created["id"].as_str().unwrap();
    let models = || {
        Request::get("/v1/models")
            .header("authorization", format!("Bearer {key}"))
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        router.clone().oneshot(models()).await.unwrap().status(),
        StatusCode::OK
    );
    let (worker, mut commands) = worker(&app);
    let mut inference = request();
    inference
        .headers_mut()
        .insert("authorization", format!("Bearer {key}").parse().unwrap());
    let response = router.clone().oneshot(inference).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let Command::Infer { id: request_id, .. } = receive(&mut commands).await else {
        panic!("expected a request admitted with the generated key");
    };
    frame(
        &worker,
        request_id,
        0,
        Some(chunk(vec![1, 2], "Hi")),
        vec![text_delta("Hi")],
    )
    .await;
    frame(
        &worker,
        request_id,
        1,
        None,
        vec![json!({"type":"response.completed","response":{"id":"worker","output":[]}})],
    )
    .await;
    to_bytes(response.into_body(), 8192).await.unwrap();
    let list = || {
        Request::get("/api/keys")
            .header("host", host)
            .header("cookie", &login)
            .body(Body::empty())
            .unwrap()
    };
    let response = router.clone().oneshot(list()).await.unwrap();
    let body = to_bytes(response.into_body(), 8192).await.unwrap();
    assert!(!String::from_utf8_lossy(&body).contains(key));
    assert_eq!(
        router
            .clone()
            .oneshot(send(
                &format!("/api/keys/{id}"),
                Some(&login),
                same_origin,
                json!({"name":"Renamed","expires_at":null})
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        router
            .clone()
            .oneshot(send(
                &format!("/api/keys/{id}/revoke"),
                Some(&login),
                same_origin,
                json!({})
            ))
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        router.clone().oneshot(models()).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let response = router.oneshot(list()).await.unwrap();
    let rows: Vec<Value> =
        serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
    let row = rows.iter().find(|row| row["id"] == id).unwrap();
    assert_eq!(row["name"], "Renamed");
    assert_eq!(row["requests"], 1);
    assert_eq!(row["completed"], 1);
    assert_eq!(row["output_tokens"], 2);
    assert_eq!(row["status"], "revoked");
}

#[test]
fn expiry_and_revocation_are_enforced_at_admission_and_usage_survives_history() {
    let dir = TestDir::new();
    let path = dir.0.join("keys.sqlite");
    let store = store::Store::open(&path).unwrap();
    let expired = store
        .seed_api_key(TOKEN, Some(store::now() as i64))
        .unwrap();
    assert!(store.authenticate_api_key(TOKEN).unwrap().is_none());
    assert!(
        !store
            .admit_request(Uuid::new_v4(), &expired.to_string(), None)
            .unwrap()
    );
    let generated = store
        .create_api_key("Tracked", None, false, None)
        .unwrap()
        .unwrap();
    let id = store.authenticate_api_key(&generated.key).unwrap().unwrap();
    let request = Uuid::new_v4();
    assert!(store.admit_request(request, &id, None).unwrap());
    assert!(store.revoke_api_key(generated.id, None).unwrap());
    assert!(!store.admit_request(Uuid::new_v4(), &id, None).unwrap());
    store.end(request, "Completed", 123).unwrap();
    store.end(request, "Failed", 1000).unwrap();
    drop(store);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute("DELETE FROM request_timings", []).unwrap();
    let secret_found: i64 = db
        .query_row(
            "SELECT count(*) FROM api_keys WHERE digest=CAST(? AS BLOB)",
            [&generated.key],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(secret_found, 0);
    let store = store::Store::open(&path).unwrap();
    let rows = serde_json::to_value(store.api_keys(None).unwrap()).unwrap();
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap();
    assert_eq!(row["requests"], 1);
    assert_eq!(row["completed"], 1);
    assert_eq!(row["failed"], 0);
    assert_eq!(row["output_tokens"], 123);
    assert!(row["last_used_at"].as_i64().is_some());
}

#[test]
fn idle_timeout_migrates_legacy_default_only_once() {
    for (saved, migrated) in [(300_u64, 900_u64), (420, 420)] {
        let dir = TestDir::new();
        let path = dir.0.join("legacy.sqlite");
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)")
            .unwrap();
        db.execute(
            "INSERT INTO settings VALUES ('idle_secs',?)",
            [saved.to_string()],
        )
        .unwrap();
        drop(db);
        let store = store::Store::open(&path).unwrap();
        assert_eq!(store.get::<u64>("idle_secs").unwrap(), Some(migrated));
        store.put("idle_secs", &300).unwrap();
        drop(store);
        assert_eq!(
            store::Store::open(&path)
                .unwrap()
                .get::<u64>("idle_secs")
                .unwrap(),
            Some(300)
        );
    }
}

#[tokio::test]
async fn request_pages_support_variable_sizes_and_keep_snapshot_stable() {
    let dir = TestDir::new();
    let app = app(&dir);
    let mut sorted = Vec::new();
    for _ in 0..42 {
        let id = Uuid::new_v4();
        app.store.begin(id).unwrap();
        sorted.push(id.to_string());
    }
    let read = |page: &str| {
        Request::get(format!("/api/requests?page={page}"))
            .header("host", "127.0.0.1:8781")
            .body(Body::empty())
            .unwrap()
    };
    let router = admin_router(app.clone());
    let response = router.clone().oneshot(read("1")).await.unwrap();
    let first: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 16384).await.unwrap()).unwrap();
    assert_eq!(first["total"], 42);
    assert_eq!(first["requests"].as_array().unwrap().len(), 10);
    assert_eq!(first["requests"][9]["id"], sorted[32]);
    app.store.begin(Uuid::new_v4()).unwrap();
    let response = router
        .clone()
        .oneshot(read(&format!("2&snapshot={}", first["snapshot"])))
        .await
        .unwrap();
    let second: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 16384).await.unwrap()).unwrap();
    assert_eq!(second["total"], 42);
    assert_eq!(second["requests"].as_array().unwrap().len(), 10);
    assert_eq!(second["requests"][0]["id"], sorted[31]);

    let response = router
        .clone()
        .oneshot(read(&format!("5&snapshot={}", first["snapshot"])))
        .await
        .unwrap();
    let last: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 16384).await.unwrap()).unwrap();
    assert_eq!(last["requests"].as_array().unwrap().len(), 2);
    assert_eq!(last["requests"][1]["id"], sorted[0]);

    for (page, size, len, first_id) in [(1, 25, 25, 41), (2, 25, 17, 16), (1, 50, 42, 41)] {
        let response = router
            .clone()
            .oneshot(read(&format!(
                "{page}&page_size={size}&snapshot={}",
                first["snapshot"]
            )))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let result: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 16384).await.unwrap()).unwrap();
        assert_eq!(result["total"], 42);
        assert_eq!(result["requests"].as_array().unwrap().len(), len);
        assert_eq!(result["requests"][0]["id"], sorted[first_id]);
    }
    for invalid in [0, 101] {
        let response = router
            .clone()
            .oneshot(read(&format!("1&page_size={invalid}")))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
}

#[tokio::test]
async fn models_does_not_launch_and_admin_is_loopback_only() {
    let dir = TestDir::new();
    let app = app(&dir);
    let router = public_router(app.clone());
    let models = |key: &str| {
        Request::get("/v1/models")
            .header("authorization", format!("Bearer {key}"))
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        router
            .clone()
            .oneshot(models("bad"))
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        router
            .clone()
            .oneshot(models(TOKEN))
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(app.demand.load(Ordering::Acquire), 0);
    let admin = |host| {
        Request::get("/api/status")
            .header("host", host)
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        router
            .oneshot(admin("127.0.0.1:8781"))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let password = "separate-dashboard-password";
    let router = crate::admin::dashboard_router(
        app,
        crate::dashboard_auth::Auth::new(password.to_owned(), None),
        false,
    );
    assert_eq!(
        router
            .clone()
            .oneshot(admin("external.invalid"))
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        router
            .oneshot(admin("127.0.0.1:8781"))
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn draining_rejection_waits_for_replacement_without_failing_the_slot() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (first, mut commands) = worker(&app);
    let (reports, mut events) = mpsc::unbounded_channel();
    *app.slot.lock().unwrap() = Some(Slot {
        record: SlotRecord {
            id: first.id,
            project: "fixture".into(),
            staging: false,
        },
        token: "fixture".into(),
        reports: SlotReports(reports),
        connected: true,
        stop_requested: false,
        generation: 0,
        control: None,
    });
    let response = public_router(app.clone()).oneshot(request()).await.unwrap();
    let Command::Infer { id, .. } = receive(&mut commands).await else {
        panic!("expected existing worker assignment");
    };
    first.stop_accepting();
    let (sender, mut frames) = mpsc::unbounded_channel();
    assert!(!first.register(Uuid::new_v4(), sender));
    assert!(frames.recv().await.is_none());
    deliver(&first, id, WorkerEvent::Draining).await;
    let (_second, mut replacement) = worker(&app);
    assert!(
        matches!(receive(&mut replacement).await, Command::Infer { id: resumed, .. } if resumed == id)
    );
    assert!(matches!(
        events.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert_eq!(first.disconnect(), (0, true));
    let (sender, _) = mpsc::unbounded_channel();
    assert!(!first.register(Uuid::new_v4(), sender));
    drop(response);
}

#[tokio::test]
async fn live_stream_keeps_tool_identity_and_resumes_from_gateway_memory() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (first, mut first_commands) = worker(&app);
    let response = public_router(app.clone()).oneshot(request()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let response_id = response.headers()["inferic-response-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let mut body = response.into_body().into_data_stream();
    let Command::Infer { id, tail, .. } = receive(&mut first_commands).await else {
        panic!("expected inference");
    };
    assert!(tail.is_empty());
    frame(&first, id, 0, Some(chunk(vec![22, 43], "{\"choice\":")), vec![
        json!({"type":"response.created","response":{"id":"first-upstream-response","created_at":42}}),
        json!({"type":"response.output_item.added","output_index":0,"item":{"type":"function_call","id":"first-tool","call_id":"original","name":"choose","arguments":""}}),
        json!({"type":"response.function_call_arguments.delta","output_index":0,"item_id":"first-tool","delta":"{\"choice\":"}),
    ]).await;
    let mut visible = Vec::new();
    while visible.len() < 3 {
        visible.extend(sse_data(&body.next().await.unwrap().unwrap()));
    }
    tokio::time::sleep(Duration::from_millis(5)).await;
    first.disconnect();
    let (second, mut second_commands) = worker(&app);
    let Command::Infer {
        id: resumed, tail, ..
    } = receive(&mut second_commands).await
    else {
        panic!("expected replacement inference");
    };
    assert_eq!(resumed, id);
    assert_eq!(tail[0].frame.chunk.as_ref().unwrap().tokens, vec![22, 43]);
    assert_eq!(tail[0].frame.chunk.as_ref().unwrap().text, "{\"choice\":");

    let item = json!({"type":"function_call","id":"new-tool","call_id":"new-call","name":"choose","arguments":"{\"choice\":true}"});
    frame(&second, id, 1, Some(chunk(vec![5], "true}")), vec![
        json!({"type":"response.created","response":{"id":"new-upstream-response","created_at":45}}),
        json!({"type":"response.function_call_arguments.delta","output_index":0,"item_id":"new-tool","delta":"true}"}),
    ]).await;
    frame(&second, id, 2, None, vec![
        json!({"type":"response.output_item.done","output_index":0,"item":item}),
        json!({"type":"response.completed","response":{"id":"new-upstream-response","output":[item]}}),
    ]).await;
    while let Some(event) = body.next().await {
        visible.extend(sse_data(&event.unwrap()));
    }
    assert!(matches!(
        receive(&mut second_commands).await,
        Command::Consumed { .. }
    ));
    assert!(
        matches!(receive(&mut second_commands).await, Command::Completed { id: completed } if completed == id)
    );
    assert!(!app.checkpoint_keys.lock().unwrap().contains_key(&id));
    assert_eq!(visible.len(), 6);
    assert_eq!(visible[1]["item"]["id"], visible[3]["item_id"]);
    assert_eq!(visible[1]["item"]["call_id"], visible[4]["item"]["call_id"]);
    assert_eq!(
        visible[1]["item"]["call_id"],
        visible[5]["response"]["output"][0]["call_id"]
    );
    assert_eq!(visible[0]["response"]["id"], visible[5]["response"]["id"]);
    assert_eq!(visible[5]["response"]["id"], response_id);
    assert_eq!(visible[5]["response"]["created_at"], 42);
    let timeline =
        serde_json::to_value(app.store.request_timeline(id, None).unwrap().unwrap()).unwrap();
    let entries = timeline["entries"].as_array().unwrap();
    let attempts = entries
        .iter()
        .filter(|e| e["kind"] == "dispatched" || e["kind"] == "replaced")
        .collect::<Vec<_>>();
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0]["worker"], first.id.to_string());
    assert_eq!(attempts[0]["attempt"], 1);
    assert_eq!(attempts[1]["worker"], second.id.to_string());
    assert_eq!(attempts[1]["attempt"], 2);
    assert_eq!(entries[0]["kind"], "intake");
    assert_eq!(entries[1]["kind"], "body_read");
    assert_eq!(entries[2]["kind"], "admitted");
    assert_eq!(entries.last().unwrap()["code"], "completed");
    assert!(!timeline.to_string().contains("first-upstream-response"));
    assert_eq!(visible[5]["sequence_number"], 5);
    assert_eq!(app.demand.load(Ordering::Acquire), 0);
    let rows = serde_json::to_value(app.store.timings(1, None, None).unwrap()).unwrap();
    let row = &rows["requests"][0];
    let timing = &row["timing"];
    assert!(
        timing["first_model_token_ms"].as_u64().unwrap()
            < timing["first_useful_output_ms"].as_u64().unwrap()
    );
    assert_eq!(row["first_output_ms"], timing["first_useful_output_ms"]);
    assert_eq!(row["recoveries"], 1);
    assert_eq!(timing["output_tokens"], 3);
    assert!(
        timing["terminal_ms"].as_u64().unwrap()
            >= timing["first_useful_output_ms"].as_u64().unwrap()
    );
}

#[tokio::test]
async fn replacement_gets_the_request_and_full_token_prefix() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (first, mut commands) = worker(&app);
    let response = public_router(app.clone()).oneshot(request()).await.unwrap();
    let mut stream = response.into_body().into_data_stream();
    let Command::Infer {
        id,
        request: Some(original),
        ..
    } = receive(&mut commands).await
    else {
        panic!("expected inference");
    };
    for (ordinal, text) in ["one", "two"].into_iter().enumerate() {
        frame(
            &first,
            id,
            ordinal as u64,
            Some(chunk(vec![ordinal as u32 + 1], text)),
            vec![text_delta(text)],
        )
        .await;
        assert!(
            matches!(receive(&mut commands).await, Command::Consumed { end, .. } if end == ordinal as u64 + 1)
        );
    }
    let mut visible = Vec::new();
    while visible.len() < 2 {
        visible.extend(sse_data(&stream.next().await.unwrap().unwrap()));
    }
    first.disconnect();
    let (_replacement, mut commands) = worker(&app);
    let Command::Infer {
        request: Some(resumed),
        tail,
        ..
    } = receive(&mut commands).await
    else {
        panic!("expected resume");
    };
    assert_eq!(resumed, original);
    assert_eq!(tail.len(), 2);
    for (ordinal, pending) in tail.iter().enumerate() {
        assert!(pending.frame.events.is_empty());
        assert_eq!(
            pending.frame.chunk.as_ref().unwrap().tokens,
            vec![ordinal as u32 + 1]
        );
    }
}

#[tokio::test]
async fn large_replay_prefix_waits_for_receipt_and_retries_from_the_start() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (first, mut commands) = worker(&app);
    let response = public_router(app.clone()).oneshot(request()).await.unwrap();
    let mut body = response.into_body().into_data_stream();
    let Command::Infer { id, .. } = receive(&mut commands).await else {
        panic!("expected inference");
    };
    let large_text = "fixture ".repeat(inferic_protocol::REPLAY_SEGMENT_TARGET / 8);
    frame(
        &first,
        id,
        0,
        Some(chunk(vec![1], &large_text)),
        vec![text_delta("first")],
    )
    .await;
    assert!(matches!(
        receive(&mut commands).await,
        Command::Consumed { end: 1, .. }
    ));
    frame(
        &first,
        id,
        1,
        Some(chunk(vec![2], "small tail")),
        vec![text_delta("second")],
    )
    .await;
    assert!(matches!(
        receive(&mut commands).await,
        Command::Consumed { end: 2, .. }
    ));
    first.disconnect();

    for number in [2, 3] {
        let (replacement, mut commands) = worker(&app);
        let Command::ReplayPrefix {
            id: replay_id,
            attempt,
            first,
            chunks,
        } = receive(&mut commands).await
        else {
            panic!("expected a separate transfer for the large frame");
        };
        assert_eq!((replay_id, attempt, first), (id, number, 0));
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].frame.chunk.as_ref().unwrap().text, large_text);
        assert!(
            commands.try_recv().is_err(),
            "wait for the worker to accept the prefix"
        );
        if number == 2 {
            replacement.disconnect();
            continue;
        }
        deliver(&replacement, id, WorkerEvent::ReplayAccepted(1)).await;
        let Command::Infer {
            id: dispatched,
            prefix_frames,
            tail,
            ..
        } = receive(&mut commands).await
        else {
            panic!("expected final inference command");
        };
        assert_eq!((dispatched, prefix_frames, tail.len()), (id, 1, 1));
        assert_eq!(tail[0].frame.chunk.as_ref().unwrap().tokens, vec![2]);
        frame(
            &replacement,
            id,
            2,
            None,
            vec![json!({"type":"response.completed","response":{"id":"fixture","output":[]}})],
        )
        .await;
    }
    let mut deltas = Vec::new();
    while let Some(event) = body.next().await {
        deltas.extend(
            sse_data(&event.unwrap())
                .into_iter()
                .filter_map(|event| event["delta"].as_str().map(str::to_owned)),
        );
    }
    assert_eq!(deltas, ["first", "second"]);
    assert_eq!(app.replay_budget.sample().0, 0);
}

#[tokio::test]
async fn replay_memory_admission_and_overflow_do_not_stop_the_live_stream() {
    for worker_survives in [true, false] {
        let dir = TestDir::new();
        let app = app(&dir);
        let (active, mut commands) = worker(&app);
        let router = public_router(app.clone());
        let reply = router.clone().oneshot(request()).await.unwrap();
        let mut body = reply.into_body().into_data_stream();
        let Command::Infer { id, .. } = receive(&mut commands).await else {
            panic!("expected inference");
        };
        let (used, _, _) = app.replay_budget.sample();
        app.replay_budget.resize(used);
        let rejected = router.oneshot(request()).await.unwrap();
        assert_eq!(rejected.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(rejected.headers()["retry-after"], "1");

        frame(
            &active,
            id,
            0,
            Some(chunk(vec![1], "visible")),
            vec![text_delta("visible")],
        )
        .await;
        assert!(matches!(
            receive(&mut commands).await,
            Command::Consumed { end: 1, .. }
        ));
        assert_eq!(app.replay_budget.sample(), (0, used, 1));

        if worker_survives {
            frame(
                &active,
                id,
                1,
                None,
                vec![json!({"type":"response.completed","response":{"id":"fixture","output":[]}})],
            )
            .await;
        } else {
            active.disconnect();
        }
        let mut events = Vec::new();
        while let Some(event) = body.next().await {
            events.extend(sse_data(&event.unwrap()));
        }
        assert_eq!(events[0]["delta"], "visible");
        assert_eq!(
            events[1]["type"],
            if worker_survives {
                "response.completed"
            } else {
                "response.failed"
            }
        );
        let timeline =
            serde_json::to_value(app.store.request_timeline(id, None).unwrap().unwrap()).unwrap();
        assert!(
            timeline["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["kind"] == "replay_memory_exhausted")
        );
    }
}

#[tokio::test]
async fn automatic_capacity_limits_the_cold_queue_and_rechecks_after_worker_replacement() {
    let dir = TestDir::new();
    let app = app(&dir);
    app.set_ready(None);
    let public = public_router(app.clone());
    let mut admitted = Vec::new();
    for _ in 0..7 {
        let response = public.clone().oneshot(request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        admitted.push(response);
    }
    assert_eq!(
        public.clone().oneshot(request()).await.unwrap().status(),
        StatusCode::TOO_MANY_REQUESTS
    );

    let make_worker = |tokens| {
        let (send, commands) = mpsc::unbounded_channel();
        let worker = Arc::new(Worker::new(Uuid::new_v4(), send));
        worker.set_engine_capacity(Some(inferic_protocol::EngineCapacity {
            kv_capacity_tokens: Some(tokens),
            max_num_seqs: 16,
        }));
        (worker, commands)
    };
    let (old, mut commands) = make_worker(512_000);
    app.set_ready(Some(old.clone()));
    let mut dispatched = Vec::new();
    for _ in 0..2 {
        let Command::Infer { id, .. } = receive(&mut commands).await else {
            panic!("expected inference on the first worker");
        };
        dispatched.push(id);
    }
    let (replacement, mut replacements) = make_worker(256_000);
    old.stop_accepting();
    app.set_ready(Some(replacement));
    assert_eq!(app.demand.load(Ordering::Acquire), 7);
    assert_eq!(
        public.oneshot(request()).await.unwrap().status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    for (index, id) in dispatched.into_iter().enumerate() {
        frame(
            &old,
            id,
            0,
            None,
            vec![json!({"type":"response.completed","response":{"id":"fixture","output":[]}})],
        )
        .await;
        if index == 0 {
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(20), replacements.recv())
                    .await
                    .is_err()
            );
        }
    }
    assert!(matches!(
        receive(&mut replacements).await,
        Command::Infer { .. }
    ));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), replacements.recv())
            .await
            .is_err()
    );
    drop(admitted);
}

#[tokio::test]
async fn pause_rejects_new_requests_and_allows_queued_requests_to_run() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (worker, mut commands) = worker(&app);
    app.active.resize(1);
    let public = public_router(app.clone());
    let first = public.clone().oneshot(request()).await.unwrap();
    let Command::Infer { id: first_id, .. } = receive(&mut commands).await else {
        panic!("expected first inference");
    };
    let second = public.clone().oneshot(request()).await.unwrap();
    let pause = Request::post("/api/worker/pause")
        .header("host", "localhost")
        .header("content-type", "application/json")
        .body(Body::from(r#"{"paused":true}"#))
        .unwrap();
    assert_eq!(
        admin_router(app.clone())
            .oneshot(pause)
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        public.oneshot(request()).await.unwrap().status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(app.demand.load(Ordering::Acquire), 2);
    frame(
        &worker,
        first_id,
        0,
        None,
        vec![json!({"type":"response.completed","response":{"id":"fixture","output":[]}})],
    )
    .await;
    let body = to_bytes(first.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        sse_data(&body).last().unwrap()["type"],
        "response.completed"
    );
    assert_eq!(app.demand.load(Ordering::Acquire), 1);
    assert!(app.benchmark.lock().unwrap().idle_since.is_none());
    let second_id = loop {
        if let Command::Infer { id, .. } = receive(&mut commands).await {
            break id;
        }
    };
    assert_ne!(first_id, second_id);
    frame(
        &worker,
        second_id,
        0,
        None,
        vec![json!({"type":"response.completed","response":{"id":"fixture","output":[]}})],
    )
    .await;
    let body = to_bytes(second.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        sse_data(&body).last().unwrap()["type"],
        "response.completed"
    );
    assert_eq!(app.demand.load(Ordering::Acquire), 0);
    assert!(app.benchmark.lock().unwrap().idle_since.is_some());
}

#[tokio::test]
async fn spending_limit_fences_queued_and_new_requests_while_active_inference_finishes() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (worker, mut commands) = worker(&app);
    let record = SlotRecord {
        id: worker.id,
        project: "project-fixture".into(),
        staging: false,
    };
    let offer = inferic_provider::Offer {
        project_id: record.project.clone(),
        region: "eu-north1".into(),
        platform: "gpu-h100-sxm".into(),
        preset: "1gpu-16vcpu-200gb".into(),
        gpu: "NVIDIA H100".into(),
        count: 1,
        vram_gb_per_gpu: 80,
        gpu_hour_microusd: 3_600_000,
    };
    app.store
        .start_spot_worker(worker.id, &record, "fixture", &offer, None)
        .unwrap();
    app.store.worker_ready(worker.id, 0).unwrap();
    app.active.resize(1);
    let public = public_router(app.clone());
    let first = public.clone().oneshot(request()).await.unwrap();
    let Command::Infer { id, .. } = receive(&mut commands).await else {
        panic!("expected active inference");
    };
    let queued = public.clone().oneshot(request()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;

    let budget = Request::post("/api/budget")
        .header("content-type", "application/json")
        .body(Body::from(
            r#"{"daily_microusd":1,"monthly_microusd":null}"#,
        ))
        .unwrap();
    let saved = admin_router(app.clone()).oneshot(budget).await.unwrap();
    assert_eq!(saved.status(), StatusCode::OK);
    let blocked = public.oneshot(request()).await.unwrap();
    assert_eq!(blocked.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value =
        serde_json::from_slice(&to_bytes(blocked.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(body["error"]["code"], "inferic_spending_limit");
    let body = tokio::time::timeout(
        Duration::from_secs(2),
        to_bytes(queued.into_body(), usize::MAX),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        sse_data(&body).last().unwrap()["response"]["error"]["code"],
        "inferic_spending_limit"
    );
    assert_eq!(app.demand.load(Ordering::Acquire), 1);

    frame(
        &worker,
        id,
        0,
        None,
        vec![json!({"type":"response.completed","response":{"id":"fixture","output":[]}})],
    )
    .await;
    let body = to_bytes(first.into_body(), usize::MAX).await.unwrap();
    assert_eq!(
        sse_data(&body).last().unwrap()["type"],
        "response.completed"
    );
    assert_eq!(app.demand.load(Ordering::Acquire), 0);
    assert!(!app.needs_worker());
}

#[tokio::test]
async fn dropping_the_response_cancels_generation() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (_, mut commands) = worker(&app);
    let response = public_router(app.clone()).oneshot(request()).await.unwrap();
    let Command::Infer { id, .. } = receive(&mut commands).await else {
        panic!("expected inference");
    };
    drop(response);
    let Command::Cancel { id: cancelled } = receive(&mut commands).await else {
        panic!("expected cancellation");
    };
    assert_eq!(id, cancelled);
}

#[tokio::test(start_paused = true)]
async fn cold_stream_has_heartbeats_until_the_worker_startup_deadline() {
    let dir = TestDir::new();
    let app = app(&dir);
    let response = public_router(app).oneshot(request()).await.unwrap();
    let mut body = response.into_body().into_data_stream();
    let heartbeat = body.next().await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&heartbeat).contains(": inferic"));
    tokio::time::advance(Duration::from_secs(601)).await;
    let heartbeat = body.next().await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&heartbeat).contains(": inferic"));
    tokio::time::advance(Duration::from_secs(
        crate::runtime::WORKER_STARTUP_TIMEOUT_SECS,
    ))
    .await;
    let mut terminal = None;
    while let Some(frame) = body.next().await {
        if let Some(event) = sse_data(&frame.unwrap()).into_iter().next() {
            terminal = Some(event);
        }
    }
    let terminal = terminal.unwrap();
    assert_eq!(terminal["type"], "response.failed");
    assert_eq!(terminal["response"]["status"], "failed");
    assert_eq!(
        terminal["response"]["error"],
        json!({
            "code": "inferic_inference_failed",
            "message": "Nebius worker did not become ready before the startup deadline"
        })
    );
}

#[test]
fn previous_flash_next_manifest_requires_restaging() {
    let dir = TestDir::new();
    let app = app(&dir);
    let files = [
        "runtime.tar",
        "model/config.json",
        "model/layers-0.safetensors",
    ]
    .map(|path| {
        json!({
            "path": path, "sha256": "a".repeat(64), "bytes": 1,
        })
    });
    let mut manifest = json!({
        "release": "flash-next-v1", "revision": "e0ecba124b8dca66a248e8cca6cd777d9450513e",
        "image": artifacts::IMAGE, "files": files,
    });
    app.store.put("manifest", &manifest).unwrap();
    assert!(store::cached_manifest(&app.store).unwrap().is_none());
    manifest["release"] = json!(artifacts::RELEASE);
    manifest["revision"] = json!(artifacts::REVISION);
    app.store.put("manifest", &manifest).unwrap();
    assert_eq!(
        store::cached_manifest(&app.store).unwrap().unwrap(),
        artifacts::Manifest::hugging_face().unwrap()
    );
}

type FixtureSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct LoopbackWorker {
    socket: FixtureSocket,
    ordinals: HashMap<Uuid, u64>,
    report_sequence: u64,
}

impl LoopbackWorker {
    fn register(app: &Shared) -> (SlotRecord, mpsc::UnboundedReceiver<SlotEvent>) {
        let id = Uuid::new_v4();
        let record = SlotRecord {
            id,
            project: "fixture-project".into(),
            staging: false,
        };
        let (reports, events) = mpsc::unbounded_channel();
        *app.slot.lock().unwrap() = Some(Slot {
            record: record.clone(),
            token: TOKEN.into(),
            reports: SlotReports(reports),
            connected: false,
            stop_requested: false,
            generation: 0,
            control: None,
        });
        (record, events)
    }

    async fn connect(address: SocketAddr, id: Uuid, runner: Option<Uuid>) -> FixtureSocket {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut request = format!("ws://{address}/worker/{id}/connect")
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
        if let Some(runner) = runner {
            request.headers_mut().insert(
                protocol::control::SESSION_HEADER,
                runner.to_string().parse().unwrap(),
            );
            request.headers_mut().insert(
                protocol::control::PLANNED_DRAIN_HEADER,
                "1".parse().unwrap(),
            );
        }
        tokio_tungstenite::connect_async(request).await.unwrap().0
    }

    fn new(socket: FixtureSocket) -> Self {
        Self {
            socket,
            ordinals: HashMap::new(),
            report_sequence: 0,
        }
    }

    async fn attach(
        app: &Shared,
        address: SocketAddr,
    ) -> (Self, mpsc::UnboundedReceiver<SlotEvent>) {
        let (record, mut events) = Self::register(app);
        let mut worker = Self::new(Self::connect(address, record.id, None).await);
        assert!(matches!(worker.receive().await, Command::Artifacts { .. }));
        worker.ready().await;
        let SlotEvent::Connected(ready) = events.recv().await.unwrap() else {
            panic!("expected readiness");
        };
        app.ready.send_replace(Some(ready));
        (worker, events)
    }

    async fn ready(&mut self) {
        self.send(Report::Ready {
            context: MAX_CONTEXT_WINDOW,
            engine_capacity: None,
        })
        .await;
    }

    async fn receive(&mut self) -> Command {
        loop {
            let command = match self.receive_raw().await {
                Command::Reliable { sequence, message } => {
                    self.send(Report::ControlAck { sequence }).await;
                    *message
                }
                command => command,
            };
            if !matches!(
                command,
                Command::Consumed { .. } | Command::ControlAck { .. }
            ) {
                return command;
            }
        }
    }

    async fn receive_raw(&mut self) -> Command {
        use tokio_tungstenite::tungstenite::Message as WsMessage;
        tokio::time::timeout(Duration::from_secs(10), async {
            while let Some(message) = self.socket.next().await {
                match message.unwrap() {
                    WsMessage::Text(text) => {
                        return serde_json::from_str(&text).unwrap();
                    }
                    WsMessage::Ping(_) => self.socket.flush().await.unwrap(),
                    _ => {}
                }
            }
            panic!("worker disconnected while waiting for a command");
        })
        .await
        .unwrap()
    }

    async fn send(&mut self, report: Report) {
        use tokio_tungstenite::tungstenite::Message as WsMessage;
        self.socket
            .send(WsMessage::Text(
                serde_json::to_string(&report).unwrap().into(),
            ))
            .await
            .unwrap();
    }

    async fn send_reliable(&mut self, message: Report) {
        self.report_sequence += 1;
        self.send(Report::Reliable {
            sequence: self.report_sequence,
            message: Box::new(message),
        })
        .await;
    }

    async fn frame(&mut self, id: Uuid, chunk: Option<Chunk>, events: Vec<Value>) {
        let ordinal = self.ordinals.entry(id).or_default();
        let next = *ordinal;
        *ordinal += 1;
        self.send(Report::Frame {
            id,
            ordinal: next,
            pending: pending(chunk, events),
        })
        .await;
    }

    async fn disconnect(mut self, mut events: mpsc::UnboundedReceiver<SlotEvent>) {
        self.socket.close(None).await.unwrap();
        assert!(matches!(
            events.recv().await,
            Some(SlotEvent::Disconnected(_) | SlotEvent::StartupDetached(_))
        ));
    }
}

#[tokio::test]
#[ignore = "requires loopback networking"]
async fn startup_slot_accepts_reconnection_and_fences_old_socket() {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let dir = TestDir::new();
    let app = app(&dir);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = public_router(app.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    let (mut worker, mut events) = LoopbackWorker::attach(&app, address).await;
    let old = app.ready.borrow().clone().unwrap();
    let request = || {
        let mut request = format!("ws://{address}/worker/{}/connect", old.id)
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
        request
    };
    let conflict = tokio_tungstenite::connect_async(request())
        .await
        .unwrap_err();
    assert!(
        matches!(conflict, tokio_tungstenite::tungstenite::Error::Http(response) if response.status() == 409)
    );
    worker.socket.close(None).await.unwrap();
    assert!(matches!(
        events.recv().await,
        Some(SlotEvent::StartupDetached(_))
    ));
    assert!(app.ready.borrow().is_none());
    let (sender, _) = mpsc::unbounded_channel();
    assert!(!old.register(Uuid::new_v4(), sender));

    let (socket, _) = tokio_tungstenite::connect_async(request()).await.unwrap();
    worker.socket = socket;
    assert!(matches!(
        events.recv().await,
        Some(SlotEvent::StartupAttached)
    ));
    assert!(matches!(worker.receive().await, Command::Artifacts { .. }));
    worker
        .send(Report::Ready {
            context: MAX_CONTEXT_WINDOW,
            engine_capacity: None,
        })
        .await;
    let Some(SlotEvent::Connected(replacement)) = events.recv().await else {
        panic!("expected same-VM readiness after reconnect");
    };
    assert_eq!(replacement.id, old.id);
    assert!(!Arc::ptr_eq(&replacement, &old));
    assert_eq!(app.slot.lock().unwrap().as_ref().unwrap().generation, 2);
    server.abort();
}

#[tokio::test]
#[ignore = "requires the local Codex executable and loopback network access"]
async fn real_codex_exec_recovers_with_inline_image_input() {
    let dir = TestDir::new();
    let app = app(&dir);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = public_router(app.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let (mut first, first_events) = LoopbackWorker::attach(&app, address).await;
    let png = dir.0.join("image.png");
    const GUIDE: &str = "INFERIC_CODEX_DEVELOPER_INSTRUCTIONS";
    tokio::fs::write(&png, STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAAb0lEQVR4nO3PAQkAAAyEwO9feoshgnABdLep8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3I8QUNyPEFDcjxBQ3IPanc8OLDQitxAAAAAElFTkSuQmCC").unwrap())
        .await
        .unwrap();
    let mut codex = codex_command(&dir, address).await;
    codex
        .arg("-c")
        .arg(format!("developer_instructions=\"{GUIDE}\""))
        .arg("--image")
        .arg(&png)
        .arg("--")
        .arg("Reply with Inferic recovery works.");
    let child = codex.spawn().unwrap();
    let fixture = async {
        let Command::Infer { id, request, .. } = first.receive().await else {
            panic!("expected Codex request");
        };
        let request = prepared_request(&request.unwrap());
        assert!(request["instructions"].as_str().unwrap().contains(GUIDE));
        assert!(
            !request["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["role"] == "developer")
        );
        assert!(
            request["input"]
                .to_string()
                .contains("data:image/png;base64,")
        );
        first.frame(id, Some(chunk(vec![1], "Inferic ")), vec![
            json!({"type":"response.created","response":{"id":"temporary","created_at":42}}),
            json!({"type":"response.output_item.added","output_index":0,"item":{
                "type":"message","id":"temporary","role":"assistant","status":"in_progress","content":[]}}),
            text_delta("Inferic "),
        ]).await;
        first.disconnect(first_events).await;
        let (mut second, second_events) = LoopbackWorker::attach(&app, address).await;
        let Command::Infer { id, tail, .. } = second.receive().await else {
            panic!("expected resume");
        };
        assert_eq!(tail[0].frame.chunk.as_ref().unwrap().tokens, vec![1]);
        second.ordinals.insert(id, 1);
        let item = json!({"type":"message","id":"temporary","role":"assistant","status":"completed",
            "content":[{"type":"output_text","text":"Inferic recovery works.","annotations":[]}]});
        let (namespace, name, property) = shell_tool(&request);
        let mut call = json!({"type":"function_call","id":"tool-item","call_id":"call-fixture",
            "name":name,"arguments":json!({property:"printf inferic-tool-verified"}).to_string(),"status":"completed"});
        if let Some(namespace) = namespace {
            call["namespace"] = json!(namespace);
        }
        second
            .frame(
                id,
                Some(chunk(vec![2], "recovery works.")),
                vec![text_delta("recovery works.")],
            )
            .await;
        second.frame(id, None, vec![
            json!({"type":"response.output_item.done","output_index":0,"item":item}),
            json!({"type":"response.output_item.done","output_index":1,"item":call}),
            json!({"type":"response.completed","response":{"id":"temporary","output":[item,call],
                "usage":{"input_tokens":10,"output_tokens":2,"total_tokens":12}}}),
        ]).await;
        assert!(
            matches!(second.receive().await, Command::Completed { id: accepted } if accepted == id)
        );
        let Command::Infer {
            id, request, tail, ..
        } = second.receive().await
        else {
            panic!("expected tool result request");
        };
        assert!(tail.is_empty());
        let request = prepared_request(&request.unwrap());
        assert!(request["instructions"].as_str().unwrap().contains(GUIDE));
        let tool_results: Vec<_> = request["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["type"] == "function_call_output")
            .collect();
        assert_eq!(tool_results.len(), 1);
        assert!(
            tool_results[0]["output"]
                .to_string()
                .contains("inferic-tool-verified")
        );
        second
            .frame(
                id,
                Some(chunk(vec![3], "Inferic recovery works.")),
                vec![
                    json!({"type":"response.created","response":{"id":"temporary","created_at":43}}),
                    json!({"type":"response.output_item.added","output_index":0,"item":{
                        "type":"message","id":"temporary","role":"assistant","status":"in_progress","content":[]}}),
                    text_delta("Inferic recovery works."),
                ],
            )
            .await;
        second
            .frame(
                id,
                None,
                vec![
                    json!({"type":"response.output_item.done","output_index":0,"item":item}),
                    json!({"type":"response.completed","response":{"id":"temporary","output":[item],
                "usage":{"input_tokens":15,"output_tokens":1,"total_tokens":16}}}),
                ],
            )
            .await;
        assert!(
            matches!(second.receive().await, Command::Completed { id: accepted } if accepted == id)
        );
        while app.demand.load(Ordering::Acquire) > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        (second, second_events)
    };
    let ((mut second, _events), result) = tokio::time::timeout(Duration::from_secs(35), async {
        tokio::join!(fixture, child.wait_with_output())
    })
    .await
    .unwrap();
    let result = result.unwrap();
    assert!(
        result.status.success(),
        "Codex stderr: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("Inferic recovery works."));

    let mut resumed = codex_command(&dir, address).await;
    resumed
        .arg("-c")
        .arg(format!("developer_instructions=\"{GUIDE}\""))
        .args(["resume", "--last", "Continue the original fixture task."]);
    let resumed = resumed.spawn().unwrap();
    let fixture = async {
        let Command::Infer {
            id,
            request: Some(request),
            ..
        } = second.receive().await
        else {
            panic!("expected a new request with the resumed session's history");
        };
        let request = prepared_request(&request);
        assert!(request["instructions"].as_str().unwrap().contains(GUIDE));
        let input = request["input"].as_array().unwrap();
        assert!(!input.iter().any(|item| item["role"] == "developer"));
        assert!(
            input
                .iter()
                .any(|item| item["type"] == "function_call_output"
                    && item["output"].to_string().contains("inferic-tool-verified"))
        );
        assert!(
            input
                .last()
                .unwrap()
                .to_string()
                .contains("Continue the original fixture task.")
        );
        let item = json!({"type":"message","id":"resumed","role":"assistant","status":"completed",
            "content":[{"type":"output_text","text":"Inferic resume works.","annotations":[]}]});
        second.frame(id, Some(chunk(vec![4], "Inferic resume works.")), vec![
            json!({"type":"response.created","response":{"id":"fixture","created_at":44}}),
            json!({"type":"response.output_item.added","output_index":0,"item":{
                "type":"message","id":"resumed","role":"assistant","status":"in_progress","content":[]}}),
            text_delta("Inferic resume works.")
        ]).await;
        second
            .frame(
                id,
                None,
                vec![
                    json!({"type":"response.output_item.done","output_index":0,"item":item}),
                    json!({"type":"response.completed","response":{"id":"fixture","output":[item],
                "usage":{"input_tokens":20,"output_tokens":1,"total_tokens":21}}}),
                ],
            )
            .await;
    };
    let result = tokio::time::timeout(Duration::from_secs(15), async {
        let result = resumed.wait_with_output();
        tokio::pin!(result);
        tokio::select! {
            result = &mut result => result.unwrap(),
            () = fixture => result.await.unwrap(),
        }
    })
    .await
    .unwrap();
    assert!(
        result.status.success(),
        "Codex resume stderr: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(String::from_utf8_lossy(&result.stdout).contains("Inferic resume works."));
    server.abort();
}

#[tokio::test]
#[ignore = "requires the local Codex executable and loopback network access"]
async fn real_codex_exec_displays_the_worker_rejection() {
    let dir = TestDir::new();
    let app = app(&dir);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = public_router(app.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let (mut worker, _events) = LoopbackWorker::attach(&app, address).await;
    let generic = "vLLM rejected the request: diagnostic fixture";
    for (message, expected, engine_error) in [
        (generic, generic, None),
        (
            CONTEXT_REJECTION,
            "ran out of room in the model's context window",
            None,
        ),
        (
            "Fixture token limit",
            "ran out of room in the model's context window",
            Some(EngineError {
                status: 400,
                category: Some(CONTEXT_LENGTH_EXCEEDED.into()),
                param: Some("input_tokens".into()),
            }),
        ),
    ] {
        let mut codex = codex_command(&dir, address).await;
        codex.args([
            "-c",
            "model_providers.inferic.stream_max_retries=0",
            "--",
            "Reply with OK.",
        ]);
        let child = codex.spawn().unwrap();
        let Command::Infer { id, .. } = worker.receive().await else {
            panic!("expected Codex request");
        };
        worker
            .send(Report::Failed {
                id: Some(id),
                message: message.into(),
                retryable: false,
                checkpoint: false,
                engine_error,
            })
            .await;
        let output = tokio::time::timeout(Duration::from_secs(10), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "{stderr}");
        assert!(
            matches!(worker.receive().await, Command::Cancel { id: cancelled } if cancelled == id)
        );
    }
    server.abort();
}

async fn codex_command(dir: &TestDir, address: SocketAddr) -> tokio::process::Command {
    let catalog = dir.0.join("inferic.models.json");
    tokio::fs::write(
        &catalog,
        include_str!("../../../deploy/inferic.models.json"),
    )
    .await
    .unwrap();
    let profile = include_str!("../../../deploy/inferic.config.toml")
        .replace(
            "/absolute/path/to/inferic.models.json",
            catalog.to_str().unwrap(),
        )
        .replace("https://inferic.example.com", &format!("http://{address}"));
    tokio::fs::write(dir.0.join("inferic.config.toml"), profile)
        .await
        .unwrap();
    let mut codex = tokio::process::Command::new("codex");
    codex
        .current_dir(&dir.0)
        .env("CODEX_HOME", &dir.0)
        .env("INFERIC_API_KEY", TOKEN)
        .kill_on_drop(true)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .args([
            "exec",
            "--skip-git-repo-check",
            "-p",
            "inferic",
            "-c",
            "analytics.enabled=false",
        ]);
    codex
}

fn shell_tool(request: &Value) -> (Option<&str>, &str, &str) {
    for tool in request["tools"].as_array().unwrap() {
        let (namespace, tools) = if tool["type"] == "namespace" {
            (
                tool["name"].as_str(),
                tool["tools"].as_array().unwrap().as_slice(),
            )
        } else {
            (None, std::slice::from_ref(tool))
        };
        for tool in tools {
            if let Some(name @ ("exec_command" | "shell_command")) = tool["name"].as_str() {
                let property = if tool["parameters"]["properties"].get("cmd").is_some() {
                    "cmd"
                } else {
                    "command"
                };
                return (namespace, name, property);
            }
        }
    }
    panic!("local shell tool missing from Codex request");
}

// Keep diagnostic test outputs out of the Compose environment.
#[tokio::test]
async fn invalid_request_gets_openai_shaped_error() {
    let dir = TestDir::new();
    let app = app(&dir);
    let request = Request::post("/v1/responses")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("x-request-id", "caller-supplied-fixture")
        .body(Body::from(
            r#"{"model":"wrong","stream":true,"input":"hello"}"#,
        ))
        .unwrap();
    let response = public_router(app).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let id = Uuid::try_parse(response.headers()["x-request-id"].to_str().unwrap()).unwrap();
    assert_request_headers(&response, id);
    let body = to_bytes(response.into_body(), 4096).await.unwrap();
    let json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error"]["type"], "inferic_error");
}

#[test]
fn cleanup_lease_survives_reopen_and_unblocks_before_final_release() {
    let dir = TestDir::new();
    let database = dir.0.join("cleanup.sqlite");
    let record = SlotRecord {
        id: Uuid::new_v4(),
        project: "fixture-project".into(),
        staging: false,
    };
    {
        let store = store::Store::open(&database).unwrap();
        store.put("slot", &record).unwrap();
        store.enqueue_worker_cleanup(&record, "slot").unwrap();
        assert!(store.get::<SlotRecord>("slot").unwrap().is_none());
    }
    let store = store::Store::open(&database).unwrap();
    assert!(store.cleanup_blocks_launch().unwrap());
    assert_eq!(store.worker_cleanup().unwrap()[0].0.id, record.id);
    store.cleanup_vm_gone(record.id).unwrap();
    assert!(!store.cleanup_blocks_launch().unwrap());
    assert_eq!(store.worker_cleanup().unwrap().len(), 1);
    // Older persisted slots can predate worker history.
    store.finish_spot_worker(record.id).unwrap();
    assert!(store.worker_cleanup().unwrap().is_empty());
}

#[tokio::test]
async fn spot_worker_history_persists_lifecycle_and_is_admin_only() {
    use inferic_provider::Offer;
    let dir = TestDir::new();
    let app = app(&dir);
    let id = Uuid::new_v4();
    let record = SlotRecord {
        id,
        project: "project-example".into(),
        staging: false,
    };
    let offer = Offer {
        project_id: record.project.clone(),
        region: "eu-north1".into(),
        platform: "gpu-h100-sxm".into(),
        preset: "1gpu-16vcpu-200gb".into(),
        gpu: "NVIDIA H100".into(),
        count: 1,
        vram_gb_per_gpu: 80,
        gpu_hour_microusd: 562_000,
    };
    app.store
        .start_spot_worker(id, &record, "Nebius", &offer, None)
        .unwrap();
    let stored_slot: SlotRecord = app.store.get("slot").unwrap().unwrap();
    assert_eq!(stored_slot.id, id);
    app.store
        .worker_allocated_id(id, "computeinstance-test")
        .unwrap();
    app.store.worker_booting(id, 1500).unwrap();
    app.store
        .worker_log(id, "phase", "download artifacts", Some(2500), Some(10_000))
        .unwrap();
    let phase = |key: &str, status, transfer| inferic_protocol::WorkerPhase {
        key: key.into(),
        title: key.into(),
        status,
        elapsed_ms: 1000,
        measured_start_ms: None,
        detail: None,
        transfer,
    };
    use inferic_protocol::PhaseStatus::{Done, Failed, Running};
    let transfer = |bytes| {
        Some(inferic_protocol::Transfer {
            bytes,
            total_bytes: 100,
            files: 0,
            total_files: 1,
        })
    };
    app.store
        .worker_phase(id, phase("model", Running, transfer(25)))
        .unwrap();
    app.store
        .worker_phase(id, phase("runtime", Running, transfer(0)))
        .unwrap();
    app.store
        .worker_phase(id, phase("model", Running, transfer(75)))
        .unwrap();
    let mut measured_failure = phase("model", Failed, None);
    measured_failure.measured_start_ms = Some(1234);
    app.store.worker_phase(id, measured_failure).unwrap();
    app.store
        .worker_phase(id, phase("runtime", Done, transfer(100)))
        .unwrap();
    app.store.worker_ready(id, 4300).unwrap();
    let (reports, _events) = mpsc::unbounded_channel();
    *app.slot.lock().unwrap() = Some(Slot {
        record,
        token: "worker-fixture".into(),
        reports: SlotReports(reports),
        connected: true,
        stop_requested: false,
        generation: 0,
        control: None,
    });
    let exit_report = |token: &str, status: &str| {
        Request::post(format!("/worker/{id}/exit"))
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"result":"oom-kill", "code":"killed", "status": status}).to_string(),
            ))
            .unwrap()
    };
    for (token, status, expected) in [
        ("other-worker", "KILL", StatusCode::UNAUTHORIZED),
        ("worker-fixture", "invalid status", StatusCode::BAD_REQUEST),
        ("worker-fixture", "KILL", StatusCode::NO_CONTENT),
    ] {
        let response = public_router(app.clone())
            .oneshot(exit_report(token, status))
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    app.store
        .worker_releasing(
            id,
            "Nebius stopped the instance",
            crate::store::WorkerEnd::Failed,
        )
        .unwrap();

    let db = store::Store::open(&dir.0.join("fixture.sqlite")).unwrap();
    db.worker_releasing(
        id,
        "Gateway restarted while the worker was active",
        crate::store::WorkerEnd::Interrupted,
    )
    .unwrap();
    db.finish_spot_worker(id).unwrap();
    db.finish_spot_worker(id).unwrap();
    assert!(db.get::<SlotRecord>("slot").unwrap().is_none());

    let request = |path: &str| {
        Request::get(path)
            .header("host", "127.0.0.1:8781")
            .body(Body::empty())
            .unwrap()
    };
    let detail_path = format!("/api/workers/{id}");
    assert_eq!(
        public_router(app.clone())
            .oneshot(request(&detail_path))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let admin = admin_router(app);
    let response = admin.clone().oneshot(request(&detail_path)).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65_536).await.unwrap()).unwrap();
    assert_eq!(body["worker"]["state"], "failed");
    assert_eq!(body["worker"]["outcome"], "Nebius stopped the instance");
    assert_eq!(body["worker"]["instance_id"], "computeinstance-test");
    assert_eq!(body["worker"]["ready_ms"], 4300);
    assert_eq!(body["entries"][3]["bytes"], 10_000);
    let phases = body["phases"].as_array().unwrap();
    let keys: Vec<_> = phases
        .iter()
        .map(|phase| phase["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        [
            "allocate", "connect", "model", "runtime", "serve", "release"
        ]
    );
    assert_eq!(phases[2]["status"], "failed");
    assert_eq!(phases[2]["started_at_ms"], 1234);
    assert_eq!(phases[2]["transfer"]["bytes"], 75);
    assert_eq!(phases[3]["status"], "done");
    assert_eq!(phases[4]["status"], "interrupted");
    assert_eq!(phases[5]["status"], "done");
    let entries = body["entries"].as_array().unwrap();
    let service: Vec<_> = entries
        .iter()
        .filter(|entry| entry["level"] == "service")
        .collect();
    assert_eq!(service.len(), 1);
    assert_eq!(
        service[0]["message"],
        "systemd result oom-kill · killed KILL"
    );
    assert_eq!(
        entries.last().unwrap()["message"],
        "Nebius resources released"
    );
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry["message"] == "Nebius resources released")
            .count(),
        1
    );

    let response = admin
        .clone()
        .oneshot(request("/api/workers"))
        .await
        .unwrap();
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65_536).await.unwrap()).unwrap();
    assert_eq!(body["workers"][0]["id"], id.to_string());
    assert_eq!(body["workers"][0]["offer"]["gpu_hour_microusd"], 562_000);
    assert_eq!(
        admin
            .oneshot(request(&format!("/api/workers/{}", Uuid::new_v4())))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
}

#[test]
fn spot_worker_history_paginates_without_repeating_rows() {
    use inferic_provider::Offer;
    let dir = TestDir::new();
    let app = app(&dir);
    let offer = Offer {
        project_id: "project-demo".into(),
        region: "eu-west1".into(),
        platform: "gpu-h200-sxm".into(),
        preset: "1gpu".into(),
        gpu: "H200".into(),
        count: 1,
        vram_gb_per_gpu: 141,
        gpu_hour_microusd: 500_000,
    };
    let ids: Vec<_> = (0..21)
        .map(|_| {
            let id = Uuid::new_v4();
            let slot = SlotRecord {
                id,
                project: offer.project_id.clone(),
                staging: false,
            };
            app.store
                .start_spot_worker(id, &slot, "Nebius", &offer, None)
                .unwrap();
            app.store
                .worker_releasing(id, "Idle timeout", crate::store::WorkerEnd::Released)
                .unwrap();
            app.store.finish_spot_worker(id).unwrap();
            id.to_string()
        })
        .collect();
    let first = serde_json::to_value(app.store.workers(None).unwrap()).unwrap();
    assert_eq!(first["workers"].as_array().unwrap().len(), 20);
    assert_eq!(first["workers"][0]["id"], ids[20]);
    let next =
        serde_json::to_value(app.store.workers(first["next_before"].as_i64()).unwrap()).unwrap();
    assert_eq!(next["workers"].as_array().unwrap().len(), 1);
    assert_eq!(next["workers"][0]["id"], ids[0]);
    assert!(next["next_before"].is_null());
}

#[tokio::test]
async fn worker_history_filters_the_full_history_before_paging() {
    let dir = TestDir::new();
    let app = app(&dir);
    let db = rusqlite::Connection::open(dir.0.join("fixture.sqlite")).unwrap();
    let launch = |platform: &str, region: &str, started: i64, preempted: bool| {
        let id = Uuid::new_v4();
        let slot = SlotRecord {
            id,
            project: "project-demo".into(),
            staging: false,
        };
        let offer = inferic_provider::Offer {
            project_id: slot.project.clone(),
            region: region.into(),
            platform: platform.into(),
            preset: "1gpu".into(),
            gpu: platform.into(),
            count: 1,
            vram_gb_per_gpu: 80,
            gpu_hour_microusd: 500_000,
        };
        app.store
            .start_spot_worker(id, &slot, "Nebius", &offer, None)
            .unwrap();
        if preempted {
            app.store
                .worker_log(id, "preemption", "Fixture preemption", None, None)
                .unwrap();
            app.store
                .worker_releasing(id, "Preempted", store::WorkerEnd::Failed)
                .unwrap();
            app.store.finish_spot_worker(id).unwrap();
        }
        db.execute(
            "UPDATE spot_workers SET started_at=?1 WHERE id=?2",
            rusqlite::params![started, id.to_string()],
        )
        .unwrap();
        id.to_string()
    };
    let earliest = 1_767_225_600; // 2026-01-01 00:00:00 UTC
    let oldest = launch("h100", "eu-north1", earliest, true);
    let newest = launch("h100", "eu-north1", earliest + 86_399, true);
    launch("h100", "eu-north1", earliest + 86_400, true);
    launch("h200", "eu-north1", earliest, true);
    launch("h100", "eu-west1", earliest, true);
    let allocating = launch("h100", "eu-north1", earliest, false);

    let router = admin_router(app.clone());
    let request = |path: String| {
        let router = router.clone();
        async move {
            router
                .oneshot(
                    Request::get(path)
                        .header("host", "127.0.0.1:8781")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap()
        }
    };
    let filters = "status=failed&gpu=h100&region=eu-north1&preempted=true&started_from=2026-01-01&started_to=2026-01-01";
    let url = format!("/api/workers/history?page_size=1&{filters}");
    let response = request(url.clone()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let first: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65_536).await.unwrap()).unwrap();
    assert_eq!(first["total"], 2);
    assert_eq!(first["page"], 1);
    assert_eq!(first["workers"][0]["id"], newest);
    assert_eq!(
        first["gpus"],
        json!([{"platform":"h100","name":"h100"},{"platform":"h200","name":"h200"}])
    );
    assert_eq!(first["regions"], json!(["eu-north1", "eu-west1"]));

    launch("h100", "eu-north1", earliest, true);
    let snapshot = first["snapshot"].as_i64().unwrap();
    let response = request(format!("{url}&page=999&snapshot={snapshot}")).await;
    let next: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65_536).await.unwrap()).unwrap();
    assert_eq!(next["total"], 2);
    assert_eq!(next["page"], 2);
    assert_eq!(next["workers"][0]["id"], oldest);

    let response = request("/api/workers/history?status=allocating&preempted=false".into()).await;
    let running: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65_536).await.unwrap()).unwrap();
    assert_eq!(running["total"], 1);
    assert_eq!(running["workers"][0]["id"], allocating);

    let response = request(format!("{url}&before=2")).await;
    let legacy: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65_536).await.unwrap()).unwrap();
    assert_eq!(legacy["total"], 1);
    assert_eq!(legacy["workers"][0]["id"], oldest);
    assert_eq!(
        request("/api/workers/history?started_from=2026-01-02&started_to=2026-01-01".into())
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
}

#[test]
fn upgrade_preserves_existing_inference_keys_without_assigning_an_owner() {
    let dir = TestDir::new();
    let path = dir.0.join("legacy.sqlite");
    let id = Uuid::new_v4().to_string();
    {
        let db = rusqlite::Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE api_keys (
                id TEXT PRIMARY KEY, digest BLOB NOT NULL UNIQUE, prefix TEXT NOT NULL,
                name TEXT NOT NULL, created_at INTEGER NOT NULL, expires_at INTEGER,
                revoked_at INTEGER, last_used_at INTEGER, requests INTEGER NOT NULL DEFAULT 0,
                completed INTEGER NOT NULL DEFAULT 0, failed INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0
            );",
        )
        .unwrap();
        let digest = <sha2::Sha256 as sha2::Digest>::digest(TOKEN.as_bytes());
        db.execute(
            "INSERT INTO api_keys(id,digest,prefix,name,created_at,requests) VALUES (?,?,?,?,?,?)",
            rusqlite::params![id, &digest[..], &TOKEN[..12], "Legacy key", 100, 4],
        )
        .unwrap();
    }
    for _ in 0..2 {
        let store = store::Store::open(&path).unwrap();
        assert_eq!(store.authenticate_api_key(TOKEN).unwrap(), Some(id.clone()));
        let rows = serde_json::to_value(store.api_keys(None).unwrap()).unwrap();
        assert_eq!(rows[0]["requests"], 4);
        assert!(rows[0]["owner"].is_null());
        assert!(store.api_keys(Some("new-user")).unwrap().is_empty());
    }
}

#[test]
fn upgrade_removes_legacy_payloads_and_retains_timings() {
    let dir = TestDir::new();
    let path = dir.0.join("cache.sqlite");
    let store = store::Store::open(&path).unwrap();
    store.begin(Uuid::new_v4()).unwrap();
    drop(store);
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE requests(input TEXT); INSERT INTO requests VALUES ('legacy prompt');
                      CREATE TABLE frames(body TEXT); INSERT INTO frames VALUES ('legacy response');").unwrap();
    drop(db);
    let store = store::Store::open(&path).unwrap();
    assert_eq!(store.timings(1, None, None).unwrap().requests.len(), 1);
    let db = rusqlite::Connection::open(&path).unwrap();
    let legacy: i64 = db
        .query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name IN ('requests', 'frames')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(legacy, 0);
}

#[tokio::test(start_paused = true)]
async fn live_charts_sample_checkpointed_tokens_and_requests_without_a_dashboard() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (active, mut commands) = worker(&app);
    let (reports, _events) = mpsc::unbounded_channel();
    *app.slot.lock().unwrap() = Some(Slot {
        record: SlotRecord {
            id: active.id,
            project: "fixture".into(),
            staging: false,
        },
        token: "worker-fixture".into(),
        reports: SlotReports(reports),
        connected: true,
        stop_requested: false,
        generation: 0,
        control: None,
    });
    let sampler = tokio::spawn(metrics::sample(app.clone()));
    tokio::task::yield_now().await;
    let response = public_router(app.clone()).oneshot(request()).await.unwrap();
    let mut body = response.into_body().into_data_stream();
    let Command::Infer { id, .. } = receive(&mut commands).await else {
        panic!("expected inference");
    };
    tokio::time::advance(Duration::from_millis(300)).await;
    frame(
        &active,
        id,
        0,
        Some(chunk(vec![1, 2], "Think")),
        vec![json!({"type":"response.reasoning_text.delta","delta":"Think"})],
    )
    .await;
    body.next().await.unwrap().unwrap();
    tokio::time::advance(Duration::from_millis(300)).await;
    frame(
        &active,
        id,
        1,
        Some(chunk(vec![3, 4], "Hi")),
        vec![text_delta("Hi")],
    )
    .await;
    body.next().await.unwrap().unwrap();
    app.metrics.worker_sample(
        active.id,
        protocol::WorkerResources {
            cpu_percent: Some(25.0),
            gpu_percent: Some(80.0),
            ram_used_bytes: Some(128),
            ram_total_bytes: Some(256),
            vram_used_bytes: Some(64),
            vram_total_bytes: Some(128),
            output_tokens_per_second: Some(125.0),
            prefill_tokens_per_second: Some(250.0),
            prompt_tokens_per_second: Some(400.0),
            kv_cache_percent: Some(62.5),
            engine: None,
        },
    );
    let pressure = protocol::checkpoints::Pressure {
        buffered_bytes: 32,
        high_water_bytes: 64,
        batches: 2,
        batch_age_ms: 400,
        upload_ms: 200,
        credit_wait_ms: 12,
        retries: 1,
        ..Default::default()
    };
    app.metrics.checkpoint_pressure(id, pressure);
    app.metrics
        .checkpoint_pressure(id, protocol::checkpoints::Pressure::default());
    app.metrics.checkpoint_pressure(id, pressure);
    tokio::time::advance(Duration::from_millis(1400)).await;
    tokio::task::yield_now().await;

    let endpoint = || {
        Request::get("/api/metrics")
            .header("host", "127.0.0.1:8781")
            .body(Body::empty())
            .unwrap()
    };
    let admin = admin_router(app.clone());
    let response = admin.clone().oneshot(endpoint()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let points: Vec<Value> =
        serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
    assert_eq!(points.len(), 2);
    assert_eq!(points[0]["gateway"]["replay_memory_bytes"], 0);
    assert!(points[0]["gateway"]["cpu_percent"].is_null());
    assert_eq!(points[1]["gateway"]["admission_limit"], 32);
    #[cfg(unix)]
    assert!(points[1]["gateway"]["cpu_percent"].as_f64().unwrap() >= 0.0);
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    assert!(
        points[1]["gateway"]["resident_memory_bytes"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert_eq!(points[1]["tokens_per_second"], 2.0);
    assert_eq!(points[1]["output_tokens_per_second"], 125.0);
    assert_eq!(points[1]["prefill_tokens_per_second"], 250.0);
    assert_eq!(points[1]["prompt_tokens_per_second"], 400.0);
    assert_eq!(points[1]["live_requests"], 1);
    assert_eq!(points[1]["dispatched_requests"], 1);
    assert_eq!(points[1]["queued_requests"], 0);
    assert!(points[0]["first_useful_output_p50_ms"].is_null());
    assert_eq!(points[1]["first_useful_output_p50_ms"], 600);
    assert_eq!(points[1]["first_useful_output_p95_ms"], 600);
    assert!(points[0]["first_model_token_p50_ms"].is_null());
    assert_eq!(points[1]["first_model_token_p50_ms"], 300);
    assert_eq!(points[1]["first_model_token_p95_ms"], 300);
    assert_eq!(points[1]["first_model_token_p99_ms"], 300);
    assert_eq!(points[1]["kv_cache_percent"], 62.5);
    assert_eq!(points[1]["checkpoint_lag_ms"], 300.0);
    assert_eq!(points[1]["worker_checkpoint_buffer_bytes"], 32);
    assert_eq!(points[1]["worker_checkpoint_peak_bytes"], 64);
    assert!(points[1]["output_cost_per_million_usd"].is_null());
    assert!(
        points[1]["gateway"]["replay_memory_bytes"]
            .as_u64()
            .unwrap()
            > 0
    );
    assert!(points[0]["worker"].is_null());
    assert_eq!(points[1]["worker_id"], active.id.to_string());
    assert_eq!(points[1]["worker"]["gpu_percent"], 80.0);
    app.ready.send_replace(None);
    let queued = public_router(app.clone()).oneshot(request()).await.unwrap();
    assert_eq!(queued.status(), StatusCode::OK);
    app.metrics.checkpoint_operation("put", None);
    app.metrics.checkpoint_operation("put", Some(true));
    app.metrics.checkpoint_confirmed(42);
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::task::yield_now().await;
    let response = admin.clone().oneshot(endpoint()).await.unwrap();
    let points: Vec<Value> =
        serde_json::from_slice(&to_bytes(response.into_body(), 32_768).await.unwrap()).unwrap();
    let latest = points.last().unwrap();
    assert_eq!(latest["live_requests"], 2);
    assert_eq!(latest["dispatched_requests"], 1);
    assert_eq!(latest["queued_requests"], 1);
    assert_eq!(latest["oldest_queued_ms"], 2000);
    drop(queued);
    assert!(latest["gateway"]["replay_memory_bytes"].as_u64().unwrap() > 0);
    assert_eq!(
        latest["gateway"]["replay_memory_limit_bytes"],
        512 * 1024 * 1024
    );
    assert_eq!(latest["checkpoint_operations"]["put"]["attempts"], 1);
    assert_eq!(latest["checkpoint_operations"]["put"]["succeeded"], 1);
    assert_eq!(latest["confirmed_checkpoint_batches"], 1);
    assert_eq!(latest["confirmed_checkpoint_bytes"], 42);
    assert!(latest["checkpoint_confirmed_at"].is_number());
    app.metrics.checkpoint_failed();
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_secs(12)).await;
    tokio::task::yield_now().await;
    let response = admin.clone().oneshot(endpoint()).await.unwrap();
    let points: Vec<Value> =
        serde_json::from_slice(&to_bytes(response.into_body(), 32_768).await.unwrap()).unwrap();
    assert!(points.last().unwrap()["worker"].is_null());
    let latest = points.last().unwrap();
    assert!(latest["output_tokens_per_second"].is_null());
    assert!(latest["kv_cache_percent"].is_null());
    assert_eq!(latest["confirmed_checkpoint_batches"], 0);
    assert!(latest["checkpoint_failed_at"].is_number());
    tokio::time::advance(Duration::from_secs(60)).await;
    tokio::task::yield_now().await;
    for (minutes, expected) in [(1, Value::Null), (5, json!(300))] {
        let response = admin
            .clone()
            .oneshot(
                Request::get(format!("/api/metrics?minutes={minutes}"))
                    .header("host", "127.0.0.1:8781")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let history: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 8192).await.unwrap()).unwrap();
        let within_range = minutes == 5;
        assert_eq!(
            history["useful_output"]["p50_ms"],
            if within_range {
                json!(600)
            } else {
                Value::Null
            }
        );
        assert_eq!(
            history["checkpoint"]["credit_wait_ms"],
            if within_range { 12 } else { 0 }
        );
        assert_eq!(history["checkpoint"]["retries"], u64::from(within_range));
        assert_eq!(history["totals"]["active_keys"], 1);
        assert_eq!(history["latency"]["p50_ms"], expected);
        assert_eq!(history["latency"]["p95_ms"], expected);
        assert_eq!(history["latency"]["p99_ms"], expected);
        assert!(
            history["samples"].as_array().unwrap().last().unwrap()["first_model_token_p50_ms"]
                .is_null()
        );
    }
    sampler.abort();
}

fn benchmark_start(mode: &str) -> Request<Body> {
    Request::post("/api/benchmarks")
        .header("host", "127.0.0.1:8781")
        .header("content-type", "application/json")
        .body(Body::from(json!({"mode": mode}).to_string()))
        .unwrap()
}

fn benchmark_event(
    sequence: u64,
    phase: &str,
    candidate: Option<&str>,
    evidence: protocol::benchmark::Evidence,
) -> protocol::benchmark::Event {
    protocol::benchmark::Event {
        sequence,
        utc_ms: 1730000000000 + sequence,
        offset_ms: sequence,
        candidate: candidate.map(str::to_owned),
        phase: phase.into(),
        evidence,
    }
}

#[tokio::test]
async fn reservation_and_inference_admission_are_mutually_exclusive() {
    use protocol::benchmark::{Evidence, Mode, Status, Terminal};
    let dir = TestDir::new();
    let app = app(&dir);
    let (worker, mut commands) = worker(&app);
    let api = public_router(app.clone());
    let admin = admin_router(app.clone());
    assert_eq!(
        admin
            .clone()
            .oneshot(benchmark_start("simple"))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    worker.benchmark_available.store(true, Ordering::Release);
    let inference = api.clone().oneshot(request()).await.unwrap();
    let Command::Infer {
        id: inference_id, ..
    } = receive(&mut commands).await
    else {
        panic!("expected inference");
    };
    assert_eq!(
        admin
            .clone()
            .oneshot(benchmark_start("simple"))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    drop(inference);
    assert!(matches!(receive(&mut commands).await, Command::Cancel { id } if id == inference_id));
    while app.demand.load(Ordering::Acquire) != 0 {
        tokio::task::yield_now().await;
    }
    let (first, second) = tokio::join!(
        admin.clone().oneshot(benchmark_start("simple")),
        admin.clone().oneshot(benchmark_start("deep")),
    );
    let first = first.unwrap();
    assert_eq!(first.status(), StatusCode::ACCEPTED);
    assert_eq!(second.unwrap().status(), StatusCode::CONFLICT);
    let Command::BenchmarkStart {
        id,
        mode: Mode::Simple,
    } = receive(&mut commands).await
    else {
        panic!("expected exactly one same-worker benchmark");
    };
    let busy = api.oneshot(request()).await.unwrap();
    assert_eq!(busy.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(busy.headers()["retry-after"], "30");
    assert_eq!(app.demand.load(Ordering::Acquire), 0);
    assert_eq!(app.store.timings(1, None, None).unwrap().total, 1);
    let hardware = benchmark_event(
        1,
        "prepare",
        None,
        Evidence::Hardware(json!({"gpus":[{"name":"Observed GPU"}]})),
    );
    crate::benchmarks::report(&app, &worker, id, hardware.clone()).await;
    assert!(matches!(
        receive(&mut commands).await,
        Command::BenchmarkAck { sequence: 1, .. }
    ));
    crate::benchmarks::report(&app, &worker, id, hardware).await;
    assert!(matches!(
        receive(&mut commands).await,
        Command::BenchmarkAck { sequence: 1, .. }
    ));
    let requests = app.store.benchmark_records(id, 0, 100, None).unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].event["kind"], "rejection");
    let response = admin
        .clone()
        .oneshot(
            Request::post(format!("/api/benchmarks/{id}/cancel"))
                .header("host", "127.0.0.1:8781")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    assert!(matches!(receive(&mut commands).await,Command::BenchmarkCancel{id:run} if run==id));
    assert!(app.benchmark.lock().unwrap().current.is_some());
    let cancelled = benchmark_event(
        2,
        "finished",
        None,
        Evidence::Terminal(Terminal {
            status: Status::Cancelled,
            reason: Some("Cancelled by operator".into()),
            restored: true,
        }),
    );
    crate::benchmarks::report(&app, &worker, id, cancelled).await;
    assert!(matches!(
        receive(&mut commands).await,
        Command::BenchmarkAck { sequence: 2, .. }
    ));
    assert!(app.benchmark.lock().unwrap().current.is_none());
    assert!(app.benchmark.lock().unwrap().idle_since.is_some());
    assert_eq!(
        app.store.benchmark_run(id).unwrap().unwrap().status,
        "cancelled"
    );
    assert!(worker.benchmark_eligible());
}

#[tokio::test]
async fn benchmark_restoration_failure_fences_the_worker_and_retains_committed_data() {
    use protocol::benchmark::{Evidence, Status, Terminal};
    let dir = TestDir::new();
    let app = app(&dir);
    let (worker, mut commands) = worker(&app);
    worker.benchmark_available.store(true, Ordering::Release);
    assert_eq!(
        admin_router(app.clone())
            .oneshot(benchmark_start("deep"))
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    let Command::BenchmarkStart { id, .. } = receive(&mut commands).await else {
        panic!()
    };
    let terminal = benchmark_event(
        2,
        "finished",
        None,
        Evidence::Terminal(Terminal {
            status: Status::Failed,
            restored: false,
            reason: None,
        }),
    );
    crate::benchmarks::report(&app, &worker, id, terminal.clone()).await;
    assert!(matches!(
        receive(&mut commands).await,
        Command::BenchmarkAck { sequence: 0, .. }
    ));
    assert!(app.benchmark.lock().unwrap().current.is_some());
    crate::benchmarks::report(
        &app,
        &worker,
        id,
        benchmark_event(
            1,
            "restoring",
            None,
            Evidence::Log(json!({"source":"runner","excerpt":"Restarting"})),
        ),
    )
    .await;
    crate::benchmarks::report(&app, &worker, id, terminal).await;
    assert_eq!(
        app.store.benchmark_run(id).unwrap().unwrap().status,
        "failed"
    );
    assert!(app.ready.borrow().is_none());
    assert!(!worker.benchmark_eligible());
    assert_eq!(
        app.store.benchmark_records(id, 0, 50, None).unwrap().len(),
        2
    );
}

#[test]
fn gateway_restart_keeps_benchmark_events_and_marks_the_unacknowledged_tail_unknown() {
    use protocol::benchmark::{Evidence, Mode};
    let dir = TestDir::new();
    let db = dir.0.join("restart.sqlite");
    let id = Uuid::new_v4();
    let worker = Uuid::new_v4();
    let store = store::Store::open(&db).unwrap();
    store.benchmark_create(id, worker, Mode::Simple).unwrap();
    let report = benchmark_event(
        1,
        "screen",
        Some("baseline"),
        Evidence::Resource(json!({"gpu":null,"missing":"driver unavailable"})),
    );
    assert_eq!(store.benchmark_append(id, worker, &report).unwrap(), 1);
    assert_eq!(store.benchmark_append(id, worker, &report).unwrap(), 1);
    drop(store);
    let store = store::Store::open(&db).unwrap();
    let row = serde_json::to_value(store.benchmark_run(id).unwrap()).unwrap();
    assert_eq!(row["status"], "interrupted");
    assert_eq!(row["last_ack"], 1);
    assert_eq!(row["reason"], "Gateway restarted");
    assert_eq!(
        store
            .benchmark_records(id, 0, 10, Some("resource"))
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn ranking_round_trips_from_the_gzip_evidence_export() {
    use protocol::benchmark::{self, Evidence, Mode, Scenario, Status, Terminal};
    use std::io::Read;
    let dir = TestDir::new();
    let app = app(&dir);
    let id = Uuid::new_v4();
    let worker = Uuid::new_v4();
    app.store
        .benchmark_create(id, worker, Mode::Simple)
        .unwrap();
    let mut seq = 0;
    let mut add = |candidate, evidence| {
        seq += 1;
        app.store
            .benchmark_append(
                id,
                worker,
                &benchmark_event(seq, "confirm", candidate, evidence),
            )
            .unwrap();
    };
    for (candidate, delta) in [
        ("baseline", 1.0),
        ("mixed_1024", 1.2),
        ("decode_compiled", 1.2),
    ] {
        for group in benchmark::GROUPS {
            let row = Scenario {
                fixture: format!("{group:?}"),
                scenario: Uuid::new_v4().to_string(),
                group,
                concurrency: 1,
                achieved_concurrency: 1,
                requests: 1,
                correct: true,
                scoreable: true,
                first_useful_ms: Some(100.0 / delta),
                decode_tokens_per_sec: Some(100.0 * delta),
                p95_gap_ms: Some(10.0 / delta),
            };
            add(Some(candidate), Evidence::Scenario(row));
        }
        add(
            Some(candidate),
            Evidence::Transition(json!({"state":"trial_complete","eligible":true})),
        );
    }
    add(
        None,
        Evidence::Terminal(Terminal {
            status: Status::Completed,
            restored: true,
            reason: None,
        }),
    );
    let router = admin_router(app);
    let get = |suffix: &str| {
        Request::get(format!("/api/benchmarks/{id}{suffix}"))
            .header("host", "127.0.0.1:8781")
            .body(Body::empty())
            .unwrap()
    };
    let response = router.clone().oneshot(get("")).await.unwrap();
    let dashboard: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 128 * 1024).await.unwrap()).unwrap();
    assert_eq!(
        dashboard["ranking"]["results"]["recommendation"]["balanced"],
        "decode_compiled"
    );
    let gzip = router
        .clone()
        .oneshot(get("/export?format=evidence"))
        .await
        .unwrap();
    assert_eq!(gzip.headers()["content-type"], "application/gzip");
    let compressed = to_bytes(gzip.into_body(), 512 * 1024).await.unwrap();
    let mut lines = String::new();
    flate2::read::GzDecoder::new(compressed.as_ref())
        .read_to_string(&mut lines)
        .unwrap();
    let entries: Vec<Value> = lines
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(entries[0]["data"], dashboard);
    assert_eq!(entries.last().unwrap()["kind"], "export_end");
    let trial = |id: &str| {
        entries
            .iter()
            .filter(|row| row["candidate"] == id && row["kind"] == "scenario")
            .map(|row| serde_json::from_value::<Scenario>(row["data"].clone()).unwrap())
            .collect::<Vec<_>>()
    };
    let rebuilt = benchmark::compare(&trial("baseline"), &trial("decode_compiled"));
    assert_eq!(
        json!(rebuilt),
        dashboard["ranking"]["results"]["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "decode_compiled")
            .unwrap()["score"]
    );
    let csv = router.oneshot(get("/export?format=csv")).await.unwrap();
    let csv = to_bytes(csv.into_body(), 128 * 1024).await.unwrap();
    assert!(String::from_utf8_lossy(&csv).contains("1.200000"));
}

#[tokio::test]
#[ignore = "requires loopback networking"]
async fn preempted_benchmark_flushes_completed_samples_before_worker_disconnect() {
    use protocol::benchmark::{Evidence, Status, Terminal};
    let dir = TestDir::new();
    let app = app(&dir);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = public_router(app.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let (mut worker, mut events) = LoopbackWorker::attach(&app, address).await;
    worker.send(Report::BenchmarkAvailable).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while !app
            .ready
            .borrow()
            .as_ref()
            .is_some_and(|w| w.benchmark_eligible())
        {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        admin_router(app.clone())
            .oneshot(benchmark_start("simple"))
            .await
            .unwrap()
            .status(),
        StatusCode::ACCEPTED
    );
    let Command::BenchmarkStart { id, .. } = worker.receive().await else {
        panic!()
    };
    worker.send(Report::Preempting).await;
    assert!(matches!(events.recv().await, Some(SlotEvent::Preempting)));
    assert!(app.benchmark.lock().unwrap().current.is_some());
    worker
        .send(Report::Benchmark {
            id,
            event: benchmark_event(
                1,
                "screen",
                Some("baseline"),
                Evidence::Request(
                    json!({"fixture":"completed_before_notice","sample":{"correct":true}}),
                ),
            ),
        })
        .await;
    assert!(matches!(
        worker.receive().await,
        Command::BenchmarkAck { sequence: 1, .. }
    ));
    worker
        .send(Report::Benchmark {
            id,
            event: benchmark_event(
                2,
                "preempting",
                None,
                Evidence::Terminal(Terminal {
                    status: Status::Interrupted,
                    restored: false,
                    reason: Some("Worker received SIGTERM".into()),
                }),
            ),
        })
        .await;
    assert!(matches!(
        worker.receive().await,
        Command::BenchmarkAck { sequence: 2, .. }
    ));
    worker.send(Report::Handoff { gpu: None }).await;
    assert!(matches!(
        events.recv().await,
        Some(SlotEvent::Handoff(
            crate::worker::HandoffOutcome::NoUsableCheckpoint
        ))
    ));
    let row = serde_json::to_value(app.store.benchmark_run(id).unwrap().unwrap()).unwrap();
    assert_eq!(row["status"], "interrupted");
    assert_eq!(row["last_ack"], 2);
    assert_eq!(row["reason"], "Worker received SIGTERM");
    assert!(app.benchmark.lock().unwrap().current.is_none());
    assert_eq!(
        app.store
            .benchmark_records(id, 0, 20, Some("request"))
            .unwrap()
            .len(),
        1
    );
    assert_eq!(app.store.timings(1, None, None).unwrap().total, 0);
    server.abort();
}

#[tokio::test]
async fn saved_gpu_scores_rank_equal_value_by_higher_performance() {
    use inferic_provider::{Offer, Placement};

    let dir = TestDir::new();
    let app = app(&dir);
    let mut placements =
        [("gpu-h100-sxm", 1_000_000), ("gpu-h200-sxm", 1_500_000)].map(|(gpu, price)| Placement {
            offer: Offer {
                project_id: "project".into(),
                region: "region".into(),
                platform: gpu.into(),
                preset: "single".into(),
                gpu: gpu.into(),
                count: 1,
                vram_gb_per_gpu: 96,
                gpu_hour_microusd: price,
            },
            subnet_id: "subnet".into(),
        });
    app.status.lock().unwrap().update_offers(
        "Nebius",
        &inferic_provider::Inventory {
            placements: placements.to_vec(),
            excluded_offers: vec![inferic_provider::ExcludedOffer {
                region: "region".into(),
                platform: "gpu-b300-sxm".into(),
                gpu: "B300".into(),
                gpu_hour_microusd: 600_000,
                reason: inferic_provider::OfferExclusion::AboveHourlyCap,
            }],
            ..Default::default()
        },
    );
    crate::gpu_scores::Scores::load(&app.store)
        .unwrap()
        .rank(&mut placements, &Default::default());
    assert_eq!(placements[0].offer.platform, "gpu-h100-sxm");

    let defaults = crate::gpu_scores::Scores::load(&app.store)
        .unwrap()
        .values();
    assert_eq!(defaults["gpu-b200-sxm"], 2.30);
    assert_eq!(defaults["gpu-b200-sxm-a"], 2.30);
    assert_eq!(defaults["gpu-b300-sxm"], 1.0);

    let router = admin_router(app.clone());
    let configure = |score: f64, origin: &str| {
        Request::post("/api/worker/gpu-scores")
            .header("host", "127.0.0.1:8781")
            .header("origin", origin)
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"scores": {
                    "gpu-h100-sxm": 1,
                    "gpu-h200-sxm": score,
                    "gpu-b200-sxm": 1.75,
                    "gpu-b300-sxm": 2.25
                }})
                .to_string(),
            ))
            .unwrap()
    };

    for (score, origin, status) in [
        (1.5, "https://different.example", StatusCode::FORBIDDEN),
        (0.0, "http://127.0.0.1:8781", StatusCode::BAD_REQUEST),
        (1.5, "http://127.0.0.1:8781", StatusCode::NO_CONTENT),
    ] {
        assert_eq!(
            router
                .clone()
                .oneshot(configure(score, origin))
                .await
                .unwrap()
                .status(),
            status
        );
    }

    let response = router
        .oneshot(
            Request::get("/api/status")
                .header("host", "127.0.0.1:8781")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let dashboard: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65_536).await.unwrap()).unwrap();
    assert_eq!(dashboard["gpu_scores"]["gpu-b200-sxm"], 1.75);
    assert_eq!(dashboard["gpu_scores"]["gpu-b300-sxm"], 2.25);
    assert_eq!(dashboard["gpu_scores"]["gpu-h200-sxm"], 1.5);
    assert_eq!(dashboard["gpu_scores"]["gpu-rtx6000"], 0.64);
    assert_eq!(dashboard["worker"]["offers"][0]["platform"], "gpu-h200-sxm");
    assert_eq!(dashboard["worker"]["offers"][2]["platform"], "gpu-b300-sxm");
    assert_eq!(
        dashboard["worker"]["offers"][2]["exclusion"],
        "above_hourly_cap"
    );
    assert!(dashboard["worker"]["offers"][2]["preset"].is_null());

    let reopened = store::Store::open(&dir.0.join("fixture.sqlite")).unwrap();
    let scores = crate::gpu_scores::Scores::load(&reopened).unwrap();
    scores.rank(&mut placements, &Default::default());
    assert_eq!(placements[0].offer.platform, "gpu-h200-sxm");
    let dashboard_order = dashboard["worker"]["offers"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["exclusion"].is_null())
        .map(|row| row["platform"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        dashboard_order,
        placements
            .iter()
            .map(|placement| placement.offer.platform.as_str())
            .collect::<Vec<_>>()
    );
    placements[0].offer.gpu_hour_microusd += 1;
    scores.rank(&mut placements, &Default::default());
    assert_eq!(placements[0].offer.platform, "gpu-h100-sxm");
}

#[tokio::test]
async fn spot_penalty_settings_persist_and_change_dashboard_offer_order() {
    use inferic_provider::{Inventory, Offer, Placement};

    let dir = TestDir::new();
    let app = app(&dir);
    let router = admin_router(app.clone());
    let offer = Offer {
        project_id: "cheap".into(),
        region: "region".into(),
        platform: "gpu-h100-sxm".into(),
        preset: "single".into(),
        gpu: "H100".into(),
        count: 1,
        vram_gb_per_gpu: 96,
        gpu_hour_microusd: 970_000,
    };
    let other = Offer {
        project_id: "other".into(),
        gpu_hour_microusd: 1_000_000,
        ..offer.clone()
    };
    app.status.lock().unwrap().update_offers(
        "Nebius",
        &Inventory {
            placements: [offer.clone(), other]
                .map(|offer| Placement {
                    offer,
                    subnet_id: "subnet".into(),
                })
                .to_vec(),
            ..Default::default()
        },
    );
    let worker = Uuid::new_v4();
    app.store
        .start_spot_worker(worker, &(), "Nebius", &offer, None)
        .unwrap();
    app.store
        .worker_releasing(worker, "Allocation failed", crate::store::WorkerEnd::Failed)
        .unwrap();

    let status = || async {
        let response = router
            .clone()
            .oneshot(
                Request::get("/api/status")
                    .header("host", "127.0.0.1:8781")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        serde_json::from_slice::<Value>(&to_bytes(response.into_body(), 65_536).await.unwrap())
            .unwrap()
    };
    let dashboard = status().await;
    assert_eq!(dashboard["spot_penalty"], json!({"percent":5,"hours":24}));
    assert_eq!(dashboard["worker"]["offers"][0]["project"], "other");
    assert_eq!(dashboard["worker"]["offers"][1]["penalty_percent"], 5);
    assert!(dashboard["worker"]["offers"][1].get("readiness").is_none());

    for (percent, hours, origin, expected) in [
        (2, 12, "https://different.example", StatusCode::FORBIDDEN),
        (101, 12, "http://127.0.0.1:8781", StatusCode::BAD_REQUEST),
        (2, 0, "http://127.0.0.1:8781", StatusCode::BAD_REQUEST),
        (2, 12, "http://127.0.0.1:8781", StatusCode::NO_CONTENT),
    ] {
        let response = router
            .clone()
            .oneshot(
                Request::post("/api/worker/spot-penalty")
                    .header("host", "127.0.0.1:8781")
                    .header("origin", origin)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "percent": percent, "hours": hours }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), expected);
    }
    let dashboard = status().await;
    assert_eq!(dashboard["worker"]["offers"][0]["project"], "cheap");
    assert_eq!(dashboard["worker"]["offers"][0]["penalty_percent"], 2);
    let reopened = store::Store::open(&dir.0.join("fixture.sqlite")).unwrap();
    let saved = store::spot_penalties::Settings::load(&reopened).unwrap();
    assert_eq!((saved.percent, saved.hours), (2, 12));
}

#[tokio::test]
async fn default_capacity_dispatches_16_and_keeps_16_queue_slots() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (_worker, mut commands) = worker(&app);
    let public = public_router(app.clone());
    let mut admitted = Vec::new();
    for _ in 0..32 {
        let response = public.clone().oneshot(request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        admitted.push(response);
    }
    let mut dispatched = std::collections::HashSet::new();
    for _ in 0..16 {
        let Command::Infer { id, .. } = receive(&mut commands).await else {
            panic!("expected an inference dispatch");
        };
        assert!(dispatched.insert(id));
    }
    assert!(
        tokio::time::timeout(Duration::from_millis(20), commands.recv())
            .await
            .is_err()
    );
    assert_eq!(app.demand.load(Ordering::Acquire), 32);
    assert_eq!(
        public.oneshot(request()).await.unwrap().status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    drop(admitted);
}

#[tokio::test]
async fn restart_drain_blocks_admission_until_restart() {
    for (body, expected_after_restart) in [
        (json!({"paused": true}), StatusCode::SERVICE_UNAVAILABLE),
        (
            json!({"paused": true, "resume_on_restart": true}),
            StatusCode::OK,
        ),
    ] {
        let dir = TestDir::new();
        let app = app(&dir);
        let pause = Request::post("/api/worker/pause")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        assert_eq!(
            admin_router(app.clone())
                .oneshot(pause)
                .await
                .unwrap()
                .status(),
            StatusCode::NO_CONTENT
        );
        let response = public_router(app).oneshot(request()).await.unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        assert!(String::from_utf8_lossy(&body).contains("Allow launches"));

        let store = store::Store::open(&dir.0.join("fixture.sqlite")).unwrap();
        let response = public_router(app_with_store(store))
            .oneshot(request())
            .await
            .unwrap();
        assert_eq!(response.status(), expected_after_restart);
    }
}

#[tokio::test]
async fn allocation_timeout_setting_validates_and_persists() {
    let dir = TestDir::new();
    let app = app(&dir);
    let router = admin_router(app);
    let status = || Request::get("/api/status").body(Body::empty()).unwrap();
    let response = router.clone().oneshot(status()).await.unwrap();
    let data: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(data["allocation_timeout_seconds"], 120);

    for (seconds, expected) in [
        (0, StatusCode::BAD_REQUEST),
        (180, StatusCode::NO_CONTENT),
        (
            crate::runtime::WORKER_STARTUP_TIMEOUT_SECS + 1,
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let request = Request::post("/api/worker/allocation-timeout")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"allocation_timeout_seconds": seconds}).to_string(),
            ))
            .unwrap();
        assert_eq!(
            router.clone().oneshot(request).await.unwrap().status(),
            expected
        );
    }

    let response = router.oneshot(status()).await.unwrap();
    let data: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(data["allocation_timeout_seconds"], 180);
    let reopened = store::Store::open(&dir.0.join("fixture.sqlite")).unwrap();
    assert_eq!(
        reopened
            .get::<u64>(crate::runtime::ALLOCATION_TIMEOUT_SETTING)
            .unwrap(),
        Some(180)
    );
}

#[tokio::test]
async fn handoff_settings_validate_and_persist() {
    let dir = TestDir::new();
    let app = app(&dir);
    let router = admin_router(app.clone());
    let status = router
        .clone()
        .oneshot(Request::get("/api/status").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let data: Value =
        serde_json::from_slice(&to_bytes(status.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(
        data["handoff"],
        json!({"drain_seconds": 20, "export_seconds": 30, "upload_concurrency": 32, "staging_cache_gib": 8})
    );
    let updated = protocol::HandoffSettings {
        drain_seconds: 18,
        export_seconds: 35,
        upload_concurrency: 40,
        staging_cache_gib: 6,
    };
    for (settings, status) in [
        (
            protocol::HandoffSettings {
                export_seconds: 0,
                ..updated
            },
            StatusCode::BAD_REQUEST,
        ),
        (
            protocol::HandoffSettings {
                drain_seconds: 21,
                ..updated
            },
            StatusCode::BAD_REQUEST,
        ),
        (
            protocol::HandoffSettings {
                upload_concurrency: 65,
                ..updated
            },
            StatusCode::BAD_REQUEST,
        ),
        (
            protocol::HandoffSettings {
                staging_cache_gib: 1,
                ..updated
            },
            StatusCode::BAD_REQUEST,
        ),
        (updated, StatusCode::NO_CONTENT),
    ] {
        let response = router
            .clone()
            .oneshot(
                Request::post("/api/worker/handoff")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_string(&settings).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), status);
    }
    assert_eq!(*app.handoff.lock().unwrap(), updated);
    let reopened = store::Store::open(&dir.0.join("fixture.sqlite")).unwrap();
    assert_eq!(
        reopened.get(crate::runtime::HANDOFF_SETTING).unwrap(),
        Some(updated)
    );
}

#[tokio::test]
async fn capacity_settings_validate_and_persist_new_limits() {
    let dir = TestDir::new();
    let app = app(&dir);
    let router = admin_router(app.clone());
    let request = |active, total, sequences, replay_memory| {
        Request::post("/api/worker/capacity")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({
                    "active_requests": active,
                    "total_requests": total,
                    "replay_memory_mib": replay_memory,
                    "worker": {
                        "max_num_seqs": sequences,
                        "max_num_batched_tokens": 4096,
                        "kv_cache_gib": 40
                    }
                })
                .to_string(),
            ))
            .unwrap()
    };
    for (active, total, sequences, replay_memory) in
        [(12, 10, 12, 512), (12, 16, 11, 512), (12, 16, 12, 0)]
    {
        assert_eq!(
            router
                .clone()
                .oneshot(request(active, total, sequences, replay_memory))
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        router
            .oneshot(request(12, 16, 14, 640))
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    let active = (0..12)
        .map(|_| app.active.try_acquire().unwrap())
        .collect::<Vec<_>>();
    let admitted = (0..16)
        .map(|_| app.admission.try_acquire().unwrap())
        .collect::<Vec<_>>();
    assert!(app.active.try_acquire().is_err());
    assert!(app.admission.try_acquire().is_err());
    drop((active, admitted));
    let reopened = store::Store::open(&dir.0.join("fixture.sqlite")).unwrap();
    let saved: crate::capacity::CapacitySettings =
        reopened.get(crate::capacity::SETTING).unwrap().unwrap();
    assert_eq!(saved.active_requests, 12);
    assert_eq!(saved.total_requests, 16);
    assert_eq!(saved.replay_memory_mib, 640);
    assert_eq!(app.replay_budget.sample().1, 640 * 1024 * 1024);
    assert_eq!(saved.worker.max_num_seqs, 14);
    assert_eq!(saved.worker.max_num_batched_tokens, 4096);
    assert_eq!(saved.worker.kv_cache_gib, 40);
}

#[tokio::test]
async fn request_local_failure_retries_without_disturbing_its_sibling() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (active, mut commands) = worker(&app);
    let router = public_router(app.clone());
    let first = router.clone().oneshot(request()).await.unwrap();
    let Command::Infer {
        id: first_id,
        attempt: 1,
        ..
    } = receive(&mut commands).await
    else {
        panic!("first dispatch");
    };
    let second = router.oneshot(request()).await.unwrap();
    let Command::Infer {
        id: second_id,
        attempt: 1,
        ..
    } = receive(&mut commands).await
    else {
        panic!("second dispatch");
    };
    assert_ne!(first_id, second_id);
    deliver(
        &active,
        first_id,
        WorkerEvent::Failed {
            message: "temporary".into(),
            retryable: true,
            engine_error: None,
        },
    )
    .await;
    assert!(matches!(receive(&mut commands).await, Command::Cancel { id } if id == first_id));
    let Command::Infer { id, attempt: 2, .. } = receive(&mut commands).await else {
        panic!("same-worker retry");
    };
    assert_eq!(id, first_id);
    for id in [first_id, second_id] {
        frame(
            &active,
            id,
            0,
            None,
            vec![json!({"type":"response.completed","response":{"id":"fixture"}})],
        )
        .await;
    }
    let (a, b) = tokio::join!(
        to_bytes(first.into_body(), 8192),
        to_bytes(second.into_body(), 8192)
    );
    assert!(String::from_utf8_lossy(&a.unwrap()).contains("response.completed"));
    assert!(String::from_utf8_lossy(&b.unwrap()).contains("response.completed"));
    assert!(Arc::ptr_eq(app.ready.borrow().as_ref().unwrap(), &active));
}

#[tokio::test]
#[ignore = "requires loopback networking"]
async fn active_worker_reconnect_replays_unacknowledged_commands_at_full_capacity() {
    use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
    async fn command(socket: &mut FixtureSocket, matches: impl Fn(&Command) -> bool) -> Command {
        while let Some(message) = socket.next().await {
            match message.unwrap() {
                Message::Text(text) => {
                    let command = serde_json::from_str::<Command>(&text).unwrap();
                    if matches(&command) {
                        return command;
                    }
                }
                Message::Ping(_) => socket.flush().await.unwrap(),
                _ => {}
            }
        }
        panic!("no command before disconnect");
    }
    async fn report(socket: &mut FixtureSocket, report: Report) {
        socket
            .send(Message::Text(
                serde_json::to_string(&report).unwrap().into(),
            ))
            .await
            .unwrap();
    }
    async fn frame_reliable(
        socket: &mut FixtureSocket,
        sequence: u64,
        id: Uuid,
        ordinal: u64,
        event: Value,
    ) {
        report(
            socket,
            Report::Reliable {
                sequence,
                message: Box::new(Report::Attempt {
                    id,
                    attempt: 1,
                    message: Box::new(Report::Frame {
                        id,
                        ordinal,
                        pending: pending(None, vec![event]),
                    }),
                }),
            },
        )
        .await;
    }
    tokio::time::timeout(Duration::from_secs(15), async {
        let dir = TestDir::new();
        let app = app(&dir);
        let id = Uuid::new_v4();
        let runner = Uuid::new_v4();
        let (reports, mut events) = mpsc::unbounded_channel();
        *app.slot.lock().unwrap() = Some(Slot {
            record: SlotRecord { id, project: "fixture".into(), staging: false }, token: TOKEN.into(),
            reports: SlotReports(reports), connected: false, stop_requested: false, generation: 0, control: None,
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = public_router(app.clone());
        let server_router = router.clone();
        let server = tokio::spawn(async move { axum::serve(listener, server_router).await.unwrap() });
        let connect = |runner: Uuid| {
            let mut request = format!("ws://{address}/worker/{id}/connect").into_client_request().unwrap();
            request.headers_mut().insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
            request.headers_mut().insert(protocol::control::SESSION_HEADER, runner.to_string().parse().unwrap());
            tokio_tungstenite::connect_async(request)
        };
        let (mut socket, _) = connect(runner).await.unwrap();
        assert!(matches!(command(&mut socket, |_| true).await, Command::Reliable { sequence: 1, .. }));
        report(&mut socket, Report::Ready { context: MAX_CONTEXT_WINDOW, engine_capacity: None }).await;
        let SlotEvent::Connected(ready) = events.recv().await.unwrap() else { panic!("ready"); };
        app.ready.send_replace(Some(ready.clone()));
        let mut streams = Vec::new();
        let mut first_response_id = None;
        let last_command = app.capacity.lock().unwrap().active_requests as u64 + 1;
        for cursor in 2..=last_command {
            let mut post = request();
            if cursor == 2 {
                post.headers_mut().insert("inferic-resume", "true".parse().unwrap());
            }
            let response = router.clone().oneshot(post).await.unwrap();
            if cursor == 2 {
                first_response_id = Some(response.headers()["inferic-response-id"].to_str().unwrap().to_owned());
            }
            let Command::Reliable { sequence, message } = command(&mut socket, |command| {
                matches!(command, Command::Reliable { message, .. } if matches!(**message, Command::Infer { .. }))
            }).await else { panic!("reliable command"); };
            let Command::Infer { id, attempt: 1, .. } = *message else { panic!("dispatch"); };
            assert_eq!(sequence, cursor);
            streams.push((id, Some(response.into_body().into_data_stream())));
        }
        report(&mut socket, Report::ControlAck { sequence: 2 }).await;
        frame_reliable(&mut socket, 1, streams[0].0, 0, text_delta("first")).await;
        let first = streams[0].1.as_mut().unwrap().next().await.unwrap().unwrap();
        assert_eq!(sse_data(&first)[0]["delta"], "first");
        socket.close(None).await.unwrap();
        assert!(matches!(events.recv().await, Some(SlotEvent::ControlDetached(_))));
        assert!(app.ready.borrow().is_none());
        drop(streams[0].1.take());
        let resumed = router.clone().oneshot(reconnect_request(first_response_id.as_deref().unwrap(), TOKEN, 1)).await.unwrap();
        assert_eq!(resumed.status(), StatusCode::OK);
        streams[0].1 = Some(resumed.into_body().into_data_stream());
        let wrong = connect(Uuid::new_v4()).await.unwrap_err();
        assert!(matches!(wrong, tokio_tungstenite::tungstenite::Error::Http(response) if response.status() == 403));
        let (mut socket, _) = connect(runner).await.unwrap();
        for (sequence, (id, _)) in (3..=last_command).zip(streams.iter().skip(1)) {
            let replay = command(&mut socket, |command| matches!(command, Command::Reliable { .. })).await;
            assert!(matches!(replay, Command::Reliable { sequence: replayed, message }
                if replayed == sequence && matches!(*message, Command::Infer { id: replay_id, attempt: 1, .. } if replay_id == *id)));
        }
        report(&mut socket, Report::ControlAck { sequence: last_command }).await;
        frame_reliable(&mut socket, 1, streams[0].0, 0, text_delta("first")).await;
        report(&mut socket, Report::Ready { context: MAX_CONTEXT_WINDOW, engine_capacity: None }).await;
        let SlotEvent::Connected(reconnected) = events.recv().await.unwrap() else { panic!("reconnect ready"); };
        assert!(Arc::ptr_eq(&ready, &reconnected));
        app.ready.send_replace(Some(reconnected));
        for (index, (id, stream)) in streams.iter_mut().enumerate() {
            let stream = stream.as_mut().unwrap();
            frame_reliable(&mut socket, index as u64 + 2, *id, if index == 0 { 1 } else { 0 },
                json!({"type":"response.completed","response":{"id":"fixture"}})).await;
            let bytes = stream.next().await.unwrap().unwrap();
            let events = sse_data(&bytes);
            assert_eq!(events[0]["type"], "response.completed");
            assert!(stream.next().await.is_none());
        }
        server.abort();
    }).await.unwrap();
}

fn reconnect_request(response: &str, key: &str, cursor: usize) -> Request<Body> {
    Request::get(format!("/v1/responses/{response}/events"))
        .header("authorization", format!("Bearer {key}"))
        .header("last-event-id", cursor)
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
async fn opted_in_client_replays_live_and_terminal_events_under_the_same_key() {
    let dir = TestDir::new();
    let app = app(&dir);
    let router = public_router(app.clone());
    let (active, mut commands) = worker(&app);
    let mut post = request();
    post.headers_mut()
        .insert("inferic-resume", "true".parse().unwrap());
    let response = router.clone().oneshot(post).await.unwrap();
    let response_id = response.headers()["inferic-response-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let Command::Infer { id, .. } = receive(&mut commands).await else {
        panic!("dispatch");
    };
    assert_request_headers(&response, id);
    assert_eq!(
        router
            .clone()
            .oneshot(reconnect_request(&response_id, TOKEN, 0))
            .await
            .unwrap()
            .status(),
        StatusCode::CONFLICT
    );
    let (other, _) = create_inference_key(&app);
    assert_eq!(
        router
            .clone()
            .oneshot(reconnect_request(&response_id, &other, 0))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    let mut original = response.into_body().into_data_stream();
    frame(&active, id, 0, None, vec![text_delta("first")]).await;
    let first = original.next().await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&first).contains("id: 1"));
    assert_eq!(sse_data(&first)[0]["delta"], "first");
    drop(original);
    assert_eq!(app.demand.load(Ordering::Acquire), 1);

    frame(&active, id, 1, None, vec![text_delta("missed")]).await;
    let response = router
        .clone()
        .oneshot(reconnect_request(&response_id, TOKEN, 1))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_request_headers(&response, id);
    let mut resumed = response.into_body().into_data_stream();
    let missed = resumed.next().await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&missed).contains("id: 2"));
    assert_eq!(sse_data(&missed)[0]["delta"], "missed");
    frame(
        &active,
        id,
        2,
        None,
        vec![json!({"type":"response.completed","response":{"id":"fixture"}})],
    )
    .await;
    let terminal = resumed.next().await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&terminal).contains("id: 3"));
    assert_eq!(sse_data(&terminal)[0]["response"]["id"], response_id);
    assert!(resumed.next().await.is_none());
    drop(resumed);

    let response = router
        .clone()
        .oneshot(reconnect_request(&response_id, TOKEN, 2))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(response.into_body(), 8192).await.unwrap(),
        terminal
    );
    let key_id = app
        .store
        .authenticate_api_key(TOKEN)
        .unwrap()
        .unwrap()
        .parse()
        .unwrap();
    app.store.revoke_api_key(key_id, None).unwrap();
    assert_eq!(
        router
            .oneshot(reconnect_request(&response_id, TOKEN, 2))
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

fn create_inference_key(app: &Shared) -> (String, Uuid) {
    let created = app
        .store
        .create_api_key("another client", None, false, None)
        .unwrap()
        .unwrap();
    (created.key, created.id)
}

#[tokio::test(start_paused = true)]
async fn detached_resume_lease_cancels_the_original_generation_on_expiry() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (active, mut commands) = worker(&app);
    let router = public_router(app.clone());
    let mut post = request();
    post.headers_mut()
        .insert("inferic-resume", "true".parse().unwrap());
    let response = router.clone().oneshot(post).await.unwrap();
    let response_id = response.headers()["inferic-response-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let Command::Infer { id, .. } = receive(&mut commands).await else {
        panic!("dispatch");
    };
    drop(response);
    tokio::time::advance(Duration::from_secs(119)).await;
    assert_eq!(app.demand.load(Ordering::Acquire), 1);
    assert!(commands.try_recv().is_err());
    tokio::time::advance(Duration::from_secs(1)).await;
    assert!(
        matches!(receive(&mut commands).await, Command::Cancel { id: cancelled } if id == cancelled)
    );
    assert!(Arc::ptr_eq(app.ready.borrow().as_ref().unwrap(), &active));
    assert_eq!(
        router
            .oneshot(reconnect_request(&response_id, TOKEN, 0))
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
}
