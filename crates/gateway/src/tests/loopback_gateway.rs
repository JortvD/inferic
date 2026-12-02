use super::{
    Command, LoopbackWorker, Report, Shared, StatusCode, TOKEN, TestDir, Uuid, Value, app, chunk,
    codex_command, json, pending, public_router, text_delta,
};
use crate::{
    admin::dashboard_router, dashboard_auth::Auth, runtime, store::timelines::response_id,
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
}

impl Drop for LoopbackGateway {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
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
        let (record, events) = LoopbackWorker::register(&app);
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
        app.store
            .start_spot_worker(record.id, &record, "loopback", &offer)
            .unwrap();
        let lifecycle = tokio::spawn(runtime::tests::serve_loopback_worker(
            app.clone(),
            record.id,
            events,
        ));
        let runner = Uuid::new_v4();
        let mut worker = LoopbackWorker::new(
            LoopbackWorker::connect(gateway.public, record.id, Some(runner)).await,
        );
        assert!(matches!(worker.receive().await, Command::Artifacts { .. }));
        worker.ready().await;
        gateway.wait_for_worker_state("ready").await;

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
        worker.socket = LoopbackWorker::connect(gateway.public, record.id, Some(runner)).await;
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

        let pause = gateway
            .client
            .post(format!("{}/api/worker/pause", gateway.admin))
            .header(header::ORIGIN, &gateway.admin)
            .header(header::COOKIE, &gateway.cookie)
            .json(&json!({"paused": true}))
            .send()
            .await
            .unwrap();
        assert_eq!(pause.status(), StatusCode::NO_CONTENT);
        assert_eq!(lifecycle.await.unwrap().unwrap(), "Worker released after gateway pause");
    })
    .await
    .expect("loopback Gateway and Codex should finish the recovery fixture");
}
