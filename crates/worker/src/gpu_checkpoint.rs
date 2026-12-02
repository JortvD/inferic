use crate::{checkpoint::Storage, storage::verify_file_digest};
use anyhow::{Context, Result, ensure};
use futures::{StreamExt, stream, stream::FuturesUnordered};
use inferic_protocol::{GpuCheckpoint, GpuFile, Transfer, WORKER_MESSAGE_LIMIT};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    fs,
    time::{Instant, MissedTickBehavior, interval, sleep_until, timeout},
};
use uuid::Uuid;

const CONNECTOR: &str = include_str!("../inferic_kv.py");
pub const MOUNT: &str = "/inferic-kv";
pub const TRANSFER: &str = r#"{"kv_connector":"InfericOffloadingConnector","kv_connector_module_path":"inferic_kv","kv_role":"kv_both","kv_connector_extra_config":{"spec_name":"TieringOffloadingSpec","cpu_bytes_to_use":2147483648,"offload_prompt_only":false,"secondary_tiers":[{"type":"fs","root_dir":"/inferic-kv/blocks"}]}}"#;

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

pub async fn export(
    root: &Path,
    storage: &Storage,
    deadline: Instant,
    concurrency: usize,
    mut progress: impl FnMut(Transfer),
) -> Result<Export> {
    fs::write(root.join("export"), []).await?;
    let blocks = root.join("blocks");
    let mut files = Vec::new();
    let mut layouts = HashMap::<String, HashSet<u32>>::new();
    let mut discovered = HashSet::new();
    let mut discovered_groups = HashSet::new();
    let mut pending = VecDeque::new();
    let mut copies = FuturesUnordered::new();
    let mut scanner: Option<tokio::task::JoinHandle<Result<Vec<CacheBlock>>>> = None;
    let mut timer = interval(DISCOVERY_INTERVAL);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut uploaded_bytes = 0;
    let mut failed = 0;
    let mut last = Instant::now();
    while Instant::now() < deadline {
        while copies.len() < concurrency {
            let Some(block) = pending.pop_front() else {
                break;
            };
            copies.push(timeout(UPLOAD_BUDGET, upload(storage, block)));
        }
        tokio::select! {
            _ = sleep_until(deadline) => break,
            _ = timer.tick(), if scanner.is_none() => {
                let blocks = blocks.clone();
                scanner = Some(tokio::task::spawn_blocking(move || scan(&blocks)));
            }
            result = async { scanner.as_mut().unwrap().await }, if scanner.is_some() => {
                scanner = None;
                for block in result.context("GPU cache discovery task")?? {
                    if discovered.insert(block.path.clone()) {
                        // A newly discovered cache group should not wait behind bulk attention.
                        if discovered_groups.insert(block.group) {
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
                        layouts.entry(layout).or_default().insert(group);
                        uploaded_bytes += file.object.bytes as u64;
                        files.push(file);
                        if last.elapsed() >= Duration::from_secs(2) {
                            progress(Transfer {
                                bytes: uploaded_bytes,
                                total_bytes: 0,
                                files: files.len(),
                                total_files: 0,
                            });
                            last = Instant::now();
                        }
                    }
                    Err(error) => {
                        failed += 1;
                        tracing::debug!(%error, "cache block export failed");
                    }
                }
            }
        }
    }
    let groups = layouts.values().map(HashSet::len).max().unwrap_or_default();
    let uploaded = files.len();
    files.retain(|file| {
        cache_layout(&file.path)
            .and_then(|layout| layouts.get(layout))
            .is_some_and(|groups| groups.len() >= 2)
    });
    Ok(Export {
        discovered: discovered.len(),
        uploaded,
        groups,
        failed,
        checkpoint: (!files.is_empty()).then_some(GpuCheckpoint {
            worker: storage.attempt,
            files,
        }),
    })
}

async fn upload(storage: &Storage, block: CacheBlock) -> Result<(String, u32, GpuFile)> {
    let bytes = fs::read(block.source).await?;
    ensure!(bytes.len() <= WORKER_MESSAGE_LIMIT, "oversized cache block");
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
        .filter(|file| cache_layout(&file.path).is_some_and(|layout| compatible.contains(layout)))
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

struct CacheBlock {
    path: String,
    source: PathBuf,
    layout: String,
    group: u32,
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
                && valid_path(relative)
                && let Some(layout) = cache_layout(relative)
                && let Some((_, group)) = relative
                    .split('/')
                    .nth(2)
                    .and_then(|dir| dir.rsplit_once("_g"))
                && let Ok(group) = group.parse()
            {
                files.push(CacheBlock {
                    path: relative.to_owned(),
                    layout: layout.to_owned(),
                    source: path,
                    group,
                });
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
        fs::write(blocks.join("de_g0/stall.bin"), "stalled")
            .await
            .unwrap();
        fs::write(blocks.join("de_g1/unfinished.bin.tmp"), "partial")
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
        let exporting = export(
            &root,
            &storage,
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
