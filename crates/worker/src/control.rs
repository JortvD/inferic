use super::Config;
use anyhow::{Result, ensure};
use futures::{SinkExt, StreamExt};
use inferic_protocol::{Command, Report, WORKER_COMMAND_LIMIT, WorkerMode};
use std::time::Duration;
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
) -> Result<()> {
    let inference = config.mode == WorkerMode::Infer;
    let mut phases: Vec<inferic_protocol::WorkerPhase> = Vec::new();
    let mut ready = None;
    let mut benchmark_available = false;
    let mut resources = None;
    let mut assigned = false;
    let mut artifacts_sent = false;
    let mut preempted = false;
    let mut reconnect = false;
    let mut deadline = Instant::now()
        + if inference {
            STARTUP_RECONNECT
        } else {
            Duration::from_secs(30)
        };
    #[cfg(unix)]
    let mut termination =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    loop {
        let connection = connect_worker(config, deadline);
        tokio::pin!(connection);
        let mut connected = loop {
            tokio::select! {
                result = &mut connection => break result?,
                report = outgoing.recv() => {
                    let Some(report) = report else { return Ok(()) };
                    if let Report::Failed { id: None, message, .. } = report {
                        anyhow::bail!("{message}");
                    }
                    remember_startup(report, &mut phases, &mut ready, &mut resources, &mut benchmark_available);
                }
                _ = async {
                    #[cfg(unix)]
                    { termination.recv().await; }
                    #[cfg(not(unix))]
                    std::future::pending::<()>().await;
                } => return Ok(()),
            }
        };
        tracing::info!(reconnect, "worker control connection established");
        attached.send_replace(true);
        let session = async {
            for update in &phases {
                send_report(&mut connected, &Report::WorkerPhase { update: update.clone() }).await?;
            }
            if let Some(sample) = resources {
                send_report(&mut connected, &Report::Resources { sample }).await?;
            }
            if benchmark_available {
                send_report(&mut connected, &Report::BenchmarkAvailable).await?;
            }
            if let Some(context) = ready {
                send_report(&mut connected, &Report::Ready { context }).await?;
            }
            let mut ping = tokio::time::interval(Duration::from_secs(15));
            let mut last_read = Instant::now();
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
                        if !inference {
                            return Ok(());
                        }
                        preempted = true;
                        let _ = notice.send(Some(Instant::now()));
                        send_report(&mut connected, &Report::Preempting).await?;
                    }
                    _ = ping.tick() => {
                        ensure!(last_read.elapsed() < Duration::from_secs(35), "worker controller stopped responding");
                        send_control(&mut connected, Message::Ping(Default::default())).await?;
                    }
                    message = connected.next() => {
                        last_read = Instant::now();
                        match message.transpose()? {
                            Some(Message::Text(message)) => {
                                let command = serde_json::from_str::<Command>(&message)?;
                                if matches!(command, Command::Artifacts { .. }) {
                                    if artifacts_sent { continue; }
                                    artifacts_sent = true;
                                }
                                if matches!(command, Command::Infer { .. } | Command::BenchmarkStart { .. }) {
                                    assigned = true;
                                    phases.clear();
                                }
                                commands.send(command).await?;
                            }
                            Some(Message::Ping(_)) => tokio::time::timeout(Duration::from_secs(5), connected.flush()).await??,
                            Some(Message::Close(_)) | None if inference => anyhow::bail!("gateway WebSocket closed before worker handoff"),
                            Some(Message::Close(_)) | None => return Ok(()),
                            _ => {}
                        }
                    }
                    report = outgoing.recv() => {
                        let Some(report) = report else { return Ok(()) };
                        let stop = matches!(report, Report::Handoff { .. } | Report::Failed { id: None, .. });
                        if inference && !assigned {
                            if let Some(snapshot) = startup_snapshot(&report) {
                                remember_startup(snapshot, &mut phases, &mut ready, &mut resources, &mut benchmark_available);
                            }
                        }
                        send_report(&mut connected, &report).await?;
                        if stop { return Ok(()); }
                    }
                }
            }
        }.await;
        match session {
            Err(error) if inference && !assigned && !preempted => {
                tracing::warn!(%error, "worker control connection lost during startup");
                reconnect = true;
                deadline = Instant::now() + STARTUP_RECONNECT;
            }
            result => return result,
        }
    }
}

type ControlSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect_worker(config: &Config, deadline: Instant) -> Result<ControlSocket> {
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
        Report::Ready { context } => Some(Report::Ready { context: *context }),
        Report::BenchmarkAvailable => Some(Report::BenchmarkAvailable),
        _ => None,
    }
}

fn remember_startup(
    report: Report,
    phases: &mut Vec<inferic_protocol::WorkerPhase>,
    ready: &mut Option<u32>,
    resources: &mut Option<inferic_protocol::WorkerResources>,
    benchmark_available: &mut bool,
) {
    match report {
        Report::Ready { context } => *ready = Some(context),
        Report::BenchmarkAvailable => *benchmark_available = true,
        Report::Resources { sample } => {
            *resources = Some(inferic_protocol::WorkerResources {
                output_tokens_per_second: None,
                prefill_tokens_per_second: None,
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
    async fn reconnect_replays_latest_phase_and_readiness_from_the_same_runner() {
        tokio::time::timeout(Duration::from_secs(8), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let origin = format!("ws://{}", listener.local_addr().unwrap());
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
                assert!(matches!(receive(&mut second).await, Report::Ready { context: 65536 }));
            });
            let config = Config {
                origin,
                id: uuid::Uuid::new_v4(),
                token: "fixture".into(),
                mode: WorkerMode::Infer,
                release: String::new(),
                image: String::new(),
                model: String::new(),
                revision: String::new(),
                context: 65536,
                capacity: Default::default(),
                bootstrap: None,
            };
            let (report, mut outgoing) = mpsc::channel(16);
            let (commands, _incoming) = mpsc::channel(16);
            let (notice, _) = watch::channel(None);
            let (attached, mut attachment) = watch::channel(false);
            let worker = tokio::spawn(async move { run(&config, &commands, &mut outgoing, &notice, &attached).await });
            attachment.wait_for(|attached| *attached).await.unwrap();
            report.send(phase(PhaseStatus::Running)).await.unwrap();
            did_close.await.unwrap();
            report.send(phase(PhaseStatus::Done)).await.unwrap();
            report.send(Report::Ready { context: 65536 }).await.unwrap();
            resume.send(()).unwrap();
            server.await.unwrap();
            drop(report);
            worker.await.unwrap().unwrap();
        }).await.unwrap();
    }
}
