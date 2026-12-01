use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use inferic_artifacts::{Artifact, MODEL, REVISION};
use reqwest::{Client, StatusCode, Url, header};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
    time::Duration,
};
use tokio::{
    fs,
    io::{AsyncSeekExt, AsyncWriteExt, BufWriter, SeekFrom},
    sync::Semaphore,
};

const RANGE_BYTES: u64 = 32 * 1024 * 1024;
const BUFFER_BYTES: usize = 2 * 1024 * 1024;

pub struct Hub {
    client: Client,
    origin: Url,
    connections: Semaphore,
    pub files: usize,
    pub ranges_per_file: usize,
    pub connection_limit: usize,
}

impl Hub {
    pub fn new(in_ram: bool) -> Result<Self> {
        let client = Client::builder()
            .https_only(true)
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(20))
            .build()?;
        let origin = Url::parse(&format!(
            "https://huggingface.co/{MODEL}/resolve/{REVISION}/"
        ))?;
        Ok(Self::with_origin(client, origin, in_ram))
    }

    fn with_origin(client: Client, origin: Url, in_ram: bool) -> Self {
        let (files, connection_limit, ranges_per_file) =
            if in_ram { (8, 32, 12) } else { (4, 12, 4) };
        Self {
            client,
            origin,
            connections: Semaphore::new(connection_limit),
            files,
            ranges_per_file,
            connection_limit,
        }
    }

    pub async fn download(
        &self,
        artifact: &Artifact,
        root: &Path,
        received: &AtomicU64,
    ) -> Result<()> {
        let name = artifact
            .path
            .strip_prefix("model/")
            .context("invalid model artifact path")?;
        ensure!(
            inferic_artifacts::valid_path(name),
            "invalid model artifact path"
        );
        let url = self.origin.join(name)?;
        let target = root.join(&artifact.path);
        let temporary = |suffix: &str| root.join(format!("{}.{suffix}", artifact.path));
        let partial = temporary("inferic.partial");
        fs::create_dir_all(target.parent().context("missing model directory")?).await?;

        if artifact.bytes > RANGE_BYTES {
            let striped = temporary("inferic.ranges");
            match self.striped(&url, &striped, artifact, received).await {
                Ok(()) => {
                    fs::rename(&striped, &target).await?;
                    return Ok(());
                }
                Err(error) => {
                    let _ = fs::remove_file(&striped).await;
                    tracing::warn!(file = name, %error, "Hugging Face ranged download failed; retrying the complete file");
                }
            }
        }
        let result = async {
            for attempt in 0..3 {
                match self.whole(&url, &partial, artifact, received).await {
                    Ok(()) => return fs::rename(&partial, &target).await.map_err(Into::into),
                    Err(error) if attempt == 2 => return Err(error),
                    Err(_) => tokio::time::sleep(Duration::from_secs(1 << attempt)).await,
                }
            }
            unreachable!()
        }
        .await;
        if result.is_err() {
            let _ = fs::remove_file(&partial).await;
        }
        result
    }

    async fn striped(
        &self,
        url: &Url,
        partial: &Path,
        artifact: &Artifact,
        received: &AtomicU64,
    ) -> Result<()> {
        fs::File::create(partial)
            .await?
            .set_len(artifact.bytes)
            .await?;
        stream::iter((0..artifact.bytes).step_by(RANGE_BYTES as usize))
            .map(|start| {
                let end = (start + RANGE_BYTES).min(artifact.bytes) - 1;
                self.range(url, partial, artifact.bytes, start, end, received)
            })
            .buffer_unordered(self.ranges_per_file)
            .try_for_each(|()| async { Ok(()) })
            .await?;
        ensure!(
            verify_file(partial, artifact).await?,
            "Hugging Face shard SHA-256 mismatch"
        );
        Ok(())
    }

    async fn range(
        &self,
        url: &Url,
        path: &Path,
        size: u64,
        start: u64,
        end: u64,
        received: &AtomicU64,
    ) -> Result<()> {
        let mut offset = start;
        for attempt in 0..3 {
            let result = async {
                let _connection = self.connections.acquire().await?;
                let mut response = self
                    .client
                    .get(url.clone())
                    .header(header::RANGE, format!("bytes={offset}-{end}"))
                    .send()
                    .await
                    .map_err(reqwest::Error::without_url)?
                    .error_for_status()
                    .map_err(reqwest::Error::without_url)?;
                let expected = format!("bytes {offset}-{end}/{size}");
                ensure!(
                    response.status() == StatusCode::PARTIAL_CONTENT
                        && response
                            .headers()
                            .get(header::CONTENT_RANGE)
                            .is_some_and(|value| value == &expected),
                    "Hugging Face did not return the requested byte range"
                );
                let mut file = fs::OpenOptions::new().write(true).open(path).await?;
                file.seek(SeekFrom::Start(offset)).await?;
                let mut writer = BufWriter::with_capacity(BUFFER_BYTES, file);
                let result = copy(&mut response, &mut writer, &mut offset, end + 1, received).await;
                writer.flush().await?;
                result
            }
            .await;
            match result {
                Err(error)
                    if attempt < 2
                        && error.downcast_ref::<reqwest::Error>().is_some()
                        && offset <= end =>
                {
                    tokio::time::sleep(Duration::from_secs(1 << attempt)).await;
                }
                result => return result,
            }
        }
        unreachable!()
    }

    async fn whole(
        &self,
        url: &Url,
        path: &Path,
        artifact: &Artifact,
        received: &AtomicU64,
    ) -> Result<()> {
        let _connection = self.connections.acquire().await?;
        let mut response = self
            .client
            .get(url.clone())
            .send()
            .await
            .map_err(reqwest::Error::without_url)?
            .error_for_status()
            .map_err(reqwest::Error::without_url)?;
        ensure!(
            response.status() == StatusCode::OK,
            "Hugging Face did not return a complete file"
        );
        let mut writer = BufWriter::with_capacity(BUFFER_BYTES, fs::File::create(path).await?);
        copy(&mut response, &mut writer, &mut 0, artifact.bytes, received).await?;
        writer.flush().await?;
        drop(writer);
        ensure!(
            verify_file(path, artifact).await?,
            "Hugging Face file SHA-256 mismatch"
        );
        Ok(())
    }
}

async fn copy(
    response: &mut reqwest::Response,
    writer: &mut BufWriter<fs::File>,
    offset: &mut u64,
    end: u64,
    received: &AtomicU64,
) -> Result<()> {
    while let Some(bytes) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(
            bytes.len() as u64 <= end - *offset,
            "oversized Hugging Face model response"
        );
        writer.write_all(&bytes).await?;
        *offset += bytes.len() as u64;
        received.fetch_add(bytes.len() as u64, Relaxed);
    }
    ensure!(*offset == end, "incomplete Hugging Face model response");
    Ok(())
}

pub async fn verify_file(path: &Path, artifact: &Artifact) -> Result<bool> {
    let path = path.to_owned();
    let expected = artifact.sha256.clone();
    let size = artifact.bytes;
    tokio::task::spawn_blocking(move || {
        let mut file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        if file.metadata()?.len() != size {
            return Ok(false);
        }
        let mut hash = Sha256::new();
        std::io::copy(&mut file, &mut hash)?;
        Ok(hex::encode(hash.finalize()) == expected)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Bytes, http::HeaderMap, routing::get};

    #[test]
    fn ram_downloads_use_faultics_parallel_limits() {
        let ram = Hub::new(true).unwrap();
        assert_eq!(
            (ram.files, ram.connection_limit, ram.ranges_per_file),
            (8, 32, 12)
        );
        let disk = Hub::new(false).unwrap();
        assert!(disk.connection_limit < ram.connection_limit);
    }

    #[tokio::test]
    #[ignore = "requires loopback networking"]
    async fn ranges_publish_verified_files_and_fall_back_when_ranges_are_unavailable() {
        let root = std::env::temp_dir().join(format!("inferic-hub-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).await.unwrap();
        let mut data = vec![7; RANGE_BYTES as usize];
        data.extend_from_slice(b"trailing bytes");
        let digest = hex::encode(Sha256::digest(&data));
        let data = Bytes::from(data);
        let fixture = data.clone();
        let routes = Router::new()
            .route(
                "/parallel.safetensors",
                get(move |headers: HeaderMap| {
                    let fixture = fixture.clone();
                    async move {
                        let range = headers[header::RANGE]
                            .to_str()
                            .unwrap()
                            .strip_prefix("bytes=")
                            .unwrap();
                        let (start, end) = range.split_once('-').unwrap();
                        let (start, end): (usize, usize) =
                            (start.parse().unwrap(), end.parse().unwrap());
                        if start == 0 {
                            tokio::time::sleep(Duration::from_millis(30)).await;
                        }
                        (
                            StatusCode::PARTIAL_CONTENT,
                            [(
                                header::CONTENT_RANGE,
                                format!("bytes {start}-{end}/{}", fixture.len()),
                            )],
                            fixture.slice(start..=end),
                        )
                    }
                }),
            )
            .route(
                "/fallback.safetensors",
                get({
                    let data = data.clone();
                    move || {
                        let data = data.clone();
                        async move { data }
                    }
                }),
            )
            .route("/corrupt.json", get(|| async { "wrong" }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let hub = Hub::with_origin(Client::builder().no_proxy().build().unwrap(), host, true);
        let received = AtomicU64::new(0);
        for name in ["parallel.safetensors", "fallback.safetensors"] {
            let artifact = Artifact {
                path: format!("model/{name}"),
                bytes: data.len() as u64,
                sha256: digest.clone(),
                range_sha256: vec![],
            };
            hub.download(&artifact, &root, &received).await.unwrap();
            assert!(
                verify_file(&root.join(&artifact.path), &artifact)
                    .await
                    .unwrap()
            );
            assert!(
                !root
                    .join(format!("{}.inferic.partial", artifact.path))
                    .exists()
            );
        }
        let corrupt = Artifact {
            path: "model/corrupt.json".into(),
            bytes: 5,
            sha256: "0".repeat(64),
            range_sha256: vec![],
        };
        assert!(hub.download(&corrupt, &root, &received).await.is_err());
        assert!(!root.join(&corrupt.path).exists());
        assert!(!root.join("model/corrupt.json.inferic.partial").exists());
        server.abort();
        fs::remove_dir_all(root).await.unwrap();
    }
}
