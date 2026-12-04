use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use inferic_protocol::{
    CHECKPOINT_WINDOW, CheckpointAccess, CheckpointObject, Frame, PendingFrame, Report,
    WORKER_MESSAGE_LIMIT, WaitKind, checkpoints::Pressure,
};
use reqwest::{Client, Method, StatusCode};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, mpsc},
    time::{Instant, sleep_until, timeout_at},
};
use uuid::Uuid;

type Measurements = Arc<Mutex<Pressure>>;

const OPERATION_BUDGET: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub struct Failure;

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GPU checkpoint failed")
    }
}

#[derive(Clone)]
pub struct Storage {
    client: Client,
    signer: String,
    token: String,
    pub attempt: Uuid,
    owner: Uuid,
    reports: Option<mpsc::Sender<Report>>,
    upload_waits: Arc<std::sync::atomic::AtomicUsize>,
    pressure: Measurements,
}

impl Storage {
    pub fn new(config: &super::Config, owner: Uuid, reports: mpsc::Sender<Report>) -> Result<Self> {
        Ok(Self {
            client: super::client(false)?,
            signer: format!("{}/worker/{}/checkpoint", config.origin, config.id),
            token: config.token.clone(),
            attempt: config.id,
            owner,
            reports: Some(reports),
            upload_waits: Arc::default(),
            pressure: Arc::default(),
        })
    }

    pub fn with_reports(mut self, reports: mpsc::Sender<Report>, flow: &Flow) -> Self {
        self.reports = Some(reports);
        self.upload_waits = Arc::default();
        self.pressure = flow.pressure.clone();
        self
    }

    async fn report(&self, report: Report) {
        if let Some(reports) = &self.reports {
            let _ = reports.send(report).await;
        }
    }

    async fn transfer_started(&self, id: Uuid, object: &CheckpointObject, write: bool) {
        self.report(Report::CheckpointTransferStarted {
            id,
            key: object.key.clone(),
            write,
        })
        .await;
    }

    async fn report_usage(
        &self,
        id: Uuid,
        object: &CheckpointObject,
        write: bool,
        bytes: usize,
        stored: bool,
        success: bool,
    ) {
        self.report(Report::CheckpointUsage {
            event: Uuid::new_v4(),
            id,
            key: object.key.clone(),
            write,
            bytes,
            stored,
            success,
        })
        .await;
    }

    async fn url(&self, request: Uuid, object: &CheckpointObject, write: bool) -> Result<String> {
        let response = self
            .client
            .post(&self.signer)
            .bearer_auth(&self.token)
            .json(&CheckpointAccess {
                request,
                object: object.clone(),
                write,
            })
            .send()
            .await
            .map_err(reqwest::Error::without_url)?
            .error_for_status()
            .map_err(reqwest::Error::without_url)?;
        let reply: serde_json::Value =
            response.json().await.map_err(reqwest::Error::without_url)?;
        Ok(reply["url"]
            .as_str()
            .context("missing checkpoint URL")?
            .to_owned())
    }

    pub async fn put_bytes(&self, id: Uuid, bytes: Bytes) -> Result<CheckpointObject> {
        let sha256 = hex::encode(Sha256::digest(&bytes));
        let owner = self.owner;
        let object = CheckpointObject {
            key: format!("checkpoints/{owner}/{id}/{}/{sha256}", self.attempt),
            bytes: bytes.len(),
            sha256,
        };
        let upload = retry_measured(OPERATION_BUDGET, Some(&self.pressure), || async {
            let url = self.url(id, &object, true).await?;
            self.transfer_started(id, &object, true).await;
            let response = self
                .client
                .request(Method::PUT, url)
                .header(reqwest::header::IF_NONE_MATCH, "*")
                .body(bytes.clone())
                .send()
                .await
                .map_err(reqwest::Error::without_url);
            let stored = response
                .as_ref()
                .is_ok_and(|response| response.status().is_success());
            let success = response.as_ref().is_ok_and(|response| {
                response.status().is_success()
                    || response.status() == StatusCode::PRECONDITION_FAILED
            });
            self.report_usage(id, &object, true, bytes.len(), stored, success)
                .await;
            let response = response?;
            if !success {
                let response = response
                    .error_for_status()
                    .map_err(reqwest::Error::without_url)?;
                anyhow::bail!("unexpected checkpoint upload status {}", response.status());
            }
            Ok(())
        });
        watched_wait(
            self.reports.as_ref(),
            id,
            WaitKind::CheckpointUpload,
            Some(&self.upload_waits),
            &self.pressure,
            upload,
        )
        .await?;
        Ok(object)
    }

    pub async fn get_bytes(&self, id: Uuid, object: &CheckpointObject) -> Result<Vec<u8>> {
        retry_measured(OPERATION_BUDGET, Some(&self.pressure), || async {
            let url = self.url(id, object, false).await?;
            self.transfer_started(id, object, false).await;
            let download = async {
                let mut response = self
                    .client
                    .get(url)
                    .send()
                    .await
                    .map_err(reqwest::Error::without_url)?
                    .error_for_status()
                    .map_err(reqwest::Error::without_url)?;
                let mut bytes = Vec::new();
                while let Some(chunk) = response
                    .chunk()
                    .await
                    .map_err(reqwest::Error::without_url)?
                {
                    ensure!(
                        bytes.len().saturating_add(chunk.len()) <= object.bytes,
                        "oversized checkpoint"
                    );
                    bytes.extend_from_slice(&chunk);
                }
                ensure!(
                    bytes.len() == object.bytes
                        && hex::encode(Sha256::digest(&bytes)) == object.sha256,
                    "checkpoint checksum mismatch"
                );
                Ok::<_, anyhow::Error>(bytes)
            }
            .await;
            let bytes = download.as_ref().map_or(0, Vec::len);
            self.report_usage(id, object, false, bytes, false, download.is_ok())
                .await;
            download
        })
        .await
    }
}

#[cfg(test)]
async fn retry<T, F>(budget: Duration, operation: impl FnMut() -> F) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    retry_measured(budget, None, operation).await
}

async fn retry_measured<T, F>(
    budget: Duration,
    pressure: Option<&Measurements>,
    mut operation: impl FnMut() -> F,
) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    let deadline = Instant::now() + budget;
    let mut delay = Duration::from_millis(250);
    loop {
        let attempt_deadline = deadline.min(Instant::now() + Duration::from_secs(30));
        let error = match timeout_at(attempt_deadline, operation()).await {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(error)) => error,
            Err(error) => anyhow::Error::new(error).context("Object Storage attempt timed out"),
        };
        if error
            .downcast_ref::<reqwest::Error>()
            .and_then(reqwest::Error::status)
            .is_some_and(|status| {
                status.is_client_error()
                    && !matches!(
                        status,
                        StatusCode::REQUEST_TIMEOUT
                            | StatusCode::CONFLICT
                            | StatusCode::TOO_MANY_REQUESTS
                    )
            })
        {
            return Err(error);
        }
        let next_attempt = Instant::now() + delay;
        if next_attempt >= deadline {
            return Err(error.context("checkpoint retry budget exhausted"));
        }
        if let Some(pressure) = pressure {
            pressure.lock().unwrap().retries += 1;
        }
        tracing::debug!(%error, "checkpoint operation will retry");
        sleep_until(next_attempt).await;
        delay = (delay * 2).min(Duration::from_secs(4));
    }
}

#[derive(Clone)]
pub struct Flow {
    credits: Arc<Semaphore>,
    pending: Arc<Mutex<VecDeque<InFlight>>>,
    pressure: Measurements,
}

struct InFlight {
    ordinal: u64,
    began: Instant,
    bytes: u64,
    _credit: OwnedSemaphorePermit,
}

impl Flow {
    pub fn new() -> Self {
        Self {
            credits: Arc::new(Semaphore::new(CHECKPOINT_WINDOW)),
            pending: Arc::default(),
            pressure: Arc::default(),
        }
    }

    async fn reserve(&self, ordinal: u64, bytes: usize) -> Result<()> {
        let began = Instant::now();
        let permit = self
            .credits
            .clone()
            .acquire_many_owned(credits(bytes))
            .await?;
        let mut pending = self.pending.lock().unwrap();
        let mut pressure = self.pressure.lock().unwrap();
        pressure.credit_wait_ms += millis(began.elapsed());
        pressure.buffered_bytes += bytes as u64;
        pressure.high_water_bytes = pressure.high_water_bytes.max(pressure.buffered_bytes);
        pending.push_back(InFlight {
            ordinal,
            began: Instant::now(),
            bytes: bytes as u64,
            _credit: permit,
        });
        Ok(())
    }

    pub async fn frame(
        &self,
        reports: &mpsc::Sender<Report>,
        id: Uuid,
        ordinal: u64,
        frame: Frame,
    ) -> Result<()> {
        let bytes = serde_json::to_vec(&frame)?.len();
        ensure!(
            bytes <= WORKER_MESSAGE_LIMIT - 1024,
            "stream frame exceeds worker message limit"
        );
        watched_wait(
            Some(reports),
            id,
            WaitKind::CheckpointAcknowledgement,
            None,
            &self.pressure,
            self.reserve(ordinal, bytes),
        )
        .await?;
        reports
            .send(Report::Frame {
                id,
                ordinal,
                pending: PendingFrame { frame, bytes },
            })
            .await?;
        Ok(())
    }

    pub fn sample(&self) -> Pressure {
        *self.pressure.lock().unwrap()
    }

    pub fn consumed(&self, end: u64) {
        let mut pending = self.pending.lock().unwrap();
        let mut pressure = self.pressure.lock().unwrap();
        while pending.front().is_some_and(|entry| entry.ordinal < end) {
            let entry = pending.pop_front().unwrap();
            pressure.buffered_bytes -= entry.bytes;
            pressure.acknowledgement_wait_ms += millis(entry.began.elapsed());
            pressure.acknowledged_frames += 1;
        }
    }
}

fn millis(duration: Duration) -> u64 {
    duration.as_millis() as u64
}

fn credits(bytes: usize) -> u32 {
    bytes.clamp(1, CHECKPOINT_WINDOW) as u32
}

async fn watched_wait<T>(
    reports: Option<&mpsc::Sender<Report>>,
    id: Uuid,
    kind: WaitKind,
    concurrent: Option<&std::sync::atomic::AtomicUsize>,
    pressure: &Measurements,
    future: impl std::future::Future<Output = T>,
) -> T {
    use std::sync::atomic::Ordering;
    let Some(reports) = reports else {
        return future.await;
    };
    tokio::pin!(future);
    tokio::select! {
        biased;
        result = &mut future => return result,
        _ = tokio::time::sleep(Duration::from_secs(1)) => {}
    }
    if concurrent.is_none_or(|waits| waits.fetch_add(1, Ordering::AcqRel) == 0) {
        let sample = *pressure.lock().unwrap();
        let _ = reports
            .send(Report::CheckpointMeasurement {
                id,
                pressure: sample,
                recovery: None,
            })
            .await;
        let _ = reports
            .send(Report::RequestWait {
                id,
                kind,
                active: true,
            })
            .await;
    }
    let result = future.await;
    if concurrent.is_none_or(|waits| waits.fetch_sub(1, Ordering::AcqRel) == 1) {
        let _ = reports
            .send(Report::RequestWait {
                id,
                kind,
                active: false,
            })
            .await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires loopback networking"]
    async fn uploaded_gpu_object_can_be_read_and_missing_objects_fail_promptly() {
        use axum::{
            Json, Router, body::Bytes as AxumBytes, extract::Path, http::StatusCode,
            response::IntoResponse, routing::post,
        };
        use serde_json::json;
        use std::collections::HashMap;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let objects = Arc::new(Mutex::new(HashMap::<String, AxumBytes>::new()));
        let reads = objects.clone();
        let server = Router::new()
            .route(
                "/sign",
                post(move |Json(access): Json<CheckpointAccess>| async move {
                    Json(
                        json!({ "url": format!("http://{address}/objects/{}", access.object.key) }),
                    )
                }),
            )
            .route(
                "/objects/{*key}",
                axum::routing::put(move |Path(key): Path<String>, body: AxumBytes| {
                    let objects = objects.clone();
                    async move {
                        use std::collections::hash_map::Entry;
                        match objects.lock().unwrap().entry(key) {
                            Entry::Occupied(_) => StatusCode::PRECONDITION_FAILED,
                            Entry::Vacant(entry) => {
                                entry.insert(body);
                                StatusCode::OK
                            }
                        }
                    }
                })
                .get(move |Path(key): Path<String>| {
                    let reads = reads.clone();
                    async move {
                        match reads.lock().unwrap().get(&key) {
                            Some(bytes) => bytes.clone().into_response(),
                            None => StatusCode::NOT_FOUND.into_response(),
                        }
                    }
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, server).await.unwrap() });
        let storage = Storage {
            reports: None,
            upload_waits: Arc::default(),
            pressure: Arc::default(),
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            signer: format!("http://{address}/sign"),
            token: "fixture".into(),
            attempt: Uuid::new_v4(),
            owner: Uuid::new_v4(),
        };
        let id = Uuid::new_v4();
        let object = storage
            .put_bytes(id, Bytes::from_static(b"gpu cache fixture"))
            .await
            .unwrap();
        assert_eq!(
            storage.get_bytes(id, &object).await.unwrap(),
            b"gpu cache fixture"
        );
        let missing = CheckpointObject {
            key: "missing".into(),
            bytes: 1,
            sha256: "unused".into(),
        };
        let error = tokio::time::timeout(Duration::from_secs(2), storage.get_bytes(id, &missing))
            .await
            .expect("missing checkpoints should fail promptly")
            .unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<reqwest::Error>()
                .and_then(reqwest::Error::status),
            Some(StatusCode::NOT_FOUND)
        );
        server.abort();
    }

    #[tokio::test]
    async fn streaming_only_emits_frames_and_needs_no_storage() {
        let flow = Flow::new();
        let id = Uuid::new_v4();
        let (reports, mut events) = mpsc::channel(8);
        for ordinal in 0..10 {
            flow.frame(
                &reports,
                id,
                ordinal,
                Frame {
                    chunk: None,
                    events: vec![serde_json::json!({"delta":"fixture"})],
                },
            )
            .await
            .unwrap();
            assert!(
                matches!(events.recv().await, Some(Report::Frame { ordinal: actual, .. }) if actual == ordinal)
            );
            flow.consumed(ordinal + 1);
        }
        assert!(events.try_recv().is_err());
    }

    #[tokio::test]
    async fn checkpoint_retry_budget_bounds_running_operations() {
        let result = retry(
            Duration::from_millis(20),
            std::future::pending::<Result<()>>,
        )
        .await;
        let error = result.unwrap_err().to_string();
        assert_eq!(error, "checkpoint retry budget exhausted");
    }

    #[tokio::test]
    async fn oversized_frame_waits_for_all_previous_flow_credits() {
        let flow = Flow::new();
        flow.reserve(0, 1).await.unwrap();
        let waiting = {
            let flow = flow.clone();
            tokio::spawn(async move { flow.reserve(1, CHECKPOINT_WINDOW + 1).await.unwrap() })
        };
        tokio::task::yield_now().await;
        assert!(!waiting.is_finished());
        flow.consumed(1);
        tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(flow.credits.available_permits(), 0);
        flow.consumed(2);
        assert_eq!(flow.credits.available_permits(), CHECKPOINT_WINDOW);
    }
}

#[cfg(test)]
mod pressure_fixture {
    use super::*;

    async fn simulate(streams: usize, window: usize, ack_delay: Duration) -> (u64, usize) {
        let turns = (0..streams).map(|_| async move {
            let flow = Flow {
                credits: Arc::new(Semaphore::new(window)),
                ..Flow::new()
            };
            let mut stalled = 0;
            let mut high_water = 0;
            let mut acknowledgements = Vec::new();
            for ordinal in 0..16 {
                let started = Instant::now();
                flow.reserve(ordinal, 1024 * 1024).await.unwrap();
                stalled += millis(started.elapsed());
                high_water = high_water.max(window - flow.credits.available_permits());
                let flow = flow.clone();
                acknowledgements.push(tokio::spawn(async move {
                    tokio::time::sleep(ack_delay).await;
                    flow.consumed(ordinal + 1);
                }));
            }
            for receipt in acknowledgements {
                receipt.await.unwrap();
            }
            assert_eq!(flow.credits.available_permits(), window);
            (stalled, high_water)
        });
        futures::future::join_all(turns)
            .await
            .into_iter()
            .fold((0, 0), |(wait, peak), (next_wait, next_peak)| {
                (wait + next_wait, peak + next_peak)
            })
    }

    #[tokio::test(start_paused = true)]
    async fn compare_acknowledgement_pressure_and_credit_cost_for_one_and_four_streams() {
        for streams in [1, 4] {
            for delay in [1, 100, 5_000] {
                let delay = Duration::from_millis(delay);
                let current = simulate(streams, CHECKPOINT_WINDOW, delay).await;
                let doubled = simulate(streams, CHECKPOINT_WINDOW * 2, delay).await;
                eprintln!(
                    "{streams} stream(s), ack {delay:?}: baseline {current:?}, double credits {doubled:?}"
                );
                assert!(current.0 >= doubled.0);
                assert!(current.1 <= streams * CHECKPOINT_WINDOW);
                assert!(doubled.1 <= streams * CHECKPOINT_WINDOW * 2);
            }
        }
    }
}
