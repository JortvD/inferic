use super::Config;
use anyhow::{Result, ensure};
use futures::{SinkExt, StreamExt};
use inferic_protocol::{
    Command, HANDOFF_SESSION_ERROR_HEADER, Handoff, HandoffRegistration, HandoffSettings, Report,
    WORKER_COMMAND_LIMIT, WorkerMode,
    control::{ACTIVE_GRACE_SECS, Outbox, PLANNED_DRAIN_HEADER, SESSION_HEADER},
};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, timeout_at},
};
use tokio_tungstenite::{
    connect_async_with_config,
    tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig},
};

const STARTUP_RECONNECT: Duration = Duration::from_secs(60);

pub(super) async fn run(
    config: &Config,
    commands: &mpsc::Sender<Command>,
    outgoing: &mut mpsc::Receiver<Report>,
    notice: &watch::Sender<Option<Instant>>,
    attached: &watch::Sender<bool>,
    draining: &AtomicBool,
) -> Result<()> {
    #[cfg(unix)]
    let mut signal = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let termination = async {
        #[cfg(unix)]
        {
            signal.recv().await;
        }
        #[cfg(not(unix))]
        std::future::pending::<()>().await;
    };
    run_until_termination(
        config,
        commands,
        outgoing,
        notice,
        attached,
        draining,
        termination,
    )
    .await
}

async fn run_until_termination(
    config: &Config,
    commands: &mpsc::Sender<Command>,
    outgoing: &mut mpsc::Receiver<Report>,
    notice: &watch::Sender<Option<Instant>>,
    attached: &watch::Sender<bool>,
    draining: &AtomicBool,
    termination: impl Future<Output = ()>,
) -> Result<()> {
    let inference = config.mode == WorkerMode::Infer;
    let mut phases: Vec<inferic_protocol::WorkerPhase> = Vec::new();
    let mut ready = None;
    let mut benchmark_available = false;
    let mut resources = None;
    let runner = inference.then(uuid::Uuid::new_v4);
    let mut assigned = false;
    let mut applied_commands = 0;
    let mut reports = Outbox::default();
    let mut artifacts_sent = false;
    let mut terminated_at = None;
    let mut preemption_sent = false;
    let mut reconnect = false;
    let mut deadline = Instant::now()
        + if inference {
            STARTUP_RECONNECT
        } else {
            Duration::from_secs(30)
        };
    tokio::pin!(termination);
    loop {
        let connection = connect_worker(config, runner, deadline);
        tokio::pin!(connection);
        let mut connected = loop {
            tokio::select! {
                result = &mut connection => break result?,
                report = outgoing.recv(), if !assigned => {
                    let Some(report) = report else { return Ok(()) };
                    if let Report::Failed { id: None, message, .. } = report {
                        anyhow::bail!("{message}");
                    }
                    if let Some(snapshot) = startup_snapshot(&report) {
                        remember_startup(snapshot, &mut phases, &mut ready, &mut resources, &mut benchmark_available);
                    }
                    if matches!(report, Report::EngineRecovering) {
                        queue_report(&mut reports, report)?;
                    }
                }
                _ = &mut termination, if terminated_at.is_none() => {
                    if !inference || !reconnect {
                        return Ok(());
                    }
                    let received = Instant::now();
                    terminated_at = Some(received);
                    if ready.is_some() || assigned {
                        begin_drain(notice, draining, received);
                    }
                }
            }
        };
        tracing::info!(reconnect, "worker control connection established");
        attached.send_replace(true);
        let session = async {
            if applied_commands > 0 {
                send_report(&mut connected, &Report::ControlAck { sequence: applied_commands }).await?;
            }
            for message in reports.replay() {
                send_control(&mut connected, Message::Text(message.into())).await?;
            }
            if let Some(received) = terminated_at
                && !preemption_sent
            {
                let serving = ready.is_some() || assigned;
                if serving {
                    begin_drain(notice, draining, received);
                }
                announce_preemption(&mut connected, serving).await?;
                preemption_sent = true;
                if !serving {
                    return Ok(());
                }
            }
            if terminated_at.is_none() {
                for update in &phases {
                    send_report(&mut connected, &Report::WorkerPhase { update: update.clone() }).await?;
                }
                if let Some(sample) = resources {
                    send_report(&mut connected, &Report::Resources { sample }).await?;
                }
                if benchmark_available {
                    send_report(&mut connected, &Report::BenchmarkAvailable).await?;
                }
                if let Some((context, engine_capacity)) = ready {
                    send_report(&mut connected, &Report::Ready { context, engine_capacity }).await?;
                }
            }
            let mut ping = tokio::time::interval(Duration::from_secs(15));
            let mut last_read = Instant::now();
            loop {
                tokio::select! {
                    _ = &mut termination, if terminated_at.is_none() => {
                        if !inference {
                            return Ok(());
                        }
                        let received = Instant::now();
                        terminated_at = Some(received);
                        let serving = ready.is_some() || assigned;
                        if serving {
                            begin_drain(notice, draining, received);
                        }
                        announce_preemption(&mut connected, serving).await?;
                        preemption_sent = true;
                        if !serving {
                            return Ok(());
                        }
                    }
                    _ = ping.tick() => {
                        ensure!(last_read.elapsed() < Duration::from_secs(35), "worker controller stopped responding");
                        send_control(&mut connected, Message::Ping(Default::default())).await?;
                    }
                    message = connected.next() => {
                        last_read = Instant::now();
                        match message.transpose()? {
                            Some(Message::Text(message)) => {
                                let (command, sequence) = match serde_json::from_str::<Command>(&message)? {
                                    Command::ControlAck { sequence } if inference => {
                                        ensure!(reports.acknowledge(sequence), "Gateway acknowledged an unsent worker report");
                                        continue;
                                    }
                                    Command::Reliable { sequence, message } if inference => {
                                        if sequence <= applied_commands {
                                            send_report(&mut connected, &Report::ControlAck { sequence: applied_commands }).await?;
                                            continue;
                                        }
                                        ensure!(sequence == applied_commands + 1, "Gateway command replay is out of order");
                                        (*message, Some(sequence))
                                    }
                                    command => (command, None),
                                };
                                let duplicate_artifacts = matches!(command, Command::Artifacts { .. }) && artifacts_sent;
                                if !duplicate_artifacts {
                                    if matches!(command, Command::Artifacts { .. }) { artifacts_sent = true; }
                                    if matches!(command, Command::Infer { .. } | Command::BenchmarkStart { .. }) {
                                        assigned = true;
                                        phases.clear();
                                    }
                                    if matches!(command, Command::PlannedDrain | Command::IdleDrain) {
                                        draining.store(true, Ordering::Release);
                                    }
                                    commands.send(command).await?;
                                }
                                if let Some(sequence) = sequence {
                                    applied_commands = sequence;
                                    send_report(&mut connected, &Report::ControlAck { sequence }).await?;
                                }
                            }
                            Some(Message::Ping(_)) => tokio::time::timeout(Duration::from_secs(5), connected.flush()).await??,
                            Some(Message::Close(_)) | None if inference => anyhow::bail!("gateway WebSocket closed before worker handoff"),
                            Some(Message::Close(_)) | None => return Ok(()),
                            _ => {}
                        }
                    }
                    report = outgoing.recv() => {
                        let Some(report) = report else { return Ok(()) };
                        if terminated_at.is_some() && matches!(report, Report::Ready { .. }) {
                            continue;
                        }
                        let stop = matches!(report, Report::Handoff { .. } | Report::Failed { id: None, .. });
                        if inference
                            && (!assigned || matches!(report, Report::EngineRecovering | Report::Ready { .. } | Report::BenchmarkAvailable))
                            && let Some(snapshot) = startup_snapshot(&report)
                        {
                            remember_startup(snapshot, &mut phases, &mut ready, &mut resources, &mut benchmark_available);
                        }
                        if inference && replayable(&report) {
                            let message = queue_report(&mut reports, report)?;
                            send_control(&mut connected, Message::Text(message.into())).await?;
                        } else {
                            send_report(&mut connected, &report).await?;
                        }
                        if stop { return Ok(()); }
                    }
                }
            }
        }.await;
        attached.send_replace(false);
        match session {
            Err(error)
                if inference
                    && (!draining.load(Ordering::Acquire)
                        || (terminated_at.is_some() && !preemption_sent))
                    && !error.is::<ReplayExhausted>() =>
            {
                tracing::warn!(%error, assigned, "worker control connection lost");
                reconnect = true;
                deadline = Instant::now()
                    + if assigned {
                        Duration::from_secs(ACTIVE_GRACE_SECS)
                    } else {
                        STARTUP_RECONNECT
                    };
            }
            result => return result,
        }
    }
}

fn begin_drain(notice: &watch::Sender<Option<Instant>>, draining: &AtomicBool, received: Instant) {
    draining.store(true, Ordering::Release);
    notice.send_if_modified(|current| {
        if current.is_some() {
            return false;
        }
        *current = Some(received);
        true
    });
}

async fn announce_preemption(socket: &mut ControlSocket, serving: bool) -> Result<()> {
    send_report(socket, &Report::Preempting).await?;
    if !serving {
        send_report(socket, &Report::Handoff { gpu: None }).await?;
    }
    Ok(())
}

pub(super) async fn publish_handoff(
    config: &Config,
    reports: &mpsc::Sender<Report>,
    noticed: Instant,
    mut registration: HandoffRegistration,
) -> Result<()> {
    let client = super::client(false)?;
    let url = format!("{}/worker/{}/handoff", config.origin, config.id);
    let deadline = noticed + Duration::from_secs(HandoffSettings::GATEWAY_TIMEOUT_SECONDS);
    loop {
        let response = client
            .post(&url)
            .bearer_auth(&config.token)
            .json(&registration)
            .timeout(Duration::from_secs(2))
            .send();
        match timeout_at(deadline, response).await {
            Ok(Ok(response)) if response.status().is_success() => return Ok(()),
            Ok(Ok(response)) if response.status() == reqwest::StatusCode::NOT_FOUND => {
                if !registration.sessions.is_empty() {
                    timeout_at(
                        deadline,
                        reports.send(Report::SessionSnapshots {
                            snapshots: registration.sessions,
                        }),
                    )
                    .await??;
                }
                let gpu = match registration.handoff {
                    Handoff::Checkpoint { gpu } => Some(gpu),
                    _ => None,
                };
                timeout_at(deadline, reports.send(Report::Handoff { gpu })).await??;
                return Ok(());
            }
            Ok(Ok(response))
                if !registration.sessions.is_empty()
                    && response
                        .headers()
                        .contains_key(HANDOFF_SESSION_ERROR_HEADER)
                    && (response.status() == reqwest::StatusCode::UNPROCESSABLE_ENTITY
                        || (response.status() == reqwest::StatusCode::SERVICE_UNAVAILABLE
                            && deadline.saturating_duration_since(Instant::now())
                                <= Duration::from_secs(3))) =>
            {
                tracing::warn!(
                    status = %response.status(),
                    "session checkpoints were not registered; submitting the active handoff alone"
                );
                registration.sessions.clear();
                continue;
            }
            Ok(Ok(response))
                if !response.status().is_server_error()
                    && response.status() != reqwest::StatusCode::CONFLICT
                    && response.status() != reqwest::StatusCode::TOO_MANY_REQUESTS =>
            {
                anyhow::bail!(
                    "gateway rejected checkpoint handoff ({})",
                    response.status()
                );
            }
            Err(_) => anyhow::bail!("gateway did not acknowledge checkpoint handoff"),
            _ => {}
        }
        timeout_at(deadline, tokio::time::sleep(Duration::from_millis(250)))
            .await
            .map_err(|_| anyhow::anyhow!("gateway did not acknowledge checkpoint handoff"))?;
    }
}

#[derive(Debug)]
struct ReplayExhausted;

impl std::fmt::Display for ReplayExhausted {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("worker report replay budget exhausted")
    }
}
impl std::error::Error for ReplayExhausted {}

fn queue_report(outbox: &mut Outbox, report: Report) -> Result<String> {
    let sequence = outbox.next();
    let message = serde_json::to_string(&Report::Reliable {
        sequence,
        message: Box::new(report),
    })?;
    if !outbox.push(sequence, message.clone()) {
        anyhow::bail!(ReplayExhausted);
    }
    Ok(message)
}

fn replayable(report: &Report) -> bool {
    matches!(
        report,
        Report::EngineRecovering
            | Report::Attempt { .. }
            | Report::Frame { .. }
            | Report::InputSaved { .. }
            | Report::BatchSaved { .. }
            | Report::CheckpointUsage { .. }
            | Report::Draining { .. }
            | Report::SessionSnapshots { .. }
            | Report::Failed { id: Some(_), .. }
    )
}

type ControlSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect_worker(
    config: &Config,
    runner: Option<uuid::Uuid>,
    deadline: Instant,
) -> Result<ControlSocket> {
    let address = format!(
        "{}/worker/{}/connect",
        config.origin.replacen("https://", "wss://", 1),
        config.id
    );
    let mut delay = Duration::from_secs(1);
    loop {
        let mut request = address.as_str().into_client_request()?;
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {}", config.token).parse()?);
        if let Some(runner) = runner {
            request
                .headers_mut()
                .insert(SESSION_HEADER, runner.to_string().parse()?);
            request
                .headers_mut()
                .insert(PLANNED_DRAIN_HEADER, "1".parse()?);
        }
        let socket_config = WebSocketConfig::default()
            .max_message_size(Some(WORKER_COMMAND_LIMIT))
            .max_frame_size(Some(WORKER_COMMAND_LIMIT));
        let attempt = timeout_at(
            deadline.min(Instant::now() + Duration::from_secs(10)),
            connect_async_with_config(request, Some(socket_config), true),
        )
        .await;
        if let Ok(Ok((socket, _))) = attempt {
            return Ok(socket);
        }
        if let Ok(Err(tokio_tungstenite::tungstenite::Error::Http(response))) = &attempt {
            ensure!(
                response.status() != 401 && response.status() != 403,
                "gateway rejected this worker"
            );
        }
        ensure!(
            Instant::now() < deadline,
            "worker control reconnect window expired"
        );
        tokio::time::sleep_until(deadline.min(Instant::now() + delay)).await;
        delay = (delay * 2).min(Duration::from_secs(5));
    }
}

async fn send_control(socket: &mut ControlSocket, message: Message) -> Result<()> {
    tokio::time::timeout(Duration::from_secs(5), socket.send(message)).await??;
    Ok(())
}

async fn send_report(socket: &mut ControlSocket, report: &Report) -> Result<()> {
    send_control(socket, Message::Text(serde_json::to_string(report)?.into())).await
}

fn startup_snapshot(report: &Report) -> Option<Report> {
    match report {
        Report::WorkerPhase { update } => Some(Report::WorkerPhase {
            update: update.clone(),
        }),
        Report::Resources { sample } => Some(Report::Resources { sample: *sample }),
        Report::Ready {
            context,
            engine_capacity,
        } => Some(Report::Ready {
            context: *context,
            engine_capacity: *engine_capacity,
        }),
        Report::EngineRecovering => Some(Report::EngineRecovering),
        Report::BenchmarkAvailable => Some(Report::BenchmarkAvailable),
        _ => None,
    }
}

fn remember_startup(
    report: Report,
    phases: &mut Vec<inferic_protocol::WorkerPhase>,
    ready: &mut Option<(u32, Option<inferic_protocol::EngineCapacity>)>,
    resources: &mut Option<inferic_protocol::WorkerResources>,
    benchmark_available: &mut bool,
) {
    match report {
        Report::Ready {
            context,
            engine_capacity,
        } => *ready = Some((context, engine_capacity)),
        Report::EngineRecovering => {
            *ready = None;
            *benchmark_available = false;
        }
        Report::BenchmarkAvailable => *benchmark_available = true,
        Report::Resources { sample } => {
            *resources = Some(inferic_protocol::WorkerResources {
                output_tokens_per_second: None,
                prefill_tokens_per_second: None,
                prompt_tokens_per_second: None,
                kv_cache_percent: None,
                engine: None,
                ..sample
            })
        }
        Report::WorkerPhase { update } => {
            if let Some(previous) = phases.iter_mut().find(|phase| phase.key == update.key) {
                *previous = update;
            } else {
                phases.push(update);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use inferic_protocol::{PhaseStatus, WorkerPhase};
    use tokio::{net::TcpListener, sync::oneshot};
    use tokio_tungstenite::accept_async;

    fn config(listener: &TcpListener) -> Config {
        Config {
            origin: format!("ws://{}", listener.local_addr().unwrap()),
            id: uuid::Uuid::new_v4(),
            token: "fixture".into(),
            mode: WorkerMode::Infer,
            release: String::new(),
            image: String::new(),
            model: String::new(),
            revision: String::new(),
            context: 65536,
            capacity: Default::default(),
            automatic_capacity: false,
            handoff: Default::default(),
            bootstrap: None,
        }
    }

    #[tokio::test]
    #[ignore = "requires loopback networking"]
    async fn handoff_only_drops_sessions_after_an_explicit_failure() {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

        async fn read_registration(
            listener: &TcpListener,
        ) -> (tokio::net::TcpStream, HandoffRegistration) {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut length = None;
            let mut line = String::new();
            loop {
                line.clear();
                assert!(reader.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = Some(value.trim().parse::<usize>().unwrap());
                }
            }
            let mut body = vec![0; length.unwrap()];
            reader.read_exact(&mut body).await.unwrap();
            (reader.into_inner(), serde_json::from_slice(&body).unwrap())
        }

        for (error, explicit, expect_sessions) in [
            ("422 Unprocessable Entity", true, false),
            ("503 Service Unavailable", true, false),
            ("503 Service Unavailable", false, true),
        ] {
            tokio::time::timeout(Duration::from_secs(5), async {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let mut config = config(&listener);
                config.origin = format!("http://{}", listener.local_addr().unwrap());
                let (reports, _) = mpsc::channel(16);
                let gpu = inferic_protocol::GpuCheckpoint {
                    worker: config.id,
                    files: Vec::new(),
                };
                let registration = HandoffRegistration {
                    handoff: Handoff::Checkpoint { gpu: gpu.clone() },
                    sessions: vec![inferic_protocol::SessionSnapshot {
                        id: uuid::Uuid::new_v4(),
                        session: "fixture".into(),
                        compatibility: "fixture".into(),
                        expires: 0,
                        gpu,
                    }],
                };
                let noticed = Instant::now()
                    - Duration::from_secs(HandoffSettings::GATEWAY_TIMEOUT_SECONDS - 2);
                let publish = publish_handoff(&config, &reports, noticed, registration);
                let server = async {
                    let (mut socket, initial) = read_registration(&listener).await;
                    assert_eq!(initial.sessions.len(), 1);
                    let header = if explicit {
                        format!("{HANDOFF_SESSION_ERROR_HEADER}: 1\r\n")
                    } else {
                        String::new()
                    };
                    socket.write_all(format!(
                        "HTTP/1.1 {error}\r\n{header}Content-Length: 0\r\nConnection: close\r\n\r\n"
                    ).as_bytes()).await.unwrap();
                    let (mut socket, retry) = read_registration(&listener).await;
                    assert_eq!(!retry.sessions.is_empty(), expect_sessions);
                    assert!(matches!(retry.handoff, Handoff::Checkpoint { gpu } if gpu.worker == config.id));
                    socket.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                        .await.unwrap();
                };
                let (result, ()) = tokio::join!(publish, server);
                result.unwrap();
            }).await.unwrap();
        }
    }

    fn phase(status: PhaseStatus) -> Report {
        Report::WorkerPhase {
            update: WorkerPhase {
                key: "model".into(),
                title: "Model download".into(),
                status,
                elapsed_ms: 0,
                measured_start_ms: None,
                detail: None,
                transfer: None,
            },
        }
    }

    async fn receive(
        socket: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    ) -> Report {
        while let Some(message) = socket.next().await {
            match message.unwrap() {
                Message::Text(text) => return serde_json::from_str(&text).unwrap(),
                Message::Ping(_) => socket.flush().await.unwrap(),
                _ => {}
            }
        }
        panic!("no worker report received");
    }

    #[tokio::test]
    #[ignore = "requires loopback networking"]
    async fn startup_shutdown_sends_handoff_without_waiting_for_the_engine() {
        tokio::time::timeout(Duration::from_secs(3), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let config = config(&listener);
            let (signal, termination) = oneshot::channel();
            let (_report, mut outgoing) = mpsc::channel(16);
            let (commands, _incoming) = mpsc::channel(16);
            let (notice, _) = watch::channel(None);
            let (attached, mut attachment) = watch::channel(false);
            let transport = tokio::spawn(async move {
                run_until_termination(
                    &config,
                    &commands,
                    &mut outgoing,
                    &notice,
                    &attached,
                    &AtomicBool::new(false),
                    async {
                        termination.await.unwrap();
                    },
                )
                .await
            });
            let mut socket = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            attachment.wait_for(|attached| *attached).await.unwrap();
            signal.send(()).unwrap();
            assert!(matches!(receive(&mut socket).await, Report::Preempting));
            assert!(matches!(
                receive(&mut socket).await,
                Report::Handoff { gpu: None }
            ));
            transport.await.unwrap().unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires loopback networking"]
    async fn shutdown_during_control_reconnect_drains_and_announces_after_reattaching() {
        tokio::time::timeout(Duration::from_secs(8), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let config = config(&listener);
            let (signal, termination) = oneshot::channel();
            let (reports, mut outgoing) = mpsc::channel(16);
            let (commands, _incoming) = mpsc::channel(16);
            let (notice, mut shutdown) = watch::channel(None);
            let (attached, mut attachment) = watch::channel(false);
            let transport = tokio::spawn(async move {
                run_until_termination(
                    &config,
                    &commands,
                    &mut outgoing,
                    &notice,
                    &attached,
                    &AtomicBool::new(false),
                    async { termination.await.unwrap() },
                )
                .await
            });
            let mut socket = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            reports
                .send(Report::Ready {
                    context: 65536,
                    engine_capacity: None,
                })
                .await
                .unwrap();
            assert!(matches!(receive(&mut socket).await, Report::Ready { .. }));
            socket.close(None).await.unwrap();
            attachment.wait_for(|attached| !*attached).await.unwrap();
            signal.send(()).unwrap();
            let received = *shutdown.wait_for(Option::is_some).await.unwrap();

            let mut socket = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            assert!(matches!(receive(&mut socket).await, Report::Preempting));
            assert_eq!(*shutdown.borrow(), received);
            drop(reports);
            transport.await.unwrap().unwrap();
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    #[ignore = "requires loopback networking"]
    async fn reconnect_replays_latest_phase_and_readiness_from_the_same_runner() {
        tokio::time::timeout(Duration::from_secs(8), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let config = config(&listener);
            let (closed, did_close) = oneshot::channel();
            let (resume, reconnect) = oneshot::channel();
            let server = tokio::spawn(async move {
                let mut first = accept_async(listener.accept().await.unwrap().0).await.unwrap();
                assert!(matches!(receive(&mut first).await, Report::WorkerPhase { update } if update.status == PhaseStatus::Running));
                first.close(None).await.unwrap();
                closed.send(()).unwrap();
                reconnect.await.unwrap();
                let mut second = accept_async(listener.accept().await.unwrap().0).await.unwrap();
                assert!(matches!(receive(&mut second).await, Report::WorkerPhase { update } if update.status == PhaseStatus::Done));
                assert!(matches!(receive(&mut second).await, Report::Ready { context: 65536, engine_capacity: None }));
            });
            let (report, mut outgoing) = mpsc::channel(16);
            let (commands, _incoming) = mpsc::channel(16);
            let (notice, _) = watch::channel(None);
            let (attached, mut attachment) = watch::channel(false);
            let worker = tokio::spawn(async move { run(&config, &commands, &mut outgoing, &notice, &attached, &AtomicBool::new(false)).await });
            attachment.wait_for(|attached| *attached).await.unwrap();
            report.send(phase(PhaseStatus::Running)).await.unwrap();
            did_close.await.unwrap();
            report.send(phase(PhaseStatus::Done)).await.unwrap();
            report.send(Report::Ready { context: 65536, engine_capacity: None }).await.unwrap();
            resume.send(()).unwrap();
            server.await.unwrap();
            drop(report);
            worker.await.unwrap().unwrap();
        }).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires loopback networking"]
    async fn reconnect_replays_unacknowledged_engine_restart_before_ready() {
        tokio::time::timeout(Duration::from_secs(8), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let config = config(&listener);
            let (reports, mut outgoing) = mpsc::channel(16);
            let (commands, mut incoming) = mpsc::channel(16);
            let (notice, _) = watch::channel(None);
            let (attached, _) = watch::channel(false);
            let transport = tokio::spawn(async move {
                run(&config, &commands, &mut outgoing, &notice, &attached, &AtomicBool::new(false)).await
            });
            let mut socket = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            let command = Command::Reliable {
                sequence: 1,
                message: Box::new(Command::BenchmarkStart {
                    id: uuid::Uuid::new_v4(),
                    mode: inferic_protocol::benchmark::Mode::Simple,
                }),
            };
            socket
                .send(Message::Text(serde_json::to_string(&command).unwrap().into()))
                .await
                .unwrap();
            incoming.recv().await.unwrap();
            assert!(matches!(receive(&mut socket).await, Report::ControlAck { sequence: 1 }));

            reports.send(Report::EngineRecovering).await.unwrap();
            reports.send(Report::Ready { context: 65536, engine_capacity: None }).await.unwrap();
            // Both writes reached the old socket, but the Gateway did not apply
            // either report before the transport went away.
            receive(&mut socket).await;
            assert!(matches!(receive(&mut socket).await, Report::Ready { .. }));
            socket.close(None).await.unwrap();

            let mut socket = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            assert!(matches!(receive(&mut socket).await, Report::ControlAck { sequence: 1 }));
            assert!(matches!(
                receive(&mut socket).await,
                Report::Reliable { sequence: 1, message } if matches!(*message, Report::EngineRecovering)
            ));
            assert!(matches!(receive(&mut socket).await, Report::Ready { context: 65536, engine_capacity: None }));
            socket
                .send(Message::Text(
                    serde_json::to_string(&Command::ControlAck { sequence: 1 })
                        .unwrap()
                        .into(),
                ))
                .await
                .unwrap();

            socket.close(None).await.unwrap();
            let mut socket = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            assert!(matches!(receive(&mut socket).await, Report::ControlAck { sequence: 1 }));
            assert!(matches!(receive(&mut socket).await, Report::Ready { context: 65536, engine_capacity: None }));
            drop(reports);
            transport.await.unwrap().unwrap();
        })
        .await
        .expect("worker control should finish the reconnect fixture");
    }

    #[tokio::test]
    #[ignore = "requires loopback networking"]
    async fn engine_restart_while_detached_is_preserved_before_first_assignment() {
        tokio::time::timeout(Duration::from_secs(8), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let config = config(&listener);
            let (reports, mut outgoing) = mpsc::channel(1);
            let (commands, _incoming) = mpsc::channel(16);
            let (notice, _) = watch::channel(None);
            let (attached, mut attachment) = watch::channel(false);
            let transport = tokio::spawn(async move {
                run(&config, &commands, &mut outgoing, &notice, &attached, &AtomicBool::new(false)).await
            });
            let mut socket = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            reports.send(Report::Ready { context: 65536, engine_capacity: None }).await.unwrap();
            assert!(matches!(receive(&mut socket).await, Report::Ready { .. }));
            socket.close(None).await.unwrap();
            attachment.wait_for(|attached| !*attached).await.unwrap();

            reports.send(Report::EngineRecovering).await.unwrap();
            reports.send(Report::Ready { context: 65536, engine_capacity: None }).await.unwrap();
            // The one-slot channel must be drained before the handshake completes.
            drop(reports.reserve().await.unwrap());
            let mut socket = accept_async(listener.accept().await.unwrap().0)
                .await
                .unwrap();
            assert!(matches!(
                receive(&mut socket).await,
                Report::Reliable { sequence: 1, message } if matches!(*message, Report::EngineRecovering)
            ));
            assert!(matches!(receive(&mut socket).await, Report::Ready { context: 65536, engine_capacity: None }));
            drop(reports);
            transport.await.unwrap().unwrap();
        })
        .await
        .expect("startup transport should preserve the restart before reconnecting");
    }
}
