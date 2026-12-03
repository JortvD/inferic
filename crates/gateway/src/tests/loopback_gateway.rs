use super::{
    CONTEXT_LENGTH_EXCEEDED, Command, EngineError, LoopbackWorker, Report, Shared, StatusCode,
    TOKEN, TestDir, Uuid, Value, app, chunk, codex_command, json, pending, public_router, sse_data,
    text_delta,
};
use crate::{
    admin::dashboard_router, dashboard_auth::Auth, runtime, store::timelines::response_id,
};
use inferic_protocol::{
    CheckpointBatch, CheckpointObject, WaitKind,
    checkpoints::{Decision, Policy, Pressure, Recovery},
};
use reqwest::{Client, header};
use std::{net::SocketAddr, time::Duration};
use tokio::{net::TcpListener, task::JoinHandle};

struct LoopbackGateway {
    public: SocketAddr,
    admin: String,
    client: Client,
    cookie: String,
    tasks: [JoinHandle<()>; 2],
}

struct RunningWorker {
    wire: LoopbackWorker,
    id: Uuid,
    runner: Uuid,
    lifecycle: JoinHandle<anyhow::Result<&'static str>>,
}

impl LoopbackGateway {
    async fn start(app: &Shared) -> Self {
        const PASSWORD: &str = "loopback-dashboard-password";
        let public = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let admin = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let public_addr = public.local_addr().unwrap();
        let admin_addr = format!("http://{}", admin.local_addr().unwrap());
        let public_router = public_router(app.clone());
        let admin_router = dashboard_router(app.clone(), Auth::new(PASSWORD.into(), None), false);
        let tasks = [
            tokio::spawn(async move { axum::serve(public, public_router).await.unwrap() }),
            tokio::spawn(async move { axum::serve(admin, admin_router).await.unwrap() }),
        ];
        let client = Client::builder().no_proxy().build().unwrap();
        let login = client
            .post(format!("{admin_addr}/api/auth/login"))
            .header(header::ORIGIN, &admin_addr)
            .json(&json!({"username": "inferic", "password": PASSWORD}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let cookie = login.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        Self {
            public: public_addr,
            admin: admin_addr,
            client,
            cookie,
            tasks,
        }
    }

    async fn get(&self, path: &str) -> Value {
        self.client
            .get(format!("{}{path}", self.admin))
            .header(header::COOKIE, &self.cookie)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    async fn wait_for_worker_state(&self, state: &str) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.get("/api/status").await["worker"]["state"] != state {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("worker did not enter {state}"));
    }

    async fn start_worker(&self, app: &Shared) -> RunningWorker {
        let (record, events) = LoopbackWorker::register(app);
        let offer = inferic_provider::Offer {
            project_id: record.project.clone(),
            region: "loopback".into(),
            platform: "fixture".into(),
            preset: "fixture".into(),
            gpu: "fixture".into(),
            count: 1,
            vram_gb_per_gpu: 141,
            gpu_hour_microusd: 3_600_000,
        };
        let id = record.id;
        app.store
            .start_spot_worker(id, &record, "loopback", &offer, None)
            .unwrap();
        let lifecycle = tokio::spawn(runtime::tests::serve_loopback_worker(
            app.clone(),
            id,
            events,
        ));
        let runner = Uuid::new_v4();
        let mut wire =
            LoopbackWorker::new(LoopbackWorker::connect(self.public, id, Some(runner)).await);
        assert!(matches!(wire.receive().await, Command::Artifacts { .. }));
        wire.ready().await;
        self.wait_for_worker_state("ready").await;
        RunningWorker {
            wire,
            id,
            runner,
            lifecycle,
        }
    }

    async fn pause(&self) {
        let pause = self
            .client
            .post(format!("{}/api/worker/pause", self.admin))
            .header(header::ORIGIN, &self.admin)
            .header(header::COOKIE, &self.cookie)
            .json(&json!({"paused": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(pause.status(), StatusCode::NO_CONTENT);
    }
}

impl Drop for LoopbackGateway {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

fn claude_command(dir: &TestDir, origin: &str) -> tokio::process::Command {
    let mut cli = tokio::process::Command::new("claude");
    cli.args(["--model", "inferic"])
        .env("CLAUDE_CONFIG_DIR", dir.0.join("claude"))
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .env("CLAUDE_CODE_MAX_CONTEXT_TOKENS", "262144")
        .env_remove("ANTHROPIC_API_KEY")
        .env("ANTHROPIC_AUTH_TOKEN", TOKEN)
        .env("ANTHROPIC_BASE_URL", origin)
        .current_dir(&dir.0)
        .kill_on_drop(true);
    for alias in ["OPUS", "SONNET", "HAIKU"] {
        cli.env(format!("ANTHROPIC_DEFAULT_{alias}_MODEL"), "inferic");
    }
    cli
}

#[tokio::test]
#[ignore = "requires local Claude Code and loopback networking"]
async fn real_claude_surfaces_context_overflow_from_a_stream() {
    tokio::time::timeout(Duration::from_secs(15), async {
        let dir = TestDir::new();
        let app = app(&dir);
        let gateway = LoopbackGateway::start(&app).await;
        let mut worker = gateway.start_worker(&app).await.wire;
        let mut cli = claude_command(&dir, &format!("http://{}", gateway.public));
        cli.args(["-p", "Reply with OK."]);
        let reply = async {
            loop {
                if let Command::Infer { id, .. } = worker.receive().await {
                    worker
                        .send(Report::Failed {
                            id: Some(id),
                            message: "Fixture token limit".into(),
                            retryable: false,
                            checkpoint: false,
                            engine_error: Some(EngineError {
                                status: 400,
                                category: Some(CONTEXT_LENGTH_EXCEEDED.into()),
                                param: Some("input_tokens".into()),
                            }),
                        })
                        .await;
                }
            }
        };
        let result = tokio::select! {
            result = cli.output() => result.unwrap(),
            _ = reply => unreachable!(),
        };
        assert!(!result.status.success());
        let output = [result.stdout, result.stderr].concat();
        let output = String::from_utf8_lossy(&output);
        assert!(
            output.to_ascii_lowercase().contains("prompt is too long"),
            "{output}"
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires the local Claude Code and OpenCode executables and loopback networking"]
async fn real_claude_and_opencode_complete_tool_round_trips() {
    use inferic_protocol::InferenceApi;
    const VALUE: &str = "INFERIC_LOCAL_TOOL_FIXTURE";
    for api in [InferenceApi::Messages, InferenceApi::ChatCompletions] {
        tokio::time::timeout(Duration::from_secs(30), async {
            let dir = TestDir::new();
            let app = app(&dir);
            let gateway = LoopbackGateway::start(&app).await;
            let mut worker = gateway.start_worker(&app).await.wire;
            let path = dir.0.join("fixture.txt");
            tokio::fs::write(&path, VALUE).await.unwrap();
            let origin = format!("http://{}", gateway.public);
            let mut cli = if api == InferenceApi::Messages {
                let mut cli = claude_command(&dir, &origin);
                cli.args(["--allowedTools", "Read", "-p"]);
                cli
            } else {
                let mut cli = tokio::process::Command::new("opencode");
                cli.args(["run", "--standalone"])
                    .env("INFERIC_API_KEY", TOKEN)
                    .env("OPENCODE_DISABLE_MODELS_FETCH", "1")
                    .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
                    .env("OPENCODE_CONFIG_CONTENT", json!({
                        "model":"inferic/inferic",
                        "providers":{"inferic":{
                            "name":"Inferic","env":["INFERIC_API_KEY"],"package":"@opencode/ai/providers/openai-compatible",
                            "settings":{"baseURL":format!("{origin}/v1")},
                            "models":{"inferic":{"name":"Inferic","capabilities":{"tools":true},"limit":{"context":262144,"output":32768}}}
                        }},
                        "small_model":"inferic/inferic"
                    }).to_string());
                for folder in ["DATA", "CACHE", "CONFIG", "STATE"] {
                    cli.env(format!("XDG_{folder}_HOME"), dir.0.join(folder));
                }
                cli
            };
            const PROMPT: &str = "Read fixture.txt and reply with the result.";
            let child = cli.arg(PROMPT).current_dir(&dir.0).kill_on_drop(true)
                .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
                .spawn().unwrap();
            let saw_result = std::cell::Cell::new(false);
            let reply = async {
                loop {
                    let command = worker.receive().await;
                    if matches!(command, Command::Completed { .. } | Command::Cancel { .. }) {
                        continue;
                    }
                    let Command::Infer { id, api: dispatched, request: Some(request), .. } =
                        command else { panic!("expected client request"); };
                    if dispatched == InferenceApi::CountTokens {
                        worker.frame(id, None, vec![json!({"type":"inferic.messages.counted","input_tokens":123})]).await;
                        continue;
                    }
                    assert_eq!(dispatched, api);
                    let messages = request["messages"].to_string();
                    let tool = if api == InferenceApi::Messages { "Read" } else { "read" };
                    let has_tool = request["tools"].to_string().contains(&format!("\"{tool}\""));
                    let answered = messages.contains(VALUE);
                    saw_result.set(saw_result.get() || answered);
                    let call = has_tool && messages.contains(PROMPT) && !answered;
                    let answer = if answered { VALUE } else { "Inferic fixture" };
                    let (events, terminal) = if api == InferenceApi::Messages {
                        let (block, delta, stop) = if call {
                            (json!({"type":"tool_use","id":"toolu_fixture","name":tool,"input":{}}),
                             json!({"type":"input_json_delta","partial_json":json!({"file_path":path}).to_string()}), "tool_use")
                        } else {
                            (json!({"type":"text","text":""}),json!({"type":"text_delta","text":answer}),"end_turn")
                        };
                        let usage = json!({"input_tokens":123,"output_tokens":3});
                        (vec![
                            json!({"type":"message_start","message":{"type":"message","id":"msg_fixture","model":"inferic","role":"assistant","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":123,"output_tokens":0}}}),
                            json!({"type":"content_block_start","index":0,"content_block":block}),
                            json!({"type":"content_block_delta","index":0,"delta":delta}),
                        ], vec![
                            json!({"type":"content_block_stop","index":0}),
                            json!({"type":"message_delta","delta":{"stop_reason":stop,"stop_sequence":null},"usage":usage}),
                            json!({"type":"inferic.messages.completed","stop_reason":stop,"usage":usage}),
                        ])
                    } else {
                        let (delta, stop) = if call {
                            (json!({"tool_calls":[{"id":"call_fixture","index":0,"type":"function",
                                "function":{"name":tool,"arguments":json!({"path":path}).to_string()}}]}), "tool_calls")
                        } else {
                            (json!({"content":answer}), "stop")
                        };
                        let event = |delta: Value, finish: Value| json!({"object":"chat.completion.chunk","choices":[{"index":0,"delta":delta,"finish_reason":finish}]});
                        (vec![event(json!({"role":"assistant"}), Value::Null),event(delta, json!(stop))], vec![
                            json!({"type":"inferic.chat.completed","finish_reason":stop,"usage":{"prompt_tokens":123,"completion_tokens":3,"total_tokens":126}}),
                        ])
                    };
                    worker.frame(id, Some(chunk(vec![1], answer)), events).await;
                    worker.frame(id, None, terminal).await;
                }
            };
            let result = tokio::select! {
                output = child.wait_with_output() => output.unwrap(),
                _ = reply => unreachable!(),
            };
            assert!(result.status.success(), "CLI stderr: {}", String::from_utf8_lossy(&result.stderr));
            assert!(saw_result.get());
            assert!(String::from_utf8_lossy(&result.stdout).contains(VALUE));
        }).await.unwrap();
    }
}

fn attempt(id: Uuid, attempt: u32, message: Report) -> Report {
    Report::Attempt {
        id,
        attempt,
        message: Box::new(message),
    }
}

#[tokio::test]
#[ignore = "requires the local Codex executable and loopback network access"]
async fn codex_exec_survives_loopback_worker_engine_restart_after_socket_loss() {
    tokio::time::timeout(Duration::from_secs(35), async {
        let dir = TestDir::new();
        let app = app(&dir);
        let gateway = LoopbackGateway::start(&app).await;
        let RunningWorker { wire: mut worker, id: worker_id, runner, lifecycle } =
            gateway.start_worker(&app).await;

        let codex = codex_command(&dir, gateway.public)
            .await
            .args(["--json", "Reply with Loopback recovery works."])
            .spawn()
            .unwrap();
        let Command::Infer { id, attempt: 1, .. } = worker.receive().await else {
            panic!("expected the initial Codex inference");
        };
        let first = || {
            attempt(
                id,
                1,
                Report::Frame {
                    id,
                    ordinal: 0,
                    pending: pending(
                        Some(chunk(vec![1], "Loopback ")),
                        vec![
                            json!({"type": "response.created", "response": {"id": "first", "created_at": 42}}),
                            json!({"type": "response.output_item.added", "output_index": 0, "item": {
                                "type": "message", "id": "first", "role": "assistant", "status": "in_progress", "content": []
                            }}),
                            text_delta("Loopback "),
                        ],
                    ),
                },
            )
        };
        worker.send_reliable(first()).await;
        worker.socket.close(None).await.unwrap();
        gateway.wait_for_worker_state("reconnecting").await;
        worker.socket = LoopbackWorker::connect(gateway.public, worker_id, Some(runner)).await;
        worker
            .send(Report::Reliable {
                sequence: 1,
                message: Box::new(first()),
            })
            .await;
        worker.send_reliable(Report::EngineRecovering).await;
        gateway.wait_for_worker_state("engine_recovering").await;
        assert!(matches!(worker.receive().await, Command::Cancel { id: cancelled } if cancelled == id));
        worker.ready().await;
        let Command::Infer {
            id: retried,
            attempt: 2,
            resume_output_tokens,
            tail,
            ..
        } = worker.receive().await
        else {
            panic!("expected a retry on the recovered engine");
        };
        assert_eq!(retried, id);
        assert_eq!(resume_output_tokens, 1);
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].frame.chunk.as_ref().unwrap().tokens, vec![1]);

        // A terminal report from the fenced attempt must not end the live turn.
        worker
            .send_reliable(attempt(
                id,
                1,
                Report::Failed {
                    id: Some(id),
                    message: "STALE ATTEMPT".into(),
                    retryable: false,
                    checkpoint: false,
                    engine_error: None,
                },
            ))
            .await;
        worker
            .send_reliable(attempt(
                id,
                2,
                Report::Frame {
                    id,
                    ordinal: 1,
                    pending: pending(
                        Some(chunk(vec![2], "recovery works.")),
                        vec![text_delta("recovery works.")],
                    ),
                },
            ))
            .await;
        let item = json!({"type": "message", "id": "second", "role": "assistant", "status": "completed",
            "content": [{"type": "output_text", "text": "Loopback recovery works.", "annotations": []}]});
        worker
            .send_reliable(attempt(
                id,
                2,
                Report::Frame {
                    id,
                    ordinal: 2,
                    pending: pending(None, vec![
                        json!({"type": "response.output_item.done", "output_index": 0, "item": item}),
                        json!({"type": "response.completed", "response": {"id": "second", "output": [item],
                            "usage": {"input_tokens": 10, "output_tokens": 2, "total_tokens": 12}}}),
                    ]),
                },
            ))
            .await;
        assert!(matches!(worker.receive().await, Command::Completed { id: completed } if completed == id));
        let output = codex.wait_with_output().await.unwrap();
        assert!(
            output.status.success(),
            "Codex stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let events: Vec<Value> = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(events.iter().filter(|event| event["type"] == "turn.completed").count(), 1);
        assert!(events.iter().any(|event| event["type"] == "item.completed"
            && event["item"]["text"] == "Loopback recovery works."));

        let history = gateway.get(&format!("/api/requests?response_id={}", response_id(id))).await;
        assert_eq!(history["total"], 1);
        assert_eq!(history["requests"][0]["outcome"], "Completed");
        assert_eq!(history["requests"][0]["recoveries"], 1);
        let timeline = gateway.get(&format!("/api/requests/{id}/timeline")).await;
        let entries = timeline["entries"].as_array().unwrap();
        assert!(entries.iter().any(|event| event["kind"] == "dispatched" && event["attempt"] == 1));
        assert!(entries.iter().any(|event| event["kind"] == "retried" && event["attempt"] == 2));
        assert!(entries.iter().any(|event| event["code"] == "worker_reconnect"));
        assert_eq!(entries.last().unwrap()["code"], "completed");
        let costs = gateway.get("/api/costs?days=1").await;
        let key = app.store.authenticate_api_key(TOKEN).unwrap().unwrap();
        assert_eq!(costs["inference"]["completed"], 1);
        assert_eq!(costs["keys"][key]["completed"], 1);

        gateway.pause().await;
        assert_eq!(lifecycle.await.unwrap().unwrap(), "Worker released after gateway pause");
    })
    .await
    .expect("loopback Gateway and Codex should finish the recovery fixture");
}

struct SseReader {
    response: reqwest::Response,
    buffered: Vec<u8>,
}

impl SseReader {
    fn new(response: reqwest::Response) -> Self {
        Self {
            response,
            buffered: Vec::new(),
        }
    }

    async fn next(&mut self) -> Option<(u64, Value)> {
        loop {
            if let Some(end) = self.buffered.windows(2).position(|bytes| bytes == b"\n\n") {
                let frame: Vec<_> = self.buffered.drain(..end + 2).collect();
                if let Some(event) = sse_data(&frame).into_iter().next() {
                    let frame = std::str::from_utf8(&frame).unwrap();
                    let id = frame
                        .lines()
                        .find_map(|line| line.strip_prefix("id: "))
                        .unwrap();
                    return Some((id.parse().unwrap(), event));
                }
            } else {
                self.buffered.extend(self.response.chunk().await.unwrap()?);
            }
        }
    }
}

#[tokio::test]
#[ignore = "requires loopback networking"]
async fn client_reconnects_during_checkpoint_pressure_while_gateway_drains() {
    tokio::time::timeout(Duration::from_secs(12), async {
        let dir = TestDir::new();
        let app = app(&dir);
        let gateway = LoopbackGateway::start(&app).await;
        let RunningWorker {
            wire: mut worker,
            lifecycle,
            ..
        } = gateway.start_worker(&app).await;
        let endpoint = format!("http://{}/v1/responses", gateway.public);
        let start = || {
            gateway
                .client
                .post(&endpoint)
                .bearer_auth(TOKEN)
                .header("inferic-resume", "true")
                .header("inferic-checkpoint-policy", "recompute")
                .json(&json!({"model": "inferic", "stream": true, "input": "fixture"}))
        };
        let response = start().send().await.unwrap().error_for_status().unwrap();
        let response_id = response.headers()["inferic-response-id"]
            .to_str()
            .unwrap()
            .to_owned();
        let mut original = SseReader::new(response);
        let Command::Infer {
            id,
            attempt: 1,
            checkpoint_policy: Policy::Recompute,
            ..
        } = worker.receive().await
        else {
            panic!("expected an inference using the client's checkpoint policy");
        };
        let prefix = pending(Some(chunk(vec![1], "first")), vec![text_delta("first")]);
        let bytes = prefix.bytes;
        worker
            .send_reliable(attempt(
                id,
                1,
                Report::Frame {
                    id,
                    ordinal: 0,
                    pending: prefix,
                },
            ))
            .await;
        let (cursor, first) = original.next().await.unwrap();
        assert_eq!(cursor, 1);
        assert_eq!(first["delta"], "first");
        let resume = || {
            gateway
                .client
                .get(format!("{endpoint}/{response_id}/events"))
                .bearer_auth(TOKEN)
                .header("last-event-id", cursor.to_string())
        };
        assert_eq!(
            resume().send().await.unwrap().status(),
            StatusCode::CONFLICT
        );
        drop(original);

        worker
            .send_reliable(attempt(
                id,
                1,
                Report::RequestWait {
                    id,
                    kind: WaitKind::CheckpointCredits,
                    active: true,
                },
            ))
            .await;
        worker
            .send_reliable(attempt(
                id,
                1,
                Report::CheckpointMeasurement {
                    id,
                    pressure: Pressure {
                        buffered_bytes: bytes as u64,
                        high_water_bytes: bytes as u64,
                        credit_wait_ms: 250,
                        retries: 1,
                        ..Default::default()
                    },
                    recovery: Some(Recovery {
                        decision: Some(Decision::RecomputeRequested),
                        ..Default::default()
                    }),
                },
            ))
            .await;
        gateway.pause().await;
        assert_eq!(
            start().send().await.unwrap().status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        let status = gateway.get("/api/status").await;
        assert_eq!(status["requests"], 1);
        assert_eq!(status["worker"]["state"], "ready");
        assert!(!lifecycle.is_finished());

        let mut resumed = loop {
            let response = resume().send().await.unwrap();
            if response.status() == StatusCode::CONFLICT {
                tokio::time::sleep(Duration::from_millis(20)).await;
                continue;
            }
            assert_eq!(response.status(), StatusCode::OK);
            assert_eq!(response.headers()["inferic-response-id"], response_id);
            break SseReader::new(response);
        };
        worker
            .send_reliable(attempt(
                id,
                1,
                Report::BatchSaved {
                    id,
                    batch: CheckpointBatch {
                        first: 0,
                        end: 1,
                        object: CheckpointObject {
                            key: "fixture".into(),
                            bytes,
                            sha256: "a".repeat(64),
                        },
                    },
                },
            ))
            .await;
        worker
            .send_reliable(attempt(
                id,
                1,
                Report::RequestWait {
                    id,
                    kind: WaitKind::CheckpointCredits,
                    active: false,
                },
            ))
            .await;
        worker.send_reliable(attempt(id, 1, Report::Frame {
            id, ordinal: 1,
            pending: pending(None, vec![
                json!({"type": "response.completed", "response": {"id": "fixture", "output": []}}),
            ]),
        })).await;
        let (last, completed) = resumed.next().await.unwrap();
        assert_eq!(last, 2);
        assert_eq!(completed["type"], "response.completed");
        assert_eq!(completed["response"]["id"], response_id);
        assert!(resumed.next().await.is_none());
        assert_eq!(
            lifecycle.await.unwrap().unwrap(),
            "Worker released after gateway pause"
        );
        let timeline = gateway.get(&format!("/api/requests/{id}/timeline")).await;
        let entries = timeline["entries"].as_array().unwrap();
        let wait: Vec<_> = entries
            .iter()
            .filter(|event| event["code"] == "checkpoint_credits")
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        assert_eq!(wait, ["wait_started", "wait_ended"]);
        assert!(
            entries
                .iter()
                .any(|event| event["kind"] == "checkpoint_saved")
        );
        assert_eq!(
            timeline["checkpoints"][0]["pressure"]["credit_wait_ms"],
            250
        );
        assert_eq!(
            timeline["checkpoints"][0]["recovery"]["decision"],
            "recompute_requested"
        );
    })
    .await
    .expect("client should reconnect and finish with the gateway paused");
}

#[tokio::test]
#[ignore = "requires loopback networking"]
async fn cold_start_attribution_excludes_followers_schedule_and_replacement() {
    tokio::time::timeout(Duration::from_secs(12), async {
        for scheduled in [false, true] {
            let dir = TestDir::new();
            let app = app(&dir);
            if scheduled {
                let utc = jiff::Timestamp::now().to_zoned(jiff::tz::TimeZone::UTC);
                let hour = utc.hour();
                let schedule: crate::warm_schedule::ScheduleSettings = serde_json::from_value(json!({
                    "enabled": true, "timezone": "UTC", "weekdays": [1,2,3,4,5,6,7],
                    "start": format!("{:02}:00", (hour + 23) % 24),
                    "end": format!("{:02}:00", (hour + 1) % 24),
                })).unwrap();
                *app.warm_schedule.lock().unwrap() = schedule.build().unwrap();
                assert!(app.scheduled_worker());
            }
            let gateway = LoopbackGateway::start(&app).await;
            let response = || gateway.client.post(format!("http://{}/v1/responses", gateway.public))
                .bearer_auth(TOKEN).json(&json!({"model":"inferic","stream":true,"input":"fixture"}));
            let first = response().send().await.unwrap().error_for_status().unwrap();
            let second = response().send().await.unwrap().error_for_status().unwrap();
            let first_id = crate::store::timelines::parse_response_id(
                first.headers()["inferic-response-id"].to_str().unwrap(),
            ).unwrap();
            let offer = inferic_provider::Offer {
                project_id: "fixture".into(), region: "loopback".into(), platform: "fixture".into(),
                preset: "fixture".into(), gpu: "fixture".into(), count: 1, vram_gb_per_gpu: 141,
                gpu_hour_microusd: 3_600_000,
            };
            for replacement in [false, true] {
                let (reports, mut events) = tokio::sync::mpsc::unbounded_channel();
                let record = runtime::tests::open_loopback_launch(&app, &offer, reports).await;
                app.slot.lock().unwrap().as_mut().unwrap().token = TOKEN.into();
                let mut wire = LoopbackWorker::new(LoopbackWorker::connect(gateway.public, record.id, None).await);
                assert!(matches!(wire.receive().await, Command::Artifacts { .. }));
                wire.ready().await;
                let Some(super::SlotEvent::Connected(ready)) = events.recv().await else {
                    panic!("expected worker readiness");
                };
                app.ready.send_replace(Some(ready));
                for _ in 0..2 {
                    let command = wire.receive().await;
                    let expected_attempt = if replacement { 2 } else { 1 };
                    assert!(matches!(command, Command::Infer { attempt, .. } if attempt == expected_attempt));
                }
                let flagged = gateway.get("/api/requests?trigger=yes").await;
                if scheduled {
                    assert_eq!(flagged["total"], 0);
                } else {
                    assert_eq!(flagged["total"], 1);
                    assert_eq!(flagged["requests"][0]["id"], first_id.to_string());
                }
                wire.disconnect(events).await;
                app.slot.lock().unwrap().take();
            }
            drop((first, second));
        }
    })
    .await
    .expect("LoopbackWorker should exercise cold-start attribution");
}

#[tokio::test]
#[ignore = "requires loopback networking"]
async fn worker_resources_survive_release_and_gateway_restart() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let dir = TestDir::new();
        let app = app(&dir);
        let gateway = LoopbackGateway::start(&app).await;
        let RunningWorker {
            wire: mut worker,
            id,
            lifecycle,
            ..
        } = gateway.start_worker(&app).await;
        let resources = |cpu| Report::Resources {
            sample: inferic_protocol::WorkerResources {
                cpu_percent: Some(cpu),
                gpu_percent: Some(84.0),
                ram_used_bytes: Some(14 << 30),
                ram_total_bytes: Some(224 << 30),
                vram_used_bytes: Some(40 << 30),
                vram_total_bytes: Some(180 << 30),
                output_tokens_per_second: Some(51.0),
                prefill_tokens_per_second: None,
                prompt_tokens_per_second: None,
                kv_cache_percent: None,
                engine: None,
            },
        };
        let path = format!("/api/workers/{id}/resources");
        for (number, cpu) in [21.0, 37.0].into_iter().enumerate() {
            worker.send(resources(cpu)).await;
            while gateway.get(&path).await.as_array().unwrap().len() <= number {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        gateway.pause().await;
        lifecycle.await.unwrap().unwrap();
        app.store
            .worker_releasing(id, "fixture ended", crate::store::WorkerEnd::Released)
            .unwrap();
        app.store.finish_spot_worker(id).unwrap();
        let saved = gateway.get(&path).await;
        assert_eq!(saved[0]["cpu_percent"], 21.0);
        assert_eq!(saved[1]["cpu_percent"], 37.0);
        assert_eq!(saved[1]["gpu_percent"], 84.0);
        assert_eq!(saved[1]["ram_used_bytes"], 14_u64 << 30);
        assert_eq!(saved[1]["vram_used_bytes"], 40_u64 << 30);
        assert!(saved[1].get("output_tokens_per_second").is_none());
        assert_eq!(
            gateway.get(&format!("/api/workers/{id}")).await["worker"]["state"],
            "released"
        );

        drop((worker, gateway, app));
        let reopened = crate::store::Store::open(&dir.0.join("fixture.sqlite")).unwrap();
        let restarted = super::app_with_store(reopened);
        let gateway = LoopbackGateway::start(&restarted).await;
        assert_eq!(gateway.get(&path).await, saved);
        assert_eq!(gateway.get(&format!("{path}?minutes=1")).await, saved);
        let history = gateway.get(&format!("{path}?minutes=1&summary=true")).await;
        assert_eq!(history["samples"], saved);
        assert_eq!(history["means"]["cpu_percent"], 29.0);
        assert_eq!(history["means"]["gpu_percent"], 84.0);
    })
    .await
    .expect("LoopbackWorker telemetry should survive release and restart");
}

#[tokio::test]
#[ignore = "requires the OpenAI Python SDK and loopback network access"]
async fn real_chat_sdk_reads_json_and_sse() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let dir = TestDir::new();
        let app = app(&dir);
        let gateway = LoopbackGateway::start(&app).await;
        let mut worker = gateway.start_worker(&app).await;
        let python = std::env::var_os("INFERIC_TEST_PYTHON").unwrap_or_else(|| "python3".into());
        let sdk = tokio::process::Command::new(python)
            .arg("-c")
            .arg(r#"
import sys
import openai

with openai.OpenAI(base_url=sys.argv[1], api_key=sys.argv[2], max_retries=0,
                   http_client=openai.DefaultHttpxClient(trust_env=False)) as client:
    params = {"model": "inferic", "messages": [{"role": "user", "content": "Say hello."}]}
    response = client.chat.completions.create(**params)
    assert response.choices[0].message.content == "Hello"
    assert response.choices[0].finish_reason == "stop"
    assert response.usage.completion_tokens == 1
    with client.chat.completions.create(**params, stream=True, stream_options={"include_usage": True}) as reply:
        role, text, usage = list(reply)
    assert role.choices[0].delta.role == "assistant"
    assert text.choices[0].delta.content == "Hello"
    assert text.choices[0].finish_reason == "stop"
    assert usage.choices == [] and usage.usage.completion_tokens == 1
    assert role.id == text.id == usage.id
"#)
            .arg(format!("http://{}/v1", gateway.public))
            .arg(TOKEN)
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let client = async move {
            let output = sdk.wait_with_output().await.unwrap();
            assert!(output.status.success(), "SDK stderr: {}", String::from_utf8_lossy(&output.stderr));
            let direct = gateway.client
                .post(format!("http://{}/v1/chat/completions", gateway.public))
                .bearer_auth(TOKEN)
                .json(&json!({"model":"inferic","stream":true,"messages":[{"role":"user","content":"Say hello."}]}))
                .send().await.unwrap().error_for_status().unwrap().text().await.unwrap();
            assert!(direct.contains("data: [DONE]"));
            assert!(!direct.contains(r#""usage":"#));
            assert_eq!(direct.matches("Hello").count(), 1);
        };
        let serve = async {
            for _ in 0..3 {
                let Command::Infer { id, api: inferic_protocol::InferenceApi::ChatCompletions, .. } = worker.wire.receive().await else {
                    panic!("expected Chat Completions dispatch");
                };
                let delta = |delta: Value, finish_reason: Value| json!({
                    "id":"engine-id", "object":"chat.completion.chunk", "created":1, "model":"inferic",
                    "choices":[{"index":0,"delta":delta,"finish_reason":finish_reason}]
                });
                worker.wire.frame(id, Some(chunk(vec![1], "Hello")), vec![
                    delta(json!({"role":"assistant","content":""}), Value::Null),
                    delta(json!({"content":"Hello"}), json!("stop")),
                ]).await;
                worker.wire.frame(id, None, vec![json!({
                    "type":"inferic.chat.completed","finish_reason":"stop",
                    "usage":{"prompt_tokens":4,"completion_tokens":1,"total_tokens":5}
                })]).await;
                assert!(matches!(worker.wire.receive().await, Command::Completed { id: completed } if completed == id));
            }
        };
        tokio::join!(client, serve);
    }).await.unwrap();
}

#[tokio::test]
#[ignore = "requires loopback networking"]
async fn idle_drain_publishes_completed_session_kv_for_the_next_worker() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let dir = TestDir::new();
        let app = app(&dir);
        *app.idle_secs.lock().unwrap() = 1;
        let gateway = LoopbackGateway::start(&app).await;
        let mut old = gateway.start_worker(&app).await;
        assert!(matches!(old.wire.receive().await, Command::IdleDrain));
        let snapshot = Uuid::new_v4();
        let session = "c".repeat(64);
        let compatibility = "d".repeat(64);
        let files = ["a", "b"]
            .into_iter()
            .enumerate()
            .map(|(group, digest)| {
                let sha256 = digest.repeat(64);
                inferic_protocol::GpuFile {
                    path: format!("layout_r0/abc/de_g{group}/{sha256}.bin"),
                    object: CheckpointObject {
                        key: format!("checkpoints/{}/{snapshot}/{}/{sha256}", app.owner, old.id),
                        bytes: 55_705_600,
                        sha256,
                    },
                }
            })
            .collect::<Vec<_>>();
        let oversized_session = "e".repeat(64);
        let mut oversized_files = files.clone();
        oversized_files[0].object.bytes = inferic_protocol::GPU_CACHE_BLOCK_LIMIT + 1;
        old.wire
            .send(Report::SessionSnapshots {
                snapshots: vec![inferic_protocol::SessionSnapshot {
                    id: snapshot,
                    session: oversized_session.clone(),
                    compatibility: compatibility.clone(),
                    expires: 0,
                    gpu: inferic_protocol::GpuCheckpoint {
                        worker: old.id,
                        files: oversized_files,
                    },
                }],
            })
            .await;
        let registration = inferic_protocol::HandoffRegistration {
            handoff: inferic_protocol::Handoff::NoActiveRequests,
            sessions: vec![inferic_protocol::SessionSnapshot {
                id: snapshot,
                session: session.clone(),
                compatibility: compatibility.clone(),
                expires: 0,
                gpu: inferic_protocol::GpuCheckpoint {
                    worker: old.id,
                    files,
                },
            }],
        };
        let publish = |registration: &inferic_protocol::HandoffRegistration| {
            gateway
                .client
                .post(format!(
                    "http://{}/worker/{}/handoff",
                    gateway.public, old.id
                ))
                .bearer_auth(TOKEN)
                .json(registration)
        };
        let mut malformed = registration.sessions[0].clone();
        malformed.gpu.files[0].object.bytes = inferic_protocol::GPU_CACHE_BLOCK_LIMIT + 1;
        let rejected = publish(&inferic_protocol::HandoffRegistration {
            handoff: inferic_protocol::Handoff::NoActiveRequests,
            sessions: vec![malformed],
        })
        .send()
        .await
        .unwrap();
        assert_eq!(rejected.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(
            rejected
                .headers()
                .contains_key(inferic_protocol::HANDOFF_SESSION_ERROR_HEADER)
        );
        assert!(!app.handoff_receipts.lock().unwrap().contains_key(&old.id));

        let database = rusqlite::Connection::open(dir.0.join("fixture.sqlite")).unwrap();
        database
            .execute_batch(
                "CREATE TRIGGER reject_snapshot BEFORE INSERT ON session_checkpoints
             BEGIN SELECT RAISE(FAIL, 'fixture write failure'); END;",
            )
            .unwrap();
        let unavailable = publish(&registration).send().await.unwrap();
        assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(
            unavailable
                .headers()
                .contains_key(inferic_protocol::HANDOFF_SESSION_ERROR_HEADER)
        );
        assert!(!app.handoff_receipts.lock().unwrap().contains_key(&old.id));
        assert!(app.draining.lock().unwrap().contains_key(&old.id));
        assert!(
            app.store
                .session_snapshots(Some(&session), Uuid::new_v4(), &compatibility)
                .unwrap()
                .is_empty()
        );

        database
            .execute_batch("DROP TRIGGER reject_snapshot")
            .unwrap();
        assert_eq!(
            publish(&registration).send().await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            publish(&registration).send().await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            old.lifecycle.await.unwrap().unwrap(),
            "Worker reached the idle timeout"
        );
        loop {
            let available = app
                .store
                .session_snapshots(Some(&session), Uuid::new_v4(), &compatibility)
                .unwrap();
            if let Some(saved) = available.first() {
                assert_eq!(saved.id, snapshot);
                assert_eq!(saved.gpu.files.len(), 2);
                assert!(saved.expires > crate::store::now());
                assert!(
                    app.store
                        .session_snapshots(Some(&oversized_session), Uuid::new_v4(), &compatibility)
                        .unwrap()
                        .is_empty()
                );
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

fn handoff_manifest(app: &Shared, worker: Uuid) -> inferic_protocol::GpuCheckpoint {
    let sha256 = "a".repeat(64);
    let key = format!("checkpoints/{}/{worker}/{worker}/{sha256}", app.owner);
    app.checkpoint_keys
        .lock()
        .unwrap()
        .get_mut(&worker)
        .unwrap()
        .keys
        .insert(key.clone());
    inferic_protocol::GpuCheckpoint {
        worker,
        files: vec![inferic_protocol::GpuFile {
            path: format!("layout_r0/abc/de_g0/{sha256}.bin"),
            object: CheckpointObject {
                key,
                bytes: 42,
                sha256,
            },
        }],
    }
}

#[tokio::test]
#[ignore = "requires loopback networking"]
async fn checkpoint_handoff_survives_socket_loss_and_acknowledgment_retry() {
    tokio::time::timeout(Duration::from_secs(8), async {
        let dir = TestDir::new();
        let app = app(&dir);
        let gateway = LoopbackGateway::start(&app).await;
        let mut old = gateway.start_worker(&app).await;
        let mut reply = SseReader::new(gateway.client
            .post(format!("http://{}/v1/responses", gateway.public))
            .bearer_auth(TOKEN).header("inferic-resume", "true")
            .json(&json!({"model":"inferic","input":"fixture","stream":true}))
            .send().await.unwrap().error_for_status().unwrap());
        let Command::Infer { id, .. } = old.wire.receive().await else {
            panic!("request must reach the old worker");
        };
        old.wire.frame(id, Some(chunk(vec![1], "first")), vec![text_delta("first")]).await;
        assert_eq!(reply.next().await.unwrap().1["delta"], "first");
        old.wire.send(Report::Preempting).await;
        assert_eq!(old.lifecycle.await.unwrap().unwrap(), "preempting");
        let commit = |handoff: &inferic_protocol::Handoff| gateway.client
            .post(format!("http://{}/worker/{}/handoff", gateway.public, old.id))
            .bearer_auth(TOKEN).json(&json!({"handoff": handoff}));
        assert_eq!(commit(&inferic_protocol::Handoff::NoActiveRequests).send().await.unwrap().status(), StatusCode::CONFLICT);
        let mut gpu = handoff_manifest(&app, old.id);
        gpu.files[0].object.key.push('x');
        assert_eq!(commit(&inferic_protocol::Handoff::Checkpoint { gpu }).send().await.unwrap().status(), StatusCode::BAD_REQUEST);
        let gpu = handoff_manifest(&app, old.id);
        let handoff = inferic_protocol::Handoff::Checkpoint { gpu };
        drop(old.wire);
        assert_eq!(commit(&handoff).send().await.unwrap().status(), StatusCode::NO_CONTENT);
        assert_eq!(commit(&handoff).send().await.unwrap().status(), StatusCode::NO_CONTENT);
        let mut new = gateway.start_worker(&app).await;
        let Command::Infer { id: resumed, attempt: 2, gpu: Some(snapshot), .. } = new.wire.receive().await else {
            panic!("replacement must receive the registered checkpoint");
        };
        assert_eq!(resumed, id);
        assert_eq!(snapshot.worker, old.id);
        new.wire.send(Report::Frame {
            id,
            ordinal: 1,
            pending: pending(None, vec![json!({"type":"response.completed","response":{"status":"completed","output":[]}})]),
        }).await;
        assert_eq!(reply.next().await.unwrap().1["type"], "response.completed");
    }).await.unwrap();
}

#[tokio::test]
#[ignore = "requires loopback networking"]
async fn planned_migration_keeps_streaming_then_resumes_with_the_old_gpu_checkpoint() {
    tokio::time::timeout(Duration::from_secs(12), async {
        let dir = TestDir::new();
        let app = app(&dir);
        let gateway = LoopbackGateway::start(&app).await;
        let RunningWorker {
            wire: mut old,
            id: old_id,
            lifecycle,
            ..
        } = gateway.start_worker(&app).await;
        let endpoint = format!("http://{}/v1/responses", gateway.public);
        let prompt = || {
            gateway
                .client
                .post(&endpoint)
                .bearer_auth(TOKEN)
                .header("inferic-resume", "true")
                .json(&json!({"model":"inferic","input":"fixture","stream":true}))
        };
        let mut recovering =
            SseReader::new(prompt().send().await.unwrap().error_for_status().unwrap());
        let Command::Infer { id, attempt: 1, .. } = old.receive().await else {
            panic!("first request must reach the serving worker");
        };
        old.frame(id, Some(chunk(vec![1], "first")), vec![text_delta("first")])
            .await;
        assert_eq!(recovering.next().await.unwrap().1["delta"], "first");

        let (new_id, replacement) = runtime::tests::start_loopback_replacement(&app, old_id).await;
        let mut new = LoopbackWorker::new(
            LoopbackWorker::connect(gateway.public, new_id, Some(Uuid::new_v4())).await,
        );
        assert!(matches!(new.receive().await, Command::Artifacts { .. }));
        let mut finishing =
            SseReader::new(prompt().send().await.unwrap().error_for_status().unwrap());
        let Command::Infer {
            id: finishing_id,
            attempt: 1,
            ..
        } = old.receive().await
        else {
            panic!("a request during replacement startup must reach the old worker");
        };

        new.ready().await;
        assert!(matches!(old.receive().await, Command::PlannedDrain));
        assert_eq!(lifecycle.await.unwrap().unwrap(), "migrated");
        let mut fresh = SseReader::new(prompt().send().await.unwrap().error_for_status().unwrap());
        let Command::Infer {
            id: fresh_id,
            attempt: 1,
            ..
        } = new.receive().await
        else {
            panic!("a request after cutover must reach the replacement");
        };

        let complete =
            || json!({"type":"response.completed","response":{"status":"completed","output":[]}});
        old.frame(finishing_id, None, vec![complete()]).await;
        assert_eq!(
            finishing.next().await.unwrap().1["type"],
            "response.completed"
        );
        old.send(Report::Handoff {
            gpu: Some(handoff_manifest(&app, old_id)),
        })
        .await;
        let Command::Infer {
            id: resumed,
            attempt: 2,
            gpu: Some(snapshot),
            tail,
            ..
        } = new.receive().await
        else {
            panic!("unfinished inference must resume from the old GPU checkpoint");
        };
        assert_eq!(resumed, id);
        assert_eq!(snapshot.worker, old_id);
        assert_eq!(tail.len(), 1);
        new.send(Report::Frame {
            id,
            ordinal: 1,
            pending: pending(Some(chunk(vec![2], " second")), vec![text_delta(" second")]),
        })
        .await;
        new.send(Report::Frame {
            id,
            ordinal: 2,
            pending: pending(None, vec![complete()]),
        })
        .await;
        assert_eq!(recovering.next().await.unwrap().1["delta"], " second");
        assert_eq!(
            recovering.next().await.unwrap().1["type"],
            "response.completed"
        );
        assert!(recovering.next().await.is_none());
        new.frame(fresh_id, None, vec![complete()]).await;
        assert_eq!(fresh.next().await.unwrap().1["type"], "response.completed");

        replacement.abort();
    })
    .await
    .expect("loopback migration should route both workers and finish every stream");
}
