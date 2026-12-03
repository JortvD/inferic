use super::EngineProfile;
use crate::{Config, storage::checked, telemetry::Phase};
use anyhow::{Context, Result, ensure};
use inferic_protocol::Report;
use reqwest::{Client, StatusCode};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::mpsc,
};

const MAX_ARCHIVE_BYTES: u64 = 1 << 30;
const DIRECTORIES: &[&str] = &[
    "torch_compile_cache",
    "flashinfer_autotune_cache",
    "inductor_cache",
    "triton_cache",
];
const EXTRACT: &str = r#"
import pathlib, shutil, sys, tarfile
roots = set(sys.argv[3:])
total = 0
count = 0
with tarfile.open(sys.argv[1], 'r|gz') as archive:
    for member in archive:
        path = pathlib.PurePosixPath(member.name)
        if (path.is_absolute() or not path.parts or path.parts[0] not in roots or '..' in path.parts
                or not (member.isfile() or member.isdir())):
            raise ValueError('invalid runtime cache entry')
        total += member.size
        count += 1
        if total > 2 * 1024**3 or count > 100_000:
            raise ValueError('expanded runtime cache exceeds size limit')
        destination = pathlib.Path(sys.argv[2]).joinpath(*path.parts)
        if member.isdir():
            destination.mkdir(parents=True, exist_ok=True)
            continue
        destination.parent.mkdir(parents=True, exist_ok=True)
        with archive.extractfile(member) as source, destination.open('xb') as output:
            shutil.copyfileobj(source, output)
        destination.chmod(0o600 | (member.mode & 0o100))
"#;

pub(super) struct RuntimeCache {
    digest: String,
    directory: PathBuf,
    signer: String,
    token: String,
    client: Client,
}

impl RuntimeCache {
    pub(super) async fn new(
        config: &Config,
        profile: EngineProfile,
        root: &Path,
        client: &Client,
    ) -> Option<Self> {
        let gpu = super::gpu_platform().await?;
        let fingerprint = serde_json::json!([
            "runtime-cache-v3",
            config.image,
            config.revision,
            config.context,
            std::env::consts::ARCH,
            gpu,
            profile,
            profile.flags(),
            crate::runtime_image::patch_fingerprint(),
        ]);
        let digest = hex::encode(Sha256::digest(fingerprint.to_string()));
        Some(Self {
            directory: root.join("runtime-cache").join(&digest),
            signer: format!("{}/worker/{}/runtime-cache", config.origin, config.id),
            token: config.token.clone(),
            client: client.clone(),
            digest,
        })
    }

    pub(super) fn directory(&self) -> &Path {
        &self.directory
    }

    pub(super) async fn restore(&self, reports: &mpsc::Sender<Report>) -> bool {
        let phase = Phase::start(
            reports,
            "runtime_cache_restore",
            "Restore vLLM runtime cache",
            None,
            None,
        )
        .await;
        let work = self.directory.with_extension("restore");
        let result = tokio::time::timeout(Duration::from_secs(20), self.download(&work)).await;
        let _ = fs::remove_dir_all(&work).await;
        match result {
            Ok(Ok(true)) => {
                phase
                    .done(
                        Some("Restored compilation and autotuning artifacts.".into()),
                        None,
                    )
                    .await;
                true
            }
            Ok(Ok(false)) => {
                phase
                    .skipped("This engine profile has no saved runtime cache.".into())
                    .await;
                false
            }
            _ => {
                phase
                    .skipped(
                        "Runtime cache could not be restored. vLLM will build a fresh cache."
                            .into(),
                    )
                    .await;
                false
            }
        }
    }

    pub(super) fn publish(self, reports: mpsc::Sender<Report>) {
        tokio::spawn(async move {
            let phase = Phase::start(
                &reports,
                "runtime_cache_publish",
                "Save vLLM runtime cache",
                None,
                None,
            )
            .await;
            let archive = self.directory.with_extension("upload");
            let result =
                tokio::time::timeout(Duration::from_secs(120), self.upload(&archive)).await;
            let _ = fs::remove_file(&archive).await;
            match result {
                Ok(Ok(true)) => phase.done(None, None).await,
                Ok(Ok(false)) => {
                    phase
                        .skipped("vLLM did not produce runtime cache files.".into())
                        .await
                }
                _ => {
                    phase
                        .skipped("Runtime cache could not be saved.".into())
                        .await
                }
            }
        });
    }

    async fn url(&self, checksum: Option<&str>) -> Result<String> {
        let response = checked(
            self.client
                .post(&self.signer)
                .bearer_auth(&self.token)
                .json(&serde_json::json!({"digest": self.digest, "checksum": checksum}))
                .send()
                .await?,
        )
        .await?;
        let value: serde_json::Value = response.json().await?;
        Ok(value["url"]
            .as_str()
            .context("missing runtime cache URL")?
            .into())
    }

    async fn download(&self, work: &Path) -> Result<bool> {
        let url = self.url(None).await?;
        let mut response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        response = response
            .error_for_status()
            .map_err(reqwest::Error::without_url)?;
        let checksum = response
            .headers()
            .get("x-amz-meta-sha256")
            .context("runtime cache has no checksum")?
            .to_str()?
            .to_owned();
        let _ = fs::remove_dir_all(work).await;
        let extracted = work.join("extracted");
        fs::create_dir_all(&extracted).await?;
        let archive = work.join("cache.tar.gz");
        let mut file = fs::File::create(&archive).await?;
        let mut digest = Sha256::new();
        let mut bytes = 0;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(reqwest::Error::without_url)?
        {
            bytes += chunk.len() as u64;
            ensure!(
                bytes <= MAX_ARCHIVE_BYTES,
                "runtime cache archive exceeds size limit"
            );
            digest.update(&chunk);
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        ensure!(
            hex::encode(digest.finalize()) == checksum,
            "runtime cache checksum mismatch"
        );
        extract(&archive, &extracted).await?;
        self.clear().await?;
        fs::rename(&extracted, &self.directory).await?;
        Ok(true)
    }

    pub(super) async fn clear(&self) -> Result<()> {
        match fs::remove_dir_all(&self.directory).await {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            result => Ok(result?),
        }
    }

    async fn upload(&self, archive: &Path) -> Result<bool> {
        let mut tar = Command::new("tar");
        tar.env("COPYFILE_DISABLE", "1")
            .arg("-czf")
            .arg(archive)
            .arg("-C")
            .arg(&self.directory)
            .kill_on_drop(true);
        let mut any = false;
        for directory in DIRECTORIES {
            if self.directory.join(directory).is_dir() {
                tar.arg(directory);
                any = true;
            }
        }
        if !any {
            return Ok(false);
        }
        ensure!(
            tar.status().await?.success(),
            "could not archive vLLM runtime cache"
        );
        let mut file = fs::File::open(archive).await?;
        let size = file.metadata().await?.len();
        ensure!(
            (1..=MAX_ARCHIVE_BYTES).contains(&size),
            "runtime cache archive exceeds size limit"
        );
        let mut hash = Sha256::new();
        let mut buffer = vec![0; 128 * 1024];
        loop {
            let read = file.read(&mut buffer).await?;
            if read == 0 {
                break;
            }
            hash.update(&buffer[..read]);
        }
        let checksum = hex::encode(hash.finalize());
        let url = self.url(Some(&checksum)).await?;
        let stream =
            futures::stream::try_unfold(fs::File::open(archive).await?, |mut file| async move {
                let mut chunk = vec![0; 128 * 1024];
                let read = file.read(&mut chunk).await?;
                chunk.truncate(read);
                Ok::<_, std::io::Error>((read != 0).then_some((chunk, file)))
            });
        self.client
            .put(url)
            .header("x-amz-meta-sha256", checksum)
            .header(reqwest::header::CONTENT_LENGTH, size)
            .body(reqwest::Body::wrap_stream(stream))
            .send()
            .await
            .map_err(reqwest::Error::without_url)?
            .error_for_status()
            .map_err(reqwest::Error::without_url)?;
        Ok(true)
    }
}

async fn extract(archive: &Path, destination: &Path) -> Result<()> {
    let status = Command::new("python3")
        .args(["-c", EXTRACT])
        .arg(archive)
        .arg(destination)
        .args(DIRECTORIES)
        .kill_on_drop(true)
        .status()
        .await?;
    ensure!(status.success(), "runtime cache extraction failed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[ignore = "requires loopback networking and the worker's tar and Python executables"]
    async fn archive_round_trip_preserves_a_valid_cache_after_a_checksum_failure() {
        use axum::{
            Json, Router,
            body::Bytes,
            http::HeaderMap,
            response::IntoResponse,
            routing::{get, post},
        };
        use std::sync::{Arc, Mutex};

        let root =
            std::env::temp_dir().join(format!("inferic-runtime-cache-{}", uuid::Uuid::new_v4()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let object = Arc::new(Mutex::new(None::<(String, Bytes)>));
        let put_object = object.clone();
        let get_object = object.clone();
        let url = format!("{base}/archive");
        let router = Router::new()
            .route(
                "/sign",
                post(move || async move { Json(serde_json::json!({"url": url})) }),
            )
            .route(
                "/archive",
                get(move || async move {
                    if let Some((checksum, bytes)) = get_object.lock().unwrap().clone() {
                        ([("x-amz-meta-sha256", checksum)], bytes).into_response()
                    } else {
                        StatusCode::NOT_FOUND.into_response()
                    }
                })
                .put(move |headers: HeaderMap, bytes: Bytes| async move {
                    let checksum = headers["x-amz-meta-sha256"].to_str().unwrap();
                    assert_eq!(hex::encode(Sha256::digest(&bytes)), checksum);
                    *put_object.lock().unwrap() = Some((checksum.into(), bytes));
                    StatusCode::OK
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let cache = |path| RuntimeCache {
            directory: root.join(path),
            digest: "a".repeat(64),
            signer: format!("{base}/sign"),
            token: "fixture".into(),
            client: Client::new(),
        };
        let publishing = cache("publishing");
        let restored = cache("restored");
        let work = root.join("work");
        assert!(!restored.download(&work).await.unwrap());
        let name = "torch_compile_cache/graph.py";
        let files = [
            name,
            "flashinfer_autotune_cache/tactics.json",
            "inductor_cache/kernels/graph.py",
            "triton_cache/hash/kernel.cubin",
        ];
        for file in files {
            let path = publishing.directory.join(file);
            fs::create_dir_all(path.parent().unwrap()).await.unwrap();
            fs::write(path, file.as_bytes()).await.unwrap();
        }
        assert!(
            publishing
                .upload(&root.join("output.tar.gz"))
                .await
                .unwrap()
        );
        assert!(restored.download(&work).await.unwrap());
        for file in files {
            assert_eq!(
                fs::read(restored.directory.join(file)).await.unwrap(),
                file.as_bytes()
            );
        }

        object.lock().unwrap().as_mut().unwrap().0 = "0".repeat(64);
        assert!(
            restored
                .download(&work)
                .await
                .unwrap_err()
                .to_string()
                .contains("checksum mismatch")
        );
        assert_eq!(
            fs::read(restored.directory.join(name)).await.unwrap(),
            name.as_bytes()
        );
        server.abort();
        fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires the worker's tar and Python executables"]
    async fn archive_restore_rejects_non_cache_entries() {
        let root =
            std::env::temp_dir().join(format!("inferic-runtime-cache-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("torch_compile_cache"))
            .await
            .unwrap();
        fs::create_dir_all(root.join("restored")).await.unwrap();
        fs::write(root.join("torch_compile_cache/kernel"), "fixture")
            .await
            .unwrap();
        fs::write(root.join("unexpected"), "fixture").await.unwrap();
        let archive = root.join("archive.tar.gz");
        let create = |entry| {
            let mut command = Command::new("tar");
            command
                .env("COPYFILE_DISABLE", "1")
                .arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(&root)
                .arg(entry);
            command
        };
        assert!(
            create("torch_compile_cache")
                .status()
                .await
                .unwrap()
                .success()
        );
        extract(&archive, &root.join("restored")).await.unwrap();
        assert_eq!(
            fs::read(root.join("restored/torch_compile_cache/kernel"))
                .await
                .unwrap(),
            b"fixture"
        );
        assert!(create("unexpected").status().await.unwrap().success());
        assert!(extract(&archive, &root.join("restored")).await.is_err());
        assert!(!root.join("restored/unexpected").exists());
        fs::remove_dir_all(root).await.unwrap();
    }
}
