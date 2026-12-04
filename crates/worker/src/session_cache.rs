use crate::{Config, checkpoint::Storage, engine, gpu_checkpoint, telemetry::Phase};
use anyhow::{Result, ensure};
use futures::{StreamExt, stream::FuturesUnordered};
use inferic_protocol::{
    GPU_CACHE_BLOCK_LIMIT, GpuCheckpoint, GpuFile, Report, SESSION_CACHE_BYTES,
    SESSION_CACHE_SLOTS, SessionSnapshot,
};
use reqwest::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    fs,
    sync::mpsc,
    time::{Instant, sleep, timeout, timeout_at},
};
use uuid::Uuid;

const IMPORT_LIMIT: Duration = Duration::from_secs(20);
const MAX_SNAPSHOT_FILES: usize = 32_768;

pub struct SessionCache {
    compatibility: String,
    root: PathBuf,
    budget: u64,
    storage: Storage,
    local: tokio::sync::Mutex<VecDeque<SessionSnapshot>>,
    pub retained: Arc<Mutex<HashSet<String>>>,
}

impl SessionCache {
    pub async fn new(
        config: &Config,
        engine: &engine::Engine,
        cache: &Path,
        storage: &Storage,
    ) -> Option<Arc<Self>> {
        if !engine.baseline.gpu_checkpoint {
            return None;
        }
        let platform = engine::gpu_platform().await?;
        let identity = serde_json::json!([
            "session-cache-v2",
            config.image,
            config.revision,
            platform,
            std::env::consts::ARCH,
            engine.baseline.kv_dtype,
            engine.baseline.speculation,
        ]);
        Some(Arc::new(Self {
            compatibility: hex::encode(Sha256::digest(identity.to_string())),
            root: cache.to_owned(),
            budget: (config.handoff.staging_cache_gib << 30).saturating_sub(512 << 20),
            storage: storage.for_sessions(),
            local: Default::default(),
            retained: Arc::default(),
        }))
    }

    pub async fn restore(&self, session: Option<&str>) {
        let Ok(Ok(snapshots)) = timeout(
            Duration::from_secs(2),
            self.storage.session_snapshots(&self.compatibility, session),
        )
        .await
        else {
            return;
        };
        let deadline = Instant::now() + IMPORT_LIMIT;
        for snapshot in snapshots.into_iter().take(SESSION_CACHE_SLOTS) {
            if timeout_at(deadline, self.stage(snapshot, session.is_some()))
                .await
                .is_err()
            {
                break;
            }
        }
    }

    pub async fn expire(&self) {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            if let Ok(mut local) = self.local.try_lock() {
                while local
                    .front()
                    .is_some_and(|snapshot| snapshot.expires <= now())
                {
                    if let Some(snapshot) = local.pop_front() {
                        self.remove_files(snapshot).await;
                    }
                }
            }
        }
    }

    async fn remove_files(&self, snapshot: SessionSnapshot) {
        for file in snapshot.gpu.files {
            self.retained.lock().unwrap().remove(&file.path);
            let _ = fs::remove_file(self.root.join("blocks").join(&file.path)).await;
        }
    }

    async fn stage(&self, snapshot: SessionSnapshot, matching: bool) {
        let bytes = snapshot_bytes(&snapshot);
        if self.compatibility != snapshot.compatibility || bytes > self.budget {
            return;
        }
        let mut local = self.local.lock().await;
        let now = now();
        if snapshot.expires <= now || local.iter().any(|entry| entry.id == snapshot.id) {
            return;
        }
        if let Some(index) = local
            .iter()
            .position(|entry| entry.session == snapshot.session)
            && let Some(previous) = local.remove(index)
        {
            self.remove_files(previous).await;
        }
        // Prefer the newest snapshot on boot. A matching request may replace an older
        // cached snapshot to make space for the session the client is continuing.
        let mut reserved = local.iter().map(snapshot_bytes).sum::<u64>();
        while let Some(entry) = local.front().filter(|entry| {
            entry.expires <= now
                || local.len() >= SESSION_CACHE_SLOTS
                || reserved.saturating_add(bytes) > self.budget
        }) {
            if !matching && entry.expires > now && entry.expires >= snapshot.expires {
                return;
            }
            let entry = local.pop_front().unwrap();
            reserved = reserved.saturating_sub(snapshot_bytes(&entry));
            self.remove_files(entry).await;
        }
        let mut reservation = ImportReservation {
            retained: &self.retained,
            paths: snapshot
                .gpu
                .files
                .iter()
                .map(|file| file.path.clone())
                .collect(),
            keep: false,
        };
        self.retained
            .lock()
            .unwrap()
            .extend(reservation.paths.iter().cloned());
        if gpu_checkpoint::import(
            &self.root,
            &self.storage,
            snapshot.id,
            &snapshot.gpu,
            |_| {},
        )
        .await
        .is_ok()
        {
            reservation.keep = true;
            local.push_back(snapshot);
            local
                .make_contiguous()
                .sort_by_key(|snapshot| snapshot.expires);
        }
    }

    pub async fn export(
        &self,
        client: &Client,
        reports: &mpsc::Sender<Report>,
        deadline: Instant,
        concurrency: usize,
        remove_uploaded: bool,
    ) -> Vec<SessionSnapshot> {
        let phase = Phase::start_now(
            reports,
            "session_kv_export",
            "Save recent session KV",
            None,
            None,
        );
        match self
            .upload(client, deadline, concurrency, remove_uploaded)
            .await
        {
            Ok((snapshots, failed)) if !snapshots.is_empty() => {
                let count = snapshots.len();
                let blocks: usize = snapshots
                    .iter()
                    .map(|snapshot| snapshot.gpu.files.len())
                    .sum();
                let mut detail =
                    format!("Uploaded GPU cache for {count} recent sessions ({blocks} blocks).");
                if failed > 0 {
                    detail.push_str(&format!(" {failed} block transfers did not finish."));
                }
                phase.finish_now(inferic_protocol::PhaseStatus::Done, Some(detail), None);
                snapshots
            }
            Ok(_) => {
                phase.finish_now(inferic_protocol::PhaseStatus::Skipped,
                    Some("No recent session had every cache group available within the export budget.".into()), None);
                Vec::new()
            }
            Err(error) => {
                phase.finish_now(
                    inferic_protocol::PhaseStatus::Failed,
                    Some(format!("{error:#}")),
                    None,
                );
                Vec::new()
            }
        }
    }

    async fn upload(
        &self,
        client: &Client,
        deadline: Instant,
        concurrency: usize,
        remove_uploaded: bool,
    ) -> Result<(Vec<SessionSnapshot>, usize)> {
        let candidates: Vec<Candidate> = timeout_at(
            deadline.min(Instant::now() + Duration::from_secs(3)),
            async {
                Ok::<_, anyhow::Error>(
                    client
                        .post(engine::session_snapshot_url())
                        .send()
                        .await?
                        .error_for_status()?
                        .json()
                        .await?,
                )
            },
        )
        .await??;
        ensure!(
            candidates.len() <= SESSION_CACHE_SLOTS,
            "too many local sessions"
        );
        let blocks = self.root.join("blocks");
        let done = self.root.join("sessions.done");
        let mut uploads = Vec::new();
        for candidate in candidates {
            ensure!(
                inferic_artifacts::valid_digest(&candidate.session)
                    && candidate.paths.len() <= MAX_SNAPSHOT_FILES,
                "invalid local session snapshot"
            );
            let mut paths = candidate.paths;
            let mut seen = HashSet::new();
            paths.retain(|path| seen.insert(path.clone()));
            uploads.push(SnapshotUpload {
                snapshot: SessionSnapshot {
                    id: Uuid::new_v4(),
                    session: candidate.session,
                    compatibility: self.compatibility.clone(),
                    expires: 0,
                    gpu: GpuCheckpoint {
                        worker: self.storage.attempt,
                        files: Vec::new(),
                    },
                },
                paths: paths.into(),
                files: HashMap::new(),
            });
        }
        let mut pending = FuturesUnordered::new();
        let mut failed = 0;
        let mut reserved = 0u64;
        let mut exhausted = false;
        let mut waiting = VecDeque::new();
        while !uploads.is_empty() && Instant::now() < deadline {
            if pending.len() < concurrency && !exhausted {
                for (index, upload) in uploads.iter_mut().enumerate() {
                    waiting.clear();
                    while pending.len() < concurrency {
                        let Some(path) = upload.paths.pop_front() else {
                            break;
                        };
                        let Some(block) = gpu_checkpoint::cache_block(&blocks, &path) else {
                            continue;
                        };
                        let source = blocks.join(&path);
                        let Ok(metadata) = source.metadata() else {
                            waiting.push_back(path);
                            continue;
                        };
                        let size = metadata.len();
                        if size == 0 || size > GPU_CACHE_BLOCK_LIMIT as u64 {
                            continue;
                        }
                        if reserved.saturating_add(size) > SESSION_CACHE_BYTES {
                            exhausted = true;
                            break;
                        }
                        reserved += size;
                        let storage = &self.storage;
                        let id = upload.snapshot.id;
                        pending.push(async move {
                            // Storage can retry transient errors within the shared export deadline.
                            let result =
                                gpu_checkpoint::upload_session_block(storage, id, block).await;
                            if remove_uploaded && result.is_ok() {
                                let _ = fs::remove_file(source).await;
                            }
                            (index, size, result)
                        });
                    }
                    upload.paths.append(&mut waiting);
                    if pending.len() >= concurrency || exhausted {
                        break;
                    }
                }
            }
            if pending.is_empty()
                && (exhausted
                    || done.is_file()
                    || uploads.iter().all(|upload| upload.paths.is_empty()))
            {
                break;
            }
            tokio::select! {
                Some((index, size, result)) = pending.next(), if !pending.is_empty() => {
                    if let Ok((layout, group, file)) = result {
                        uploads[index].files.entry(layout).or_default().push((group, file));
                    } else {
                        failed += 1;
                        reserved = reserved.saturating_sub(size);
                        exhausted = false;
                    }
                }
                _ = sleep(Duration::from_millis(100)) => {},
                _ = tokio::time::sleep_until(deadline) => break,
            }
        }
        let mut snapshots = Vec::new();
        for upload in uploads {
            if let Some(snapshot) = upload.finish(&blocks).await {
                snapshots.push(snapshot);
            }
        }
        Ok((snapshots, failed + pending.len()))
    }
}

struct ImportReservation<'a> {
    retained: &'a Mutex<HashSet<String>>,
    paths: Vec<String>,
    keep: bool,
}

impl Drop for ImportReservation<'_> {
    fn drop(&mut self) {
        if !self.keep {
            let mut retained = self.retained.lock().unwrap();
            for path in &self.paths {
                retained.remove(path);
            }
        }
    }
}

#[derive(Deserialize)]
struct Candidate {
    session: String,
    paths: Vec<String>,
}

struct SnapshotUpload {
    snapshot: SessionSnapshot,
    paths: VecDeque<String>,
    files: HashMap<String, Vec<(u32, GpuFile)>>,
}

impl SnapshotUpload {
    async fn finish(mut self, blocks: &Path) -> Option<SessionSnapshot> {
        for (layout, files) in self.files {
            let Some(required) = gpu_checkpoint::layout_groups(blocks, &layout).await else {
                continue;
            };
            let groups: HashSet<_> = files.iter().map(|(group, _)| *group).collect();
            if required.is_subset(&groups) {
                self.snapshot
                    .gpu
                    .files
                    .extend(files.into_iter().map(|(_, file)| file));
            }
        }
        (!self.snapshot.gpu.files.is_empty()).then_some(self.snapshot)
    }
}

fn snapshot_bytes(snapshot: &SessionSnapshot) -> u64 {
    snapshot
        .gpu
        .files
        .iter()
        .map(|file| file.object.bytes as u64)
        .sum()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use inferic_protocol::CheckpointObject;

    #[tokio::test]
    async fn snapshot_requires_every_group_in_the_layout() {
        let root = std::env::temp_dir().join(format!("inferic-session-{}", Uuid::new_v4()));
        fs::create_dir_all(root.join("layout")).await.unwrap();
        fs::write(
            root.join("layout/config.json"),
            r#"{"kv_cache_groups":[{},{},{},{}]}"#,
        )
        .await
        .unwrap();
        let upload = |groups: &[u32]| SnapshotUpload {
            snapshot: SessionSnapshot {
                id: Uuid::new_v4(),
                session: String::new(),
                compatibility: String::new(),
                expires: 0,
                gpu: GpuCheckpoint {
                    worker: Uuid::new_v4(),
                    files: Vec::new(),
                },
            },
            paths: VecDeque::new(),
            files: HashMap::from([(
                "layout".to_owned(),
                groups
                    .iter()
                    .copied()
                    .map(|group| {
                        (
                            group,
                            GpuFile {
                                path: format!("layout_r0/abc/de_g{group}/fixture.bin"),
                                object: CheckpointObject {
                                    key: String::new(),
                                    bytes: 55_705_600,
                                    sha256: String::new(),
                                },
                            },
                        )
                    })
                    .collect(),
            )]),
        };
        assert!(upload(&[0, 1, 2]).finish(&root).await.is_none());
        assert_eq!(
            upload(&[0, 1, 2, 3])
                .finish(&root)
                .await
                .unwrap()
                .gpu
                .files
                .len(),
            4
        );
        fs::write(root.join("layout/inferic-groups.json"), "[0,2,4,6]")
            .await
            .unwrap();
        assert!(upload(&[0, 1, 2, 3]).finish(&root).await.is_none());
        assert!(upload(&[0, 2, 4, 6]).finish(&root).await.is_some());
        fs::remove_dir_all(root).await.unwrap();
    }
}
