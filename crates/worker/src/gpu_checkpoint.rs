use crate::{checkpoint::Storage, storage::verify_file_digest, telemetry::Phase};
use anyhow::{Context, Result, ensure};
use futures::{StreamExt, stream, stream::FuturesUnordered};
use inferic_protocol::{
    GPU_CACHE_BLOCK_LIMIT, GpuCheckpoint, GpuFile, PhaseStatus, Report, Transfer,
};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
    time::Duration,
};
use tokio::{
    fs,
    sync::mpsc,
    time::{Instant, MissedTickBehavior, interval, sleep_until, timeout},
};
use uuid::Uuid;

const CONNECTOR: &str = include_str!("../inferic_kv.py");
pub const MOUNT: &str = "/inferic-kv";
pub const TRANSFER: &str = r#"{"kv_connector":"InfericOffloadingConnector","kv_connector_module_path":"inferic_kv","kv_role":"kv_both","kv_connector_extra_config":{"spec_name":"TieringOffloadingSpec","cpu_bytes_to_use":2147483648,"offload_prompt_only":false,"secondary_tiers":[{"type":"fs","root_dir":"/inferic-kv/blocks"}]}}"#;

const ACTIVE_CACHE_PATHS: &str = "active-cache.json";
const DISCOVERY_INTERVAL: Duration = Duration::from_millis(50);
const UPLOAD_BUDGET: Duration = Duration::from_secs(8);

pub async fn prepare(root: &Path, cache_gib: u64) -> Result<PathBuf> {
    let root = root.join("handoff-kv");
    let blocks = root.join("blocks");
    fs::create_dir_all(&blocks).await?;
    if let Err(error) = crate::startup_storage::mount_tmpfs(&blocks, cache_gib << 30, false).await {
        tracing::warn!(%error, "using the boot disk for GPU checkpoint staging");
    }
    fs::write(root.join("inferic_kv.py"), CONNECTOR).await?;
    Ok(root)
}

pub async fn maintain(root: &Path, cache_gib: u64) {
    let mut timer = interval(Duration::from_secs(15));
    timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // Reserve most of the staging space for the bulk attention export.
    let target = cache_gib << 28;
    loop {
        timer.tick().await;
        let root = root.to_owned();
        let result = tokio::task::spawn_blocking(move || prune(&root, target)).await;
        if let Err(error) = result
            .context("GPU cache maintenance task")
            .and_then(|result| result)
        {
            tracing::debug!(%error, "could not trim GPU checkpoint staging");
        }
    }
}

pub struct Export {
    pub checkpoint: Option<GpuCheckpoint>,
    pub discovered: usize,
    pub uploaded: usize,
    pub groups: usize,
    pub failed: usize,
}

#[derive(Clone, Copy, Default)]
struct ExportProgress {
    discovered: usize,
    staged_groups: GroupCoverage,
    read: usize,
    read_bytes: u64,
    uploaded: usize,
    uploaded_bytes: u64,
    uploaded_groups: GroupCoverage,
    failed: usize,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct GroupCoverage {
    found: usize,
    required: usize,
}

impl GroupCoverage {
    fn observe(&mut self, groups: &HashSet<u32>, required: &HashSet<u32>) {
        let candidate = Self {
            found: required.intersection(groups).count(),
            required: required.len(),
        };
        if self.required == 0 || candidate.found * self.required > self.found * candidate.required {
            *self = candidate;
        }
    }

    fn complete(self) -> bool {
        self.required > 0 && self.found == self.required
    }

    fn transfer(self) -> Transfer {
        block_progress(self.found, self.required, 0)
    }
}

fn block_progress(files: usize, total_files: usize, bytes: u64) -> Transfer {
    Transfer {
        bytes,
        total_bytes: 0,
        files,
        total_files,
    }
}

#[derive(Default)]
struct ReadProgress {
    blocks: AtomicUsize,
    bytes: AtomicU64,
}

impl ReadProgress {
    fn sample(&self, progress: &mut ExportProgress) {
        progress.read = self.blocks.load(Relaxed);
        progress.read_bytes = self.bytes.load(Relaxed);
    }
}

struct ExportPhases<'a> {
    discover: Phase<'a>,
    staged_groups: Phase<'a>,
    upload: Phase<'a>,
    read: Phase<'a>,
    uploaded_groups: Phase<'a>,
}

impl<'a> ExportPhases<'a> {
    fn start(reports: &'a mpsc::Sender<Report>, concurrency: usize) -> Self {
        fn phase<'a>(
            reports: &'a mpsc::Sender<Report>,
            key: &'static str,
            title: &'static str,
            detail: &'static str,
            progress: Transfer,
        ) -> Phase<'a> {
            Phase::start_now(reports, key, title, Some(detail.into()), Some(progress))
        }
        let empty = block_progress(0, 0, 0);
        Self {
            discover: phase(
                reports,
                "gpu_export/discover",
                "Discover staged cache blocks",
                "Look for completed files as vLLM stages them.",
                empty,
            ),
            staged_groups: phase(
                reports,
                "gpu_export/discover/groups",
                "Detect staged cache groups",
                "Look for attention and recurrent blocks in the same cache layout.",
                empty,
            ),
            upload: Phase::start_now(
                reports,
                "gpu_export/upload",
                "Upload blocks to Object Storage",
                Some(format!(
                    "Up to {concurrency} uploads run concurrently. The total grows as more blocks are discovered."
                )),
                Some(empty),
            ),
            read: phase(
                reports,
                "gpu_export/upload/read",
                "Read staged cache files",
                "Read each completed cache file within the block size limit.",
                empty,
            ),
            uploaded_groups: phase(
                reports,
                "gpu_export/upload/groups",
                "Check uploaded cache groups",
                "A usable checkpoint needs uploaded blocks from every cache group in one layout.",
                empty,
            ),
        }
    }

    fn progress(&self, progress: ExportProgress, previous: ExportProgress) {
        if progress.discovered != previous.discovered {
            self.discover
                .progress(None, Some(block_progress(progress.discovered, 0, 0)));
        }
        if progress.staged_groups != previous.staged_groups {
            self.staged_groups
                .progress(None, Some(progress.staged_groups.transfer()));
        }
        if (progress.uploaded, progress.discovered, progress.failed)
            != (previous.uploaded, previous.discovered, previous.failed)
        {
            self.upload.progress(
                (progress.failed > 0)
                    .then(|| format!("Transfer failures so far: {}.", progress.failed)),
                Some(block_progress(
                    progress.uploaded,
                    progress.discovered,
                    progress.uploaded_bytes,
                )),
            );
        }
        if (progress.read, progress.discovered) != (previous.read, previous.discovered) {
            self.read.progress(
                None,
                Some(block_progress(
                    progress.read,
                    progress.discovered,
                    progress.read_bytes,
                )),
            );
        }
        if progress.uploaded_groups != previous.uploaded_groups {
            self.uploaded_groups
                .progress(None, Some(progress.uploaded_groups.transfer()));
        }
    }

    fn finish(self, progress: ExportProgress, scan_error: Option<&anyhow::Error>) {
        let discovered = progress.discovered;
        let discovery_status = if scan_error.is_some() {
            PhaseStatus::Failed
        } else if discovered == 0 {
            PhaseStatus::Skipped
        } else {
            PhaseStatus::Done
        };
        let groups_status = |coverage: GroupCoverage| {
            if coverage.complete() {
                PhaseStatus::Done
            } else {
                PhaseStatus::Skipped
            }
        };
        let copy_status = |count| {
            if discovered == 0 {
                PhaseStatus::Skipped
            } else if count == discovered {
                PhaseStatus::Done
            } else {
                PhaseStatus::Interrupted
            }
        };
        self.discover.finish_now(
            discovery_status,
            scan_error.map(|error| format!("{error:#}")).or_else(|| {
                (discovered == 0)
                    .then(|| "No completed cache files appeared before the deadline.".into())
            }),
            Some(block_progress(discovered, 0, 0)),
        );
        self.staged_groups.finish_now(
            groups_status(progress.staged_groups),
            (!progress.staged_groups.complete())
                .then(|| "Discovery found no single layout with every cache group.".into()),
            Some(progress.staged_groups.transfer()),
        );
        self.read.finish_now(
            copy_status(progress.read),
            None,
            Some(block_progress(
                progress.read,
                discovered,
                progress.read_bytes,
            )),
        );
        self.upload.finish_now(
            if progress.uploaded == 0 && progress.failed > 0 {
                PhaseStatus::Failed
            } else {
                copy_status(progress.uploaded)
            },
            if progress.failed > 0 {
                Some(format!("Transfer failures: {}.", progress.failed))
            } else {
                (progress.uploaded < discovered)
                    .then(|| "The export window closed with transfers unfinished.".into())
            },
            Some(block_progress(
                progress.uploaded,
                discovered,
                progress.uploaded_bytes,
            )),
        );
        self.uploaded_groups.finish_now(
            groups_status(progress.uploaded_groups),
            (!progress.uploaded_groups.complete())
                .then(|| "No cache layout had uploads from every group.".into()),
            Some(progress.uploaded_groups.transfer()),
        );
    }
}

pub async fn export(
    root: &Path,
    storage: &Storage,
    reports: &mpsc::Sender<Report>,
    deadline: Instant,
    concurrency: usize,
    mut upload_progress: impl FnMut(Transfer),
) -> Result<Export> {
    let activate = Phase::start_now(
        reports,
        "gpu_export/activate",
        "Enable GPU cache export",
        None,
        None,
    );
    if let Err(error) = fs::write(root.join("export"), [])
        .await
        .context("enable vLLM cache offloading")
    {
        activate.finish_now(PhaseStatus::Failed, Some(format!("{error:#}")), None);
        return Err(error);
    }
    activate.finish_now(
        PhaseStatus::Done,
        Some("Enabled bulk cache offloading for the remaining inference work.".into()),
        None,
    );
    let phases = ExportPhases::start(reports, concurrency);
    let blocks = root.join("blocks");
    let mut files = Vec::new();
    let mut layouts = HashMap::<String, HashSet<u32>>::new();
    let mut discovered = HashSet::new();
    let mut staged_layouts = HashMap::<String, HashSet<u32>>::new();
    let mut required_groups = HashMap::new();
    let mut pending = VecDeque::new();
    let reads = ReadProgress::default();
    let mut copies = FuturesUnordered::new();
    let mut scanner: Option<tokio::task::JoinHandle<Result<Vec<CacheBlock>>>> = None;
    let mut timer = interval(DISCOVERY_INTERVAL);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut updates = interval(Duration::from_secs(1));
    updates.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut progress = ExportProgress::default();
    let mut previous = progress;
    let result = loop {
        if Instant::now() >= deadline {
            break Ok(());
        }
        while copies.len() < concurrency {
            let Some(block) = pending.pop_front() else {
                break;
            };
            copies.push(timeout(UPLOAD_BUDGET, upload(storage, block, &reads)));
        }
        tokio::select! {
            _ = sleep_until(deadline) => break Ok(()),
            _ = timer.tick(), if scanner.is_none() => {
                let blocks = blocks.clone();
                let active = root.join(ACTIVE_CACHE_PATHS);
                scanner = Some(tokio::task::spawn_blocking(move || scan_active(&blocks, &active)));
            }
            result = async { scanner.as_mut().unwrap().await }, if scanner.is_some() => {
                scanner = None;
                let found = match result.context("GPU cache discovery task").and_then(|result| result) {
                    Ok(found) => found,
                    Err(error) => break Err(error),
                };
                for block in found {
                    if discovered.insert(block.path.clone()) {
                        progress.discovered += 1;
                        let groups = staged_layouts.entry(block.layout.clone()).or_default();
                        // A newly discovered cache group should not wait behind bulk attention.
                        if groups.insert(block.group) {
                            if !required_groups.contains_key(&block.layout)
                                && let Some(required) = layout_groups(&blocks, &block.layout).await
                            {
                                required_groups.insert(block.layout.clone(), required);
                            }
                            if let Some(required) = required_groups.get(&block.layout) {
                                progress.staged_groups.observe(groups, required);
                            }
                            pending.push_front(block);
                        } else {
                            pending.push_back(block);
                        }
                    }
                }
            }
            Some(result) = copies.next(), if !copies.is_empty() => {
                let result = result.context("GPU cache block upload timed out").and_then(|result| result);
                match result {
                    Ok((layout, group, file)) => {
                        let required = required_groups.get(&layout);
                        let groups = layouts.entry(layout).or_default();
                        groups.insert(group);
                        if let Some(required) = required {
                            progress.uploaded_groups.observe(groups, required);
                        }
                        progress.uploaded_bytes += file.object.bytes as u64;
                        files.push(file);
                        progress.uploaded += 1;
                    }
                    Err(error) => {
                        progress.failed += 1;
                        tracing::debug!(%error, "cache block export failed");
                    }
                }
            }
            _ = updates.tick() => {
                reads.sample(&mut progress);
                phases.progress(progress, previous);
                if progress.uploaded != previous.uploaded {
                    upload_progress(block_progress(progress.uploaded, 0, progress.uploaded_bytes));
                }
                previous = progress;
            }
        }
    };
    drop(copies);
    reads.sample(&mut progress);
    let mut complete_layouts = HashSet::new();
    for (layout, groups) in &staged_layouts {
        let required = match required_groups.get(layout) {
            Some(required) => Some(required.clone()),
            None => layout_groups(&blocks, layout).await,
        };
        if let Some(required) = required {
            progress.staged_groups.observe(groups, &required);
            if let Some(uploaded) = layouts.get(layout) {
                progress.uploaded_groups.observe(uploaded, &required);
                if required.is_subset(uploaded) {
                    complete_layouts.insert(layout.clone());
                }
            }
        }
    }
    phases.finish(progress, result.as_ref().err());
    result?;

    let manifest = Phase::start_now(
        reports,
        "gpu_export/manifest",
        "Assemble checkpoint manifest",
        Some("Select uploaded blocks from layouts that cover every cache group.".into()),
        None,
    );
    files.retain(|file| {
        cache_layout(&file.path).is_some_and(|layout| complete_layouts.contains(layout))
    });
    if files.is_empty() {
        manifest.finish_now(
            PhaseStatus::Skipped,
            Some("No uploaded cache layout covered every cache group.".into()),
            None,
        );
    } else {
        let bytes = files.iter().map(|file| file.object.bytes as u64).sum();
        manifest.finish_now(
            PhaseStatus::Done,
            Some("Checkpoint manifest is ready to send to the gateway.".into()),
            Some(block_progress(files.len(), files.len(), bytes)),
        );
    }
    Ok(Export {
        discovered: progress.discovered,
        uploaded: progress.uploaded,
        groups: progress.uploaded_groups.found,
        failed: progress.failed,
        checkpoint: (!files.is_empty()).then_some(GpuCheckpoint {
            worker: storage.attempt,
            files,
        }),
    })
}

async fn upload(
    storage: &Storage,
    block: CacheBlock,
    reads: &ReadProgress,
) -> Result<(String, u32, GpuFile)> {
    let bytes = fs::read(block.source).await?;
    ensure!(
        (1..=GPU_CACHE_BLOCK_LIMIT).contains(&bytes.len()),
        "invalid GPU cache block size: {} bytes",
        bytes.len()
    );
    reads.blocks.fetch_add(1, Relaxed);
    reads.bytes.fetch_add(bytes.len() as u64, Relaxed);
    let object = storage.put_bytes(storage.attempt, bytes.into()).await?;
    Ok((
        block.layout,
        block.group,
        GpuFile {
            path: block.path,
            object,
        },
    ))
}

pub async fn import(
    root: &Path,
    storage: &Storage,
    request: Uuid,
    checkpoint: &GpuCheckpoint,
    mut progress: impl FnMut(Transfer),
) -> Result<Transfer> {
    let blocks = root.join("blocks");
    let mut compatible = HashSet::new();
    let mut entries = fs::read_dir(&blocks).await?;
    while let Some(entry) = entries.next_entry().await? {
        if entry.path().join("config.json").is_file() {
            compatible.insert(entry.file_name().to_string_lossy().into_owned());
        }
    }
    let allowed = checkpoint
        .files
        .iter()
        .filter(|file| {
            (1..=GPU_CACHE_BLOCK_LIMIT).contains(&file.object.bytes)
                && cache_layout(&file.path).is_some_and(|layout| compatible.contains(layout))
        })
        .cloned()
        .collect::<Vec<_>>();
    ensure!(
        !allowed.is_empty(),
        "cache layout does not match the replacement"
    );
    let mut transfer = Transfer {
        bytes: 0,
        total_bytes: allowed.iter().map(|file| file.object.bytes as u64).sum(),
        files: 0,
        total_files: allowed.len(),
    };
    let mut last = Instant::now();
    progress(transfer);
    let mut copies = stream::iter(allowed)
        .map(|file| {
            let blocks = blocks.clone();
            async move {
                ensure!(valid_path(&file.path), "invalid cache block path");
                let destination = blocks.join(&file.path);
                if verify_file_digest(&destination, file.object.bytes as u64, &file.object.sha256)
                    .await?
                {
                    return Ok(file.object.bytes);
                }
                // Keep invalid blocks out of the cache even when fetching a
                // replacement fails and inference falls back to recomputation.
                match fs::remove_file(&destination).await {
                    Ok(()) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error.into()),
                }
                let parent = destination.parent().unwrap();
                fs::create_dir_all(parent).await?;
                let bytes = storage.get_bytes(request, &file.object).await?;
                let temporary = parent.join(format!(".{}.tmp", Uuid::new_v4()));
                fs::write(&temporary, bytes).await?;
                fs::rename(&temporary, &destination).await?;
                Ok::<_, anyhow::Error>(file.object.bytes)
            }
        })
        .buffer_unordered(12);
    while let Some(result) = copies.next().await {
        transfer.bytes += result? as u64;
        transfer.files += 1;
        if last.elapsed() >= Duration::from_secs(2) {
            progress(transfer);
            last = Instant::now();
        }
    }
    Ok(transfer)
}

pub(super) struct CacheBlock {
    path: String,
    source: PathBuf,
    layout: String,
    group: u32,
}

pub(super) fn cache_block(root: &Path, relative: &str) -> Option<CacheBlock> {
    if !valid_path(relative) {
        return None;
    }
    let layout = cache_layout(relative)?;
    let (_, group) = relative.split('/').nth(2)?.rsplit_once("_g")?;
    Some(CacheBlock {
        path: relative.to_owned(),
        layout: layout.to_owned(),
        source: root.join(relative),
        group: group.parse().ok()?,
    })
}

fn scan_active(blocks: &Path, manifest: &Path) -> Result<Vec<CacheBlock>> {
    let paths = match std::fs::read(manifest) {
        Ok(paths) => serde_json::from_slice::<Vec<String>>(&paths)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    Ok(paths
        .iter()
        .filter_map(|path| cache_block(blocks, path))
        .filter(|block| block.source.is_file())
        .collect())
}

fn scan(root: &Path) -> Result<Vec<CacheBlock>> {
    let mut directories = vec![root.to_owned()];
    let mut files = Vec::new();
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            // vLLM renames completed blocks into place. Ignore temp files and layout metadata.
            if kind.is_dir() {
                directories.push(path);
            } else if kind.is_file()
                && let Ok(relative) = path.strip_prefix(root)
                && let Some(relative) = relative.to_str()
                && let Some(block) = cache_block(root, relative)
            {
                files.push(block);
            }
        }
    }
    Ok(files)
}

fn cache_layout(path: &str) -> Option<&str> {
    let (rank, _) = path.split_once('/')?;
    let (layout, rank) = rank.rsplit_once("_r")?;
    rank.parse::<u32>().ok()?;
    Some(layout)
}

pub(super) async fn layout_groups(blocks: &Path, layout: &str) -> Option<HashSet<u32>> {
    let layout = blocks.join(layout);
    let config = fs::read(layout.join("config.json")).await.ok()?;
    let config: serde_json::Value = serde_json::from_slice(&config).ok()?;
    let count = u32::try_from(config["kv_cache_groups"].as_array()?.len()).ok()?;
    if count == 0 {
        return None;
    }
    // vLLM excludes scratch groups from offloading, so the remaining IDs can be sparse.
    match fs::read(layout.join("inferic-groups.json")).await {
        Ok(bytes) => {
            let groups: HashSet<u32> = serde_json::from_slice(&bytes).ok()?;
            (groups.len() == count as usize).then_some(groups)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && count >= 2 => {
            Some((0..count).collect())
        }
        Err(_) => None,
    }
}

fn prune(root: &Path, target: u64) -> Result<()> {
    let mut blocks = Vec::new();
    let mut bytes = 0u64;
    for block in scan(&root.join("blocks"))? {
        if let Ok(metadata) = block.source.metadata() {
            bytes += metadata.len();
            blocks.push((metadata.modified()?, metadata.len(), block.source));
        }
    }
    if bytes <= target {
        return Ok(());
    }
    blocks.sort_unstable();
    for (_, size, file) in blocks {
        if bytes <= target || root.join("export").exists() {
            break;
        }
        if std::fs::remove_file(file).is_ok() {
            bytes -= size;
        }
    }
    Ok(())
}

fn valid_path(path: &str) -> bool {
    path.ends_with(".bin")
        && path.split('/').count() == 4
        && path.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_-.".contains(&byte))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        http::StatusCode,
        routing::{get, post, put},
    };
    use inferic_protocol::{CheckpointObject, WorkerConfig, WorkerMode};
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::Relaxed},
    };

    #[test]
    fn hybrid_group_progress_accounts_for_every_expected_group() {
        let mut coverage = GroupCoverage::default();
        let required = HashSet::from([0, 1, 2, 3]);
        coverage.observe(&HashSet::from([0, 1, 2, 9]), &required);
        assert_eq!(
            (coverage.transfer().files, coverage.transfer().total_files),
            (3, 4)
        );
        assert!(!coverage.complete());
        coverage.observe(&HashSet::from([0, 1, 2, 3]), &required);
        assert!(coverage.complete());
    }

    fn storage(
        address: std::net::SocketAddr,
    ) -> (
        Storage,
        tokio::sync::mpsc::Receiver<inferic_protocol::Report>,
    ) {
        let config = WorkerConfig {
            origin: format!("http://{address}"),
            id: Uuid::new_v4(),
            token: "fixture".into(),
            mode: WorkerMode::Infer,
            release: String::new(),
            image: String::new(),
            model: String::new(),
            revision: String::new(),
            context: 1,
            capacity: Default::default(),
            automatic_capacity: false,
            handoff: Default::default(),
            bootstrap: None,
        };
        let (reports, receiver) = tokio::sync::mpsc::channel(16);
        (
            Storage::new(&config, Uuid::new_v4(), reports).unwrap(),
            receiver,
        )
    }

    #[tokio::test]
    #[ignore = "requires loopback networking"]
    async fn export_pipelines_new_blocks_while_an_earlier_upload_is_stalled() {
        let root = std::env::temp_dir().join(format!("inferic-cache-{}", Uuid::new_v4()));
        let blocks = root.join("blocks/fixture_r0/abc");
        fs::create_dir_all(blocks.join("de_g0")).await.unwrap();
        fs::create_dir_all(blocks.join("de_g1")).await.unwrap();
        fs::create_dir_all(root.join("blocks/fixture"))
            .await
            .unwrap();
        fs::write(
            root.join("blocks/fixture/config.json"),
            r#"{"kv_cache_groups":[{},{}]}"#,
        )
        .await
        .unwrap();
        fs::write(blocks.join("de_g0/stall.bin"), "stalled")
            .await
            .unwrap();
        fs::write(blocks.join("de_g1/unfinished.bin.tmp"), "partial")
            .await
            .unwrap();
        fs::write(blocks.join("de_g0/completed.bin"), "unused")
            .await
            .unwrap();
        fs::write(
            root.join(ACTIVE_CACHE_PATHS),
            serde_json::to_vec(&[
                "fixture_r0/abc/de_g0/stall.bin",
                "fixture_r0/abc/de_g0/attention.bin",
                "fixture_r0/abc/de_g1/recurrent.bin",
            ])
            .unwrap(),
        )
        .await
        .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let started = Arc::new(tokio::sync::Notify::new());
        let first = started.clone();
        let router = Router::new()
            .route(
                "/worker/{id}/checkpoint",
                post(
                    move || async move { Json(json!({"url": format!("http://{address}/object")})) },
                ),
            )
            .route(
                "/object",
                put(move |body: axum::body::Bytes| {
                    let first = first.clone();
                    async move {
                        if body.as_ref() == b"stalled" {
                            first.notify_one();
                            std::future::pending::<()>().await;
                        }
                        StatusCode::OK
                    }
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let (storage, _reports) = storage(address);
        let (reports, mut phases) = mpsc::channel(64);
        let exporting = export(
            &root,
            &storage,
            &reports,
            Instant::now() + Duration::from_secs(2),
            3,
            |_| {},
        );
        let new_blocks = async {
            timeout(Duration::from_secs(1), started.notified())
                .await
                .unwrap();
            fs::write(blocks.join("de_g0/attention.bin"), "attention")
                .await
                .unwrap();
            fs::write(blocks.join("de_g1/recurrent.bin"), "recurrent")
                .await
                .unwrap();
        };
        let (export, ()) = tokio::join!(exporting, new_blocks);
        let export = export.unwrap();
        assert_eq!(
            (export.discovered, export.uploaded, export.groups),
            (3, 2, 2)
        );
        assert_eq!(export.checkpoint.unwrap().files.len(), 2);
        let mut final_phases = HashMap::new();
        while let Ok(Report::WorkerPhase { update }) = phases.try_recv() {
            assert!(!final_phases.contains_key(&update.key));
            if update.status != PhaseStatus::Running {
                final_phases.insert(update.key.clone(), update);
            }
        }
        assert_eq!(final_phases.len(), 7);
        let upload = &final_phases["gpu_export/upload"];
        assert_eq!(upload.status, PhaseStatus::Interrupted);
        let transfer = upload.transfer.unwrap();
        assert_eq!(
            (transfer.files, transfer.total_files, transfer.bytes),
            (2, 3, 18)
        );
        let read = &final_phases["gpu_export/upload/read"];
        assert_eq!(read.status, PhaseStatus::Done);
        assert_eq!(read.transfer.unwrap().files, 3);
        assert_eq!(
            final_phases["gpu_export/upload/groups"].status,
            PhaseStatus::Done
        );
        assert_eq!(
            final_phases["gpu_export/manifest"].transfer.unwrap().files,
            2
        );
        server.abort();
        fs::remove_dir_all(&root).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires loopback networking"]
    async fn import_repairs_same_size_corruption_and_reuses_verified_blocks() {
        let root = std::env::temp_dir().join(format!("inferic-cache-{}", Uuid::new_v4()));
        let blocks = root.join("blocks");
        let relative = "fixture_r0/a/b/c.bin";
        let destination = blocks.join(relative);
        fs::create_dir_all(destination.parent().unwrap())
            .await
            .unwrap();
        fs::create_dir_all(blocks.join("fixture")).await.unwrap();
        fs::write(blocks.join("fixture/config.json"), "{}")
            .await
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let downloads = Arc::new(AtomicUsize::new(0));
        let object_downloads = downloads.clone();
        let router = Router::new()
            .route(
                "/worker/{id}/checkpoint",
                post(
                    move || async move { Json(json!({"url": format!("http://{address}/object")})) },
                ),
            )
            .route(
                "/object",
                get(move || async move {
                    if object_downloads.fetch_add(1, Relaxed) == 0 {
                        (StatusCode::OK, "right")
                    } else {
                        (StatusCode::NOT_FOUND, "")
                    }
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let (storage, _reports) = storage(address);
        let checkpoint = GpuCheckpoint {
            worker: Uuid::new_v4(),
            files: vec![GpuFile {
                path: relative.into(),
                object: CheckpointObject {
                    key: "object".into(),
                    bytes: 5,
                    sha256: hex::encode(Sha256::digest(b"right")),
                },
            }],
        };
        let load = || import(&root, &storage, Uuid::new_v4(), &checkpoint, |_| {});

        fs::write(&destination, b"wrong").await.unwrap();
        let repaired = load().await.unwrap();
        assert_eq!((repaired.files, repaired.bytes), (1, 5));
        assert_eq!(fs::read(&destination).await.unwrap(), b"right");
        assert_eq!(downloads.load(Relaxed), 1);

        load().await.unwrap();
        assert_eq!(downloads.load(Relaxed), 1);

        fs::write(&destination, b"wrong").await.unwrap();
        assert!(load().await.is_err());
        assert_eq!(downloads.load(Relaxed), 2);
        assert!(!fs::try_exists(&destination).await.unwrap());

        server.abort();
        fs::remove_dir_all(&root).await.unwrap();
    }
}
