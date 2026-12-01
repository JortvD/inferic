use crate::{
    Config,
    docker::path,
    phase,
    storage::{self, Storage, checked, retry},
};
use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use inferic_artifacts::{Artifact, Manifest, valid_path};
use inferic_protocol::{Report, StageStep, StageTransfer};
use reqwest::Client;
use serde::Deserialize;
use std::{
    cell::Cell,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};
use tokio::{fs, io::AsyncWriteExt, sync::mpsc, time};

pub async fn stage(
    config: &Config,
    storage: &Storage,
    reports: &mpsc::Sender<Report>,
    root: &Path,
) -> Result<Manifest> {
    stage_progress(reports, StageStep::InspectModel, None).await;
    tracing::info!(model = %config.model, revision = %config.revision, "downloading the pinned model snapshot");
    let files = stage_model(config, root, reports)
        .await
        .context("download and verify the model snapshot")?;
    let bytes = files.iter().map(|file| file.bytes).sum();
    let began = Instant::now();
    let mut transfer = StageTransfer {
        bytes: 0,
        total_bytes: bytes,
        files: 0,
        total_files: files.len(),
        verified_bytes: 0,
        reused_bytes: 0,
        reused_files: 0,
    };
    stage_progress(reports, StageStep::UploadArtifacts, Some(transfer)).await;
    for entry in &files {
        let copied = AtomicU64::new(transfer.bytes);
        let uploaded = storage
            .upload(root, entry, |bytes| {
                let copied_bytes = copied.fetch_add(bytes, Ordering::Relaxed) + bytes;
                let _ = reports.try_send(Report::StageProgress {
                    step: StageStep::UploadArtifacts,
                    transfer: Some(StageTransfer {
                        bytes: copied_bytes,
                        ..transfer
                    }),
                });
            })
            .await
            .with_context(|| format!("upload {}", entry.path))?;
        transfer.bytes = copied.load(Ordering::Relaxed);
        if !uploaded {
            transfer.bytes += entry.bytes;
            transfer.reused_bytes += entry.bytes;
            transfer.reused_files += 1;
        }
        transfer.verified_bytes += entry.bytes;
        transfer.files += 1;
        stage_progress(reports, StageStep::UploadArtifacts, Some(transfer)).await;
    }
    stage_progress(reports, StageStep::PublishManifest, None).await;
    let manifest = Manifest {
        release: config.release.clone(),
        revision: config.revision.clone(),
        image: config.image.clone(),
        files,
    };
    manifest.validate()?;
    storage
        .publish(&manifest)
        .await
        .context("publish the release manifest")?;
    phase(reports, "publish_artifacts", began.elapsed(), Some(bytes)).await;
    Ok(manifest)
}

#[derive(Deserialize)]
struct Snapshot {
    sha: String,
    siblings: Vec<Sibling>,
}

#[derive(Deserialize)]
struct Sibling {
    rfilename: String,
    size: u64,
    lfs: Option<Lfs>,
}

#[derive(Deserialize)]
struct Lfs {
    sha256: String,
}

async fn stage_model(
    config: &Config,
    root: &Path,
    reports: &mpsc::Sender<Report>,
) -> Result<Vec<Artifact>> {
    let client = super::client(true)?;
    let url = format!(
        "https://huggingface.co/api/models/{}/revision/{}?blobs=true",
        config.model, config.revision
    );
    let snapshot: Snapshot = retry(|| async {
        Ok(checked(client.get(&url).send().await?)
            .await?
            .json()
            .await?)
    })
    .await?;
    ensure!(
        snapshot.sha == config.revision,
        "Hugging Face did not return the pinned revision"
    );
    let mut base = reqwest::Url::parse(&format!(
        "https://huggingface.co/{}/resolve/{}/",
        config.model, config.revision
    ))?;
    base.path_segments_mut()
        .map_err(|_| anyhow::anyhow!("invalid checkpoint URL"))?
        .pop_if_empty();
    let entries: Vec<_> = snapshot
        .siblings
        .into_iter()
        .filter(|file| {
            !matches!(
                file.rfilename.as_str(),
                ".gitattributes" | "README.md" | "safetensors-md5sum.txt"
            )
        })
        .collect();
    let mut transfer = StageTransfer {
        bytes: 0,
        total_bytes: entries.iter().map(|entry| entry.size).sum(),
        files: 0,
        total_files: entries.len(),
        verified_bytes: 0,
        reused_bytes: 0,
        reused_files: 0,
    };
    stage_progress(reports, StageStep::DownloadModel, Some(transfer)).await;
    let written = &AtomicU64::new(0);
    let mut downloads = stream::iter(entries)
        .map(|entry| {
            let mut url = base.clone();
            let client = &client;
            async move {
                ensure!(valid_path(&entry.rfilename), "invalid model snapshot path");
                let mut segments = url
                    .path_segments_mut()
                    .map_err(|_| anyhow::anyhow!("invalid checkpoint URL"))?;
                segments.extend(entry.rfilename.split('/'));
                drop(segments);
                let destination = root.join("model").join(&entry.rfilename);
                fs::create_dir_all(destination.parent().context("model path has no parent")?)
                    .await?;
                let high_water = Cell::new(0);
                retry(|| {
                    download(client, url.clone(), &destination, entry.size, |bytes| {
                        if bytes > high_water.get() {
                            written.fetch_add(bytes - high_water.replace(bytes), Ordering::Relaxed);
                        }
                    })
                })
                .await?;
                let item = artifact(root, destination).await?;
                if let Some(lfs) = entry.lfs {
                    ensure!(
                        lfs.sha256 == item.sha256,
                        "pinned model shard digest differs"
                    );
                }
                Ok::<_, anyhow::Error>(item)
            }
        })
        .buffer_unordered(6);
    let mut files = Vec::with_capacity(transfer.total_files);
    let mut tick = time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            item = downloads.try_next() => {
                let Some(artifact) = item? else { break };
                transfer.verified_bytes += artifact.bytes;
                transfer.files += 1;
                files.push(artifact);
            }
            _ = tick.tick() => {}
        }
        transfer.bytes = written.load(Ordering::Relaxed);
        stage_progress(reports, StageStep::DownloadModel, Some(transfer)).await;
    }
    Ok(files)
}

pub(crate) async fn stage_progress(
    reports: &mpsc::Sender<Report>,
    step: StageStep,
    transfer: Option<StageTransfer>,
) {
    let _ = reports.send(Report::StageProgress { step, transfer }).await;
}

async fn download(
    client: &Client,
    url: reqwest::Url,
    destination: &Path,
    size: u64,
    progress: impl Fn(u64),
) -> Result<()> {
    let mut response = checked(client.get(url).send().await?).await?;
    let mut file = fs::File::create(destination).await?;
    let mut written = 0;
    while let Some(chunk) = response.chunk().await? {
        written += chunk.len() as u64;
        ensure!(
            written <= size,
            "model snapshot file exceeds its published length"
        );
        file.write_all(&chunk).await?;
        progress(written);
    }
    ensure!(written == size, "model snapshot file length differs");
    file.flush().await?;
    Ok(())
}

async fn artifact(root: &Path, file: PathBuf) -> Result<Artifact> {
    let bytes = fs::metadata(&file).await?.len();
    let path = path(file.strip_prefix(root)?)?.to_owned();
    let (sha256, range_sha256) = storage::range_digests(file).await?;
    Ok(Artifact {
        bytes,
        path,
        sha256,
        range_sha256,
    })
}
