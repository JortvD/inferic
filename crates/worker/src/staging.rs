use crate::{
    Config,
    docker::{IMAGE_TAG, docker, docker_output, ensure_docker, path},
    phase,
    storage::{self, Storage, checked, retry},
};
use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use inferic_artifacts::{Artifact, Manifest, RUNTIME_PATH, valid_path};
use inferic_protocol::{Report, StageStep, Transfer, WorkerMode};
use reqwest::Client;
use serde::Deserialize;
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};
use tokio::{fs, io::AsyncWriteExt, process::Command, sync::mpsc};

const PATCH: &str = include_str!("../vllm-checkpoints.patch");

pub async fn stage(
    config: &Config,
    storage: &Storage,
    reports: &mpsc::Sender<Report>,
    root: &Path,
) -> Result<Manifest> {
    let began = Instant::now();
    let image = root.join(RUNTIME_PATH);
    stage_progress(reports, StageStep::PrepareRuntime, None).await;
    ensure_docker(WorkerMode::Stage)
        .await
        .context("prepare staging tools")?;
    tracing::info!(image = %config.image, "pulling and patching the pinned vLLM image");
    prepare_image(config, root)
        .await
        .context("prepare the vLLM runtime image")?;
    tracing::info!("saving the staged vLLM image");
    docker(["save", "-o", path(&image)?, IMAGE_TAG]).await?;
    tracing::info!("checking runtime archive compression");
    pack_runtime(image.clone()).await?;
    phase(
        reports,
        "save_image",
        began.elapsed(),
        Some(fs::metadata(&image).await?.len()),
    )
    .await;
    let began = Instant::now();
    stage_progress(reports, StageStep::DownloadModel, None).await;
    tracing::info!(model = %config.model, revision = %config.revision, "downloading the pinned model snapshot");
    let mut files = stage_model(config, root, reports)
        .await
        .context("download and verify the model snapshot")?;
    files.push(artifact(root, image).await?);
    let bytes = files.iter().map(|file| file.bytes).sum();
    phase(reports, "stage_snapshot", began.elapsed(), Some(bytes)).await;
    let began = Instant::now();
    let mut transfer = Transfer {
        bytes: 0,
        total_bytes: bytes,
        files: 0,
        total_files: files.len(),
    };
    stage_progress(reports, StageStep::UploadArtifacts, Some(transfer)).await;
    for entry in &files {
        let copied = AtomicU64::new(transfer.bytes);
        storage
            .upload(root, entry, |bytes| {
                let copied_bytes = copied.fetch_add(bytes, Ordering::Relaxed) + bytes;
                let _ = reports.try_send(Report::StageProgress {
                    step: StageStep::UploadArtifacts,
                    transfer: Some(Transfer {
                        bytes: copied_bytes,
                        ..transfer
                    }),
                });
            })
            .await
            .with_context(|| format!("upload {}", entry.path))?;
        transfer.bytes = copied.load(Ordering::Relaxed);
        transfer.files += 1;
        stage_progress(reports, StageStep::UploadArtifacts, Some(transfer)).await;
    }
    stage_progress(reports, StageStep::VerifyRelease, None).await;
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

async fn prepare_image(config: &Config, root: &Path) -> Result<()> {
    docker(["pull", "--platform", "linux/amd64", &config.image]).await?;
    let target = docker_output([
        "run",
        "--rm",
        "--entrypoint",
        "sh",
        &config.image,
        "-c",
        "find /usr/local /opt -path '*/vllm/entrypoints/openai/responses/serving.py' -print -quit",
    ])
    .await?;
    let target = target
        .strip_suffix("/serving.py")
        .context("could not locate vLLM Responses sources in the pinned image")?;
    let container = docker_output(["create", &config.image]).await?;
    let source = root.join("vllm-source");
    let result = async {
        fs::create_dir_all(&source).await?;
        for file in ["protocol.py", "serving.py"] {
            docker([
                "cp",
                &format!("{container}:{target}/{file}"),
                path(&source.join(file))?,
            ])
            .await?;
        }
        let patch = root.join("vllm-checkpoints.patch");
        fs::write(&patch, PATCH).await?;
        let status = Command::new("patch")
            .args([
                "--batch",
                "--forward",
                "--fuzz=0",
                "-p1",
                "-i",
                path(&patch)?,
            ])
            .current_dir(&source)
            .status()
            .await?;
        ensure!(
            status.success(),
            "the staged vLLM image did not match the checkpoint patch"
        );
        for file in ["protocol.py", "serving.py", "inferic_checkpoint.py"] {
            docker([
                "cp",
                path(&source.join(file))?,
                &format!("{container}:{target}/{file}"),
            ])
            .await?;
        }
        docker(["commit", &container, IMAGE_TAG]).await?;
        Ok(())
    }
    .await;
    let cleanup = docker(["rm", "-f", &container]).await;
    result.and(cleanup)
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
    let mut transfer = Transfer {
        bytes: 0,
        total_bytes: entries.iter().map(|entry| entry.size).sum(),
        files: 0,
        total_files: entries.len(),
    };
    stage_progress(reports, StageStep::DownloadModel, Some(transfer)).await;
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
                retry(|| download(client, url.clone(), &destination, entry.size)).await?;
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
    while let Some(artifact) = downloads.try_next().await? {
        transfer.bytes += artifact.bytes;
        transfer.files += 1;
        files.push(artifact);
        stage_progress(reports, StageStep::DownloadModel, Some(transfer)).await;
    }
    Ok(files)
}

async fn stage_progress(
    reports: &mpsc::Sender<Report>,
    step: StageStep,
    transfer: Option<Transfer>,
) {
    let _ = reports.send(Report::StageProgress { step, transfer }).await;
}

async fn download(client: &Client, url: reqwest::Url, destination: &Path, size: u64) -> Result<()> {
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
    }
    ensure!(written == size, "model snapshot file length differs");
    file.flush().await?;
    Ok(())
}

async fn artifact(root: &Path, file: PathBuf) -> Result<Artifact> {
    let bytes = fs::metadata(&file).await?.len();
    let path = path(file.strip_prefix(root)?)?.to_owned();
    let (sha256, range_sha256) = if path == RUNTIME_PATH {
        storage::range_digests(file).await?
    } else {
        (storage::digest(file).await?, Vec::new())
    };
    Ok(Artifact {
        bytes,
        path,
        sha256,
        range_sha256,
    })
}

async fn pack_runtime(archive: PathBuf) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        use flate2::{Compression, write::GzEncoder};
        use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};

        let mut source = std::fs::File::open(&archive)?;
        let size = source.metadata()?.len();
        if size == 0 {
            return Ok(());
        }
        const SAMPLE_BYTES: u64 = 1024 * 1024;
        let sample_size = size.min(SAMPLE_BYTES);
        let samples = (size / sample_size).min(8);
        let mut raw = vec![0; sample_size as usize];
        let mut packed = 0;
        for index in 0..samples {
            let offset = (size - sample_size) / samples.saturating_sub(1).max(1) * index;
            source.seek(SeekFrom::Start(offset))?;
            source.read_exact(&mut raw)?;
            let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
            encoder.write_all(&raw)?;
            packed += encoder.finish()?.len() as u64;
        }
        if packed * 100 >= sample_size * samples * 90 {
            return Ok(());
        }
        source.rewind()?;
        let temporary = archive.with_extension("gzip.partial");
        let writer =
            BufWriter::with_capacity(SAMPLE_BYTES as usize, std::fs::File::create(&temporary)?);
        let mut encoder = GzEncoder::new(writer, Compression::fast());
        std::io::copy(
            &mut BufReader::with_capacity(SAMPLE_BYTES as usize, source),
            &mut encoder,
        )?;
        encoder.finish()?.flush()?;
        if std::fs::metadata(&temporary)?.len() < size - size / 20 {
            std::fs::rename(temporary, archive)?;
        } else {
            std::fs::remove_file(temporary)?;
        }
        Ok(())
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn staged_runtime_compression_preserves_bytes_and_range_digests() {
        use std::io::Read;

        let archive =
            std::env::temp_dir().join(format!("inferic-runtime-{}.tar", uuid::Uuid::new_v4()));
        let raw = vec![7; 2 * 1024 * 1024];
        fs::write(&archive, &raw).await.unwrap();
        pack_runtime(archive.clone()).await.unwrap();
        let encoded = fs::read(&archive).await.unwrap();
        assert!(encoded.len() < raw.len() / 10);
        let mut decoded = Vec::new();
        flate2::read::GzDecoder::new(encoded.as_slice())
            .read_to_end(&mut decoded)
            .unwrap();
        assert_eq!(decoded, raw);
        let (digest, ranges) = storage::range_digests(archive.clone()).await.unwrap();
        assert_eq!(ranges, [digest]);
        fs::remove_file(archive).await.unwrap();
    }
}
