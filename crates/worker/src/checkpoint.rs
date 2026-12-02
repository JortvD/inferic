use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use futures::{StreamExt, stream};
use inferic_protocol::{
    CHECKPOINT_WINDOW, CheckpointAccess, CheckpointBatch, CheckpointObject, Frame, PendingFrame,
    Report, WORKER_MESSAGE_LIMIT, WaitKind, checkpoints::Pressure,
};
use reqwest::{Client, Method, StatusCode};
use serde::{Serialize, de::DeserializeOwned};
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

const BATCH_BYTES: usize = 256 * 1024;
const BATCH_DELAY: Duration = Duration::from_millis(250);
const OPERATION_BUDGET: Duration = Duration::from_secs(60);

#[derive(Debug)]
pub enum Failure {
    Save,
    Restore,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("request checkpoint failed")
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

    pub fn for_sessions(&self) -> Self {
        let mut storage = self.clone();
        storage.signer = format!(
            "{}session-checkpoints",
            self.signer.trim_end_matches("checkpoint")
        );
        storage.reports = None;
        storage
    }

    pub async fn session_snapshots(
        &self,
        compatibility: &str,
        session: Option<&str>,
    ) -> Result<Vec<inferic_protocol::SessionSnapshot>> {
        let mut url = reqwest::Url::parse(&self.signer)?;
        url.query_pairs_mut()
            .append_pair("compatibility", compatibility);
        if let Some(session) = session {
            url.query_pairs_mut().append_pair("session", session);
        }
        Ok(self
            .client
            .get(url)
            .bearer_auth(&self.token)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    async fn report_usage(
        &self,
        id: Uuid,
        object: &CheckpointObject,
        write: bool,
        bytes: usize,
        stored: bool,
    ) {
        if let Some(reports) = &self.reports {
            let _ = reports
                .send(Report::CheckpointUsage {
                    event: Uuid::new_v4(),
                    id,
                    key: object.key.clone(),
                    write,
                    bytes,
                    stored,
                })
                .await;
        }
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

    pub async fn put(&self, id: Uuid, value: &impl Serialize) -> Result<CheckpointObject> {
        self.put_bytes(id, Bytes::from(serde_json::to_vec(value)?))
            .await
    }

    pub async fn put_request(
        &self,
        id: Uuid,
        request: Arc<serde_json::Value>,
    ) -> Result<CheckpointObject> {
        let (bytes, sha256) = tokio::task::spawn_blocking(move || {
            let bytes = Bytes::from(serde_json::to_vec(request.as_ref())?);
            let sha256 = hex::encode(Sha256::digest(&bytes));
            Ok::<_, serde_json::Error>((bytes, sha256))
        })
        .await??;
        self.put_hashed(id, bytes, sha256).await
    }

    pub async fn put_bytes(&self, id: Uuid, bytes: Bytes) -> Result<CheckpointObject> {
        let sha256 = hex::encode(Sha256::digest(&bytes));
        self.put_hashed(id, bytes, sha256).await
    }

    async fn put_hashed(&self, id: Uuid, bytes: Bytes, sha256: String) -> Result<CheckpointObject> {
        let owner = self.owner;
        let object = CheckpointObject {
            key: format!("checkpoints/{owner}/{id}/{}/{sha256}", self.attempt),
            bytes: bytes.len(),
            sha256,
        };
        let upload = retry_measured(OPERATION_BUDGET, Some(&self.pressure), || async {
            let url = self.url(id, &object, true).await?;
            let response = self
                .client
                .request(Method::PUT, url)
                .header(reqwest::header::IF_NONE_MATCH, "*")
                .body(bytes.clone())
                .send()
                .await
                .map_err(reqwest::Error::without_url)?;
            let stored = response.status().is_success();
            self.report_usage(id, &object, true, bytes.len(), stored)
                .await;
            if response.status() != reqwest::StatusCode::PRECONDITION_FAILED {
                response
                    .error_for_status()
                    .map_err(reqwest::Error::without_url)?;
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

    pub async fn get<T: DeserializeOwned>(&self, id: Uuid, object: &CheckpointObject) -> Result<T> {
        Ok(serde_json::from_slice(&self.get_bytes(id, object).await?)?)
    }

    pub async fn get_bytes(&self, id: Uuid, object: &CheckpointObject) -> Result<Vec<u8>> {
        retry_measured(OPERATION_BUDGET, Some(&self.pressure), || async {
            let url = self.url(id, object, false).await?;
            let response = self
                .client
                .get(url)
                .send()
                .await
                .map_err(reqwest::Error::without_url)?;
            if !response.status().is_success() {
                self.report_usage(id, object, false, 0, false).await;
            }
            let mut response = response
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
            self.report_usage(id, object, false, bytes.len(), false)
                .await;
            ensure!(
                bytes.len() == object.bytes && hex::encode(Sha256::digest(&bytes)) == object.sha256,
                "checkpoint checksum mismatch"
            );
            Ok(bytes)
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
        let permit = self
            .credits
            .clone()
            .acquire_many_owned(credits(bytes))
            .await?;
        self.pending.lock().unwrap().push_back(InFlight {
            ordinal,
            began: Instant::now(),
            _credit: permit,
        });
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

struct Entry {
    ordinal: u64,
    pending: PendingFrame,
    received: Instant,
    _credit: OwnedSemaphorePermit,
}

pub struct Writer {
    entries: mpsc::Sender<Entry>,
    flow: Flow,
    credits: Arc<Semaphore>,
    task: tokio::task::JoinHandle<Result<()>>,
}

impl Writer {
    pub fn new(storage: Storage, reports: mpsc::Sender<Report>, id: Uuid, flow: Flow) -> Self {
        let (entries, receiver) = mpsc::channel(64);
        Self {
            entries,
            task: tokio::spawn(upload(
                storage,
                reports,
                id,
                receiver,
                flow.pressure.clone(),
            )),
            flow,
            credits: Arc::new(Semaphore::new(CHECKPOINT_WINDOW)),
        }
    }

    pub async fn frame(
        &mut self,
        reports: &mpsc::Sender<Report>,
        id: Uuid,
        ordinal: u64,
        frame: Frame,
    ) -> Result<()> {
        let bytes = serde_json::to_vec(&frame)?.len();
        ensure!(
            bytes <= WORKER_MESSAGE_LIMIT - 1024,
            "checkpoint frame exceeds worker message limit"
        );
        let pending = PendingFrame { frame, bytes };
        watched_wait(
            Some(reports),
            id,
            WaitKind::CheckpointAcknowledgement,
            None,
            &self.flow.pressure,
            self.flow.reserve(ordinal, bytes),
        )
        .await?;
        let entry = watched_wait(
            Some(reports),
            id,
            WaitKind::CheckpointCredits,
            None,
            &self.flow.pressure,
            self.reserve(ordinal, pending.clone()),
        )
        .await?;
        reports
            .send(Report::Frame {
                id,
                ordinal,
                pending,
            })
            .await?;
        self.enqueue(entry).await?;
        Ok(())
    }

    pub async fn replay(&mut self, first: u64, tail: Vec<PendingFrame>) -> Result<()> {
        for (offset, pending) in tail.into_iter().enumerate() {
            let entry = self.reserve(first + offset as u64, pending).await?;
            self.enqueue(entry).await?;
        }
        Ok(())
    }

    async fn enqueue(&mut self, entry: Entry) -> Result<()> {
        if self.entries.send(entry).await.is_err() {
            self.finish().await?;
            anyhow::bail!("checkpoint upload stopped before accepting a frame");
        }
        Ok(())
    }

    async fn reserve(&self, ordinal: u64, pending: PendingFrame) -> Result<Entry> {
        let credits = credits(pending.bytes);
        let start = Instant::now();
        let permit = self.credits.clone().acquire_many_owned(credits).await?;
        {
            let mut pressure = self.flow.pressure.lock().unwrap();
            pressure.credit_wait_ms += millis(start.elapsed());
            pressure.buffered_bytes += pending.bytes as u64;
            pressure.high_water_bytes = pressure.high_water_bytes.max(pressure.buffered_bytes);
        }
        Ok(Entry {
            ordinal,
            pending,
            received: start,
            _credit: permit,
        })
    }

    pub async fn finish(&mut self) -> Result<()> {
        let (closed, receiver) = mpsc::channel(1);
        drop(receiver);
        drop(std::mem::replace(&mut self.entries, closed));
        (&mut self.task).await??;
        Ok(())
    }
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

impl Drop for Writer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn upload(
    storage: Storage,
    reports: mpsc::Sender<Report>,
    id: Uuid,
    queue: mpsc::Receiver<Entry>,
    pressure: Measurements,
) -> Result<()> {
    // Storage operations overlap, and results are emitted in ordinal order even
    // if the second PUT finishes first. Every batch holds the same entry credits.
    let batches = stream::unfold(queue, |mut queue| async move {
        next_batch(&mut queue).await.map(|entries| (entries, queue))
    });
    futures::pin_mut!(batches);
    let mut writes = batches
        .map(|entries| {
            let storage = &storage;
            async move {
                let first = entries[0].ordinal;
                let upload_began = Instant::now();
                let age_ms = millis(entries[0].received.elapsed());
                ensure!(
                    entries
                        .iter()
                        .enumerate()
                        .all(|(i, entry)| entry.ordinal == first + i as u64),
                    "checkpoint batch gap"
                );
                let frames: Vec<_> = entries.iter().map(|entry| &entry.pending.frame).collect();
                let object = storage.put(id, &frames).await?;
                let batch = CheckpointBatch {
                    first,
                    end: first + frames.len() as u64,
                    object,
                };
                let upload_ms = millis(upload_began.elapsed());
                Ok::<_, anyhow::Error>((batch, entries, age_ms, upload_ms))
            }
        })
        .buffered(2);
    let mut last_sample = Instant::now();
    while let Some(result) = writes.next().await {
        let (batch, entries, age_ms, upload_ms) = result?;
        let bytes = batch.object.bytes as u64;
        reports.send(Report::BatchSaved { id, batch }).await?;
        let sample = {
            let mut pressure = pressure.lock().unwrap();
            pressure.batches += 1;
            pressure.batch_bytes += bytes;
            pressure.batch_age_ms += age_ms;
            pressure.upload_ms += upload_ms;
            pressure.buffered_bytes = pressure
                .buffered_bytes
                .saturating_sub(entries.iter().map(|e| e.pending.bytes as u64).sum());
            *pressure
        };
        if last_sample.elapsed() >= Duration::from_secs(3) {
            reports
                .send(Report::CheckpointMeasurement {
                    id,
                    pressure: sample,
                    recovery: None,
                })
                .await?;
            last_sample = Instant::now();
        }
        // Return credits after the gateway's acknowledgement is queued ahead of new frames.
        drop(entries);
    }
    Ok(())
}

async fn next_batch(queue: &mut mpsc::Receiver<Entry>) -> Option<Vec<Entry>> {
    let entry = queue.recv().await?;
    let mut bytes = entry.pending.bytes;
    let mut entries = vec![entry];
    let deadline = Instant::now() + BATCH_DELAY;
    while bytes < BATCH_BYTES {
        let entry = tokio::select! {
            biased;
            _ = sleep_until(deadline) => None,
            entry = queue.recv() => entry,
        };
        let Some(entry) = entry else { break };
        bytes += entry.pending.bytes;
        entries.push(entry);
    }
    Some(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires loopback networking"]
    async fn worker_uploads_a_batch_directly_and_can_read_it_after_acknowledgment() {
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
        let (reports, mut events) = mpsc::channel(8);
        let mut writer = Writer::new(storage.clone(), reports.clone(), id, Flow::new());
        writer
            .frame(
                &reports,
                id,
                0,
                Frame {
                    chunk: None,
                    events: vec![json!({"delta":"one"})],
                },
            )
            .await
            .unwrap();
        writer
            .frame(
                &reports,
                id,
                1,
                Frame {
                    chunk: None,
                    events: vec![json!({"delta":"two"})],
                },
            )
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), writer.finish())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            events.recv().await,
            Some(Report::Frame { ordinal: 0, .. })
        ));
        assert!(matches!(
            events.recv().await,
            Some(Report::Frame { ordinal: 1, .. })
        ));
        let Some(Report::BatchSaved { batch, .. }) = events.recv().await else {
            panic!("expected a durable batch");
        };
        assert_eq!((batch.first, batch.end), (0, 2));
        let frames: Vec<Frame> = storage.get(id, &batch.object).await.unwrap();
        assert_eq!(frames[1].events[0]["delta"], "two");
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
    #[ignore = "requires loopback networking"]
    async fn two_overlapping_puts_report_durability_in_ordinal_order() {
        use axum::{
            Json, Router,
            body::Bytes as AxumBytes,
            routing::{post, put},
        };
        use serde_json::json;
        use tokio::sync::Notify;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let second_finished = Arc::new(Notify::new());
        let first_release = Arc::new(Notify::new());
        let server = Router::new()
            .route(
                "/sign",
                post(move || async move { Json(json!({"url":format!("http://{address}/put")})) }),
            )
            .route(
                "/put",
                put({
                    let second_finished = second_finished.clone();
                    let first_release = first_release.clone();
                    move |body: AxumBytes| {
                        let second_finished = second_finished.clone();
                        let first_release = first_release.clone();
                        async move {
                            if body.windows(12).any(|bytes| bytes == b"first-object") {
                                first_release.notified().await;
                            } else {
                                second_finished.notify_one();
                            }
                            StatusCode::OK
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
        let (reports, mut events) = mpsc::channel(8);
        let id = Uuid::new_v4();
        let mut writer = Writer::new(storage, reports.clone(), id, Flow::new());
        for (ordinal, marker) in ["first-object", "second-object"].into_iter().enumerate() {
            writer
                .frame(
                    &reports,
                    id,
                    ordinal as u64,
                    Frame {
                        chunk: None,
                        events: vec![json!({"marker":marker,"padding":"x".repeat(BATCH_BYTES)})],
                    },
                )
                .await
                .unwrap();
        }
        tokio::time::timeout(Duration::from_secs(5), second_finished.notified())
            .await
            .unwrap();
        assert!(matches!(
            events.recv().await,
            Some(Report::Frame { ordinal: 0, .. })
        ));
        assert!(matches!(
            events.recv().await,
            Some(Report::Frame { ordinal: 1, .. })
        ));
        assert!(events.try_recv().is_err());
        first_release.notify_one();
        for ordinal in 0..2 {
            let report = tokio::time::timeout(Duration::from_secs(5), events.recv())
                .await
                .unwrap();
            assert!(
                matches!(report, Some(Report::BatchSaved {batch,..}) if batch.first == ordinal && batch.end == ordinal+1)
            );
        }
        writer.finish().await.unwrap();
        server.abort();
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
