mod ranges;
pub(crate) use ranges::{RangeTuning, RangeWindow};

use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt, stream, stream::FuturesUnordered};
use inferic_artifacts::{Artifact, Manifest, PART_BYTES, SignRequest, StorageError};
use reqwest::{Client, Method, Response, StatusCode, header};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    collections::BTreeMap,
    future::Future,
    path::{Path, PathBuf},
    sync::atomic::Ordering::Relaxed,
    time::{Duration, Instant},
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom},
};

pub(crate) const MODEL_DOWNLOAD_FILES: usize = 4;

pub async fn bootstrap(
    config: &super::Config,
) -> Result<Option<inferic_protocol::BootstrapArtifacts>> {
    let Some(object) = &config.bootstrap else {
        return Ok(None);
    };
    let url = reqwest::Url::parse(&object.url).context("invalid bootstrap descriptor URL")?;
    ensure!(
        url.scheme() == "https",
        "bootstrap descriptor requires HTTPS"
    );
    const MAX_DESCRIPTOR_BYTES: usize = 2 * 1024 * 1024;
    let bytes = tokio::time::timeout(Duration::from_secs(12), async {
        let response = super::client(false)?
            .get(url)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        let mut response = storage_checked(response).await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(reqwest::Error::without_url)?
        {
            ensure!(
                chunk.len() <= MAX_DESCRIPTOR_BYTES - bytes.len(),
                "worker bootstrap descriptor is too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        Ok::<_, anyhow::Error>(bytes)
    })
    .await
    .context("worker bootstrap descriptor timed out")??;
    decode_bootstrap(config.id, &object.sha256, &bytes).map(Some)
}

fn decode_bootstrap(
    worker: uuid::Uuid,
    digest: &str,
    bytes: &[u8],
) -> Result<inferic_protocol::BootstrapArtifacts> {
    verify_bytes(bytes, digest).context("bootstrap descriptor digest verification failed")?;
    let descriptor: inferic_protocol::BootstrapArtifacts =
        serde_json::from_slice(bytes).context("invalid bootstrap descriptor")?;
    ensure!(
        descriptor.worker == worker,
        "bootstrap descriptor belongs to another worker"
    );
    descriptor.manifest.validate()?;
    for artifact in descriptor
        .manifest
        .files
        .iter()
        .filter(|file| file.path.starts_with("model/"))
    {
        let url = descriptor
            .urls
            .get(&artifact.path)
            .context("bootstrap descriptor is missing a model URL")?;
        ensure!(
            url.starts_with("https://"),
            "bootstrap model URL requires HTTPS"
        );
    }
    Ok(descriptor)
}

#[derive(Clone)]
pub struct Storage {
    client: Client,
    signer: String,
    token: String,
    release: String,
}

impl Storage {
    pub fn new(config: &super::Config) -> Result<Self> {
        Ok(Self {
            client: super::client(false)?,
            signer: format!("{}/worker/{}/sign", config.origin, config.id),
            token: config.token.clone(),
            release: config.release.clone(),
        })
    }

    async fn sign(&self, method: Method, key: &str, fields: &[(&str, &str)]) -> Result<String> {
        let request = SignRequest {
            method: method.as_str().into(),
            key: format!("{}/{key}", self.release),
            query: fields
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
        };
        let response = checked(
            self.client
                .post(&self.signer)
                .bearer_auth(&self.token)
                .json(&request)
                .send()
                .await?,
        )
        .await?;
        let reply = response
            .json::<serde_json::Value>()
            .await
            .map_err(reqwest::Error::without_url)?;
        Ok(reply["url"]
            .as_str()
            .context("gateway returned no signed URL")?
            .into())
    }

    async fn object(
        &self,
        method: Method,
        key: &str,
        fields: &[(&str, &str)],
        body: Option<Vec<u8>>,
    ) -> Result<Response> {
        let url = self.sign(method.clone(), key, fields).await?;
        let mut request = self.client.request(method.clone(), url);
        if method == Method::POST && fields.iter().any(|(key, _)| *key == "uploadId") {
            request = request.header(header::CONTENT_TYPE, "application/xml");
        }
        if let Some(body) = body {
            request = request.body(body);
        }
        Ok(request.send().await.map_err(reqwest::Error::without_url)?)
    }

    async fn exists(&self, key: &str, size: u64) -> Result<bool> {
        let response = self.object(Method::HEAD, key, &[], None).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        let length = storage_checked(response)
            .await?
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok());
        Ok(length == Some(size))
    }

    pub async fn upload(
        &self,
        root: &Path,
        artifact: &Artifact,
        copied: impl Fn(u64),
    ) -> Result<()> {
        let key = artifact.key();
        let path = root.join(&artifact.path);
        if retry(|| self.exists(&key, artifact.bytes)).await? {
            copied(artifact.bytes);
            return Ok(());
        }
        if artifact.bytes <= PART_BYTES {
            let bytes = fs::read(path).await?;
            retry(|| async {
                storage_checked(
                    self.object(Method::PUT, &key, &[], Some(bytes.clone()))
                        .await?,
                )
                .await?;
                Ok(())
            })
            .await?;
            copied(artifact.bytes);
        } else {
            self.multipart(&key, &path, artifact.bytes, &copied).await?;
        }
        ensure!(
            retry(|| self.exists(&key, artifact.bytes)).await?,
            "uploaded object is unavailable"
        );
        Ok(())
    }

    async fn multipart(
        &self,
        key: &str,
        path: &Path,
        size: u64,
        copied: &impl Fn(u64),
    ) -> Result<()> {
        #[derive(Deserialize)]
        struct Initiated {
            #[serde(rename = "UploadId")]
            id: String,
        }
        let response = storage_checked(
            self.object(Method::POST, key, &[("uploads", "")], Some(Vec::new()))
                .await?,
        )
        .await?;
        let xml = response.text().await.map_err(reqwest::Error::without_url)?;
        let initiated: Initiated = quick_xml::de::from_str(&xml)?;
        let id = initiated.id;
        let result = async {
            let parts = stream::iter(1..=size.div_ceil(PART_BYTES))
                .map(|number| {
                    let id = &id;
                    async move {
                        let start = (number - 1) * PART_BYTES;
                        let length = (size - start).min(PART_BYTES);
                        let mut file = fs::File::open(path).await?;
                        file.seek(SeekFrom::Start(start)).await?;
                        let mut bytes = vec![0; length as usize];
                        file.read_exact(&mut bytes).await?;
                        let number_text = number.to_string();
                        let fields = [
                            ("partNumber", number_text.as_str()),
                            ("uploadId", id.as_str()),
                        ];
                        let etag = retry(|| async {
                            let response = storage_checked(
                                self.object(Method::PUT, key, &fields, Some(bytes.clone()))
                                    .await?,
                            )
                            .await?;
                            Ok(response
                                .headers()
                                .get(header::ETAG)
                                .context("part has no ETag")?
                                .to_str()?
                                .to_owned())
                        })
                        .await?;
                        copied(length);
                        Ok::<_, anyhow::Error>((number, etag))
                    }
                })
                .buffered(6)
                .try_collect::<Vec<_>>()
                .await?;
            let mut complete = String::from("<CompleteMultipartUpload>");
            for (number, etag) in parts {
                use std::fmt::Write;
                write!(
                    complete,
                    "<Part><PartNumber>{number}</PartNumber><ETag>{}</ETag></Part>",
                    quick_xml::escape::escape(etag)
                )?;
            }
            complete.push_str("</CompleteMultipartUpload>");
            let response = storage_checked(
                self.object(
                    Method::POST,
                    key,
                    &[("uploadId", &id)],
                    Some(complete.into_bytes()),
                )
                .await?,
            )
            .await?;
            let request_id = response
                .headers()
                .get("x-amz-request-id")
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned);
            let xml = response.text().await.map_err(reqwest::Error::without_url)?;
            if !xml.contains("<CompleteMultipartUploadResult") {
                return Err(StorageError::from_xml(
                    StatusCode::OK,
                    xml.as_bytes(),
                    request_id.as_deref(),
                ))
                .context("Object Storage rejected multipart upload completion");
            }
            Ok(())
        }
        .await;
        if result.is_err() {
            let _ = self
                .object(Method::DELETE, key, &[("uploadId", &id)], None)
                .await;
        }
        result
    }

    pub async fn publish(&self, manifest: &Manifest) -> Result<()> {
        let bytes = serde_json::to_vec(manifest)?;
        retry(|| async {
            storage_checked(
                self.object(Method::PUT, "manifest.json", &[], Some(bytes.clone()))
                    .await?,
            )
            .await?;
            Ok(())
        })
        .await
    }

    pub async fn download_with_progress(
        &self,
        artifact: &Artifact,
        signed_url: Option<&String>,
        root: &Path,
        tuning: &RangeTuning,
        mut progress: impl FnMut(u64),
    ) -> Result<()> {
        let target = root.join(&artifact.path);
        fs::create_dir_all(
            target
                .parent()
                .context("artifact has no parent directory")?,
        )
        .await?;
        let partial = root.join(format!("{}.inferic.partial", artifact.path));
        let key = artifact.key();
        let url = match signed_url {
            Some(url) => Cow::Borrowed(url.as_str()),
            None => Cow::Owned(retry(|| self.sign(Method::GET, &key, &[])).await?),
        };
        let mut file = fs::File::create(&partial).await?;
        file.set_max_buf_size(8 * 1024 * 1024);
        let mut reported = 0;
        let mut publish_progress = |bytes| {
            if bytes > reported {
                reported = bytes;
                progress(bytes);
            }
        };
        let mut result = self
            .transfer(artifact, &url, &mut file, tuning, &mut publish_progress)
            .await;
        if signed_url.is_some()
            && result.as_ref().is_err_and(|error| {
                error
                    .downcast_ref::<StorageError>()
                    .is_some_and(|error| error.status == StatusCode::FORBIDDEN)
            })
        {
            result = async {
                let fresh = retry(|| self.sign(Method::GET, &key, &[])).await?;
                file.set_len(0).await?;
                file.seek(SeekFrom::Start(0)).await?;
                self.transfer(artifact, &fresh, &mut file, tuning, &mut publish_progress)
                    .await
            }
            .await;
        }
        drop(file);
        if let Err(error) = result {
            let _ = fs::remove_file(&partial).await;
            return Err(error);
        }
        fs::rename(partial, target).await?;
        Ok(())
    }

    async fn transfer(
        &self,
        artifact: &Artifact,
        url: &str,
        output: &mut fs::File,
        tuning: &RangeTuning,
        mut progress: impl FnMut(u64),
    ) -> Result<()> {
        let mut pending = FuturesUnordered::new();
        let mut offsets = (0..artifact.bytes).step_by(PART_BYTES as usize).enumerate();
        let mut ordered = BTreeMap::new();
        let mut hash = artifact.range_sha256.is_empty().then(Sha256::new);
        let mut written = 0;
        loop {
            while pending.len() + ordered.len() < tuning.limit() {
                let Some((index, begin)) = offsets.next() else {
                    break;
                };
                let end = begin.saturating_add(PART_BYTES).min(artifact.bytes) - 1;
                pending.push(self.fetch_range(
                    url,
                    begin,
                    end,
                    artifact.bytes,
                    artifact.range_sha256.get(index),
                    tuning,
                ));
            }
            if pending.is_empty() {
                break;
            }
            let part = tokio::select! {
                part = pending.next() => part.context("model range queue ended")??,
                _ = tuning.changed.notified() => continue,
            };
            if let Some(full_hash) = &mut hash {
                let (begin, bytes) = part;
                ordered.insert(begin, (bytes, Instant::now()));
                while let Some((bytes, arrived)) = ordered.remove(&written) {
                    tuning.ordered_ms.fetch_add(millis_since(arrived), Relaxed);
                    let began = Instant::now();
                    full_hash.update(&bytes);
                    tuning.hash_ms.fetch_add(millis_since(began), Relaxed);
                    let began = Instant::now();
                    output.write_all(&bytes).await?;
                    tuning.write_ms.fetch_add(millis_since(began), Relaxed);
                    written += bytes.len() as u64;
                }
            } else {
                let (begin, bytes) = part;
                let began = Instant::now();
                output.seek(SeekFrom::Start(begin)).await?;
                output.write_all(&bytes).await?;
                tuning.write_ms.fetch_add(millis_since(began), Relaxed);
                written += bytes.len() as u64;
            }
            progress(written);
        }
        ensure!(written == artifact.bytes, "incomplete verified artifact");
        if let Some(hash) = hash {
            ensure!(
                hex::encode(hash.finalize()) == artifact.sha256,
                "artifact SHA-256 mismatch"
            );
        }
        output.flush().await?;
        Ok(())
    }

    async fn fetch_range(
        &self,
        url: &str,
        begin: u64,
        end: u64,
        size: u64,
        expected: Option<&String>,
        tuning: &RangeTuning,
    ) -> Result<(u64, Vec<u8>)> {
        struct Active<'a>(&'a RangeTuning);
        impl Drop for Active<'_> {
            fn drop(&mut self) {
                self.0.active.fetch_sub(1, Relaxed);
            }
        }
        tuning.active.fetch_add(1, Relaxed);
        let _active = Active(tuning);
        let part = retry(|| async {
            let began = Instant::now();
            let part = self.range(url, begin, end, size).await;
            tuning.read_ms.fetch_add(millis_since(began), Relaxed);
            let part = match part {
                Ok(part) => part,
                Err(error) => {
                    let throttled = error.downcast_ref::<StorageError>().is_some_and(|error| {
                        matches!(
                            error.status,
                            StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
                        )
                    });
                    tuning.failed_read(throttled);
                    return Err(error);
                }
            };
            tuning.read_bytes.fetch_add(part.len() as u64, Relaxed);
            if let Some(expected) = expected {
                let began = Instant::now();
                let verified = verify_bytes(&part, expected);
                tuning.hash_ms.fetch_add(millis_since(began), Relaxed);
                if let Err(error) = verified {
                    tuning.failed_read(false);
                    return Err(error);
                }
            }
            Ok(part)
        })
        .await?;
        Ok((begin, part))
    }

    async fn range(&self, url: &str, begin: u64, end: u64, size: u64) -> Result<Vec<u8>> {
        let mut response = storage_checked(
            self.client
                .get(url)
                .header(header::RANGE, format!("bytes={begin}-{end}"))
                .send()
                .await
                .map_err(reqwest::Error::without_url)?,
        )
        .await?;
        let expected = format!("bytes {begin}-{end}/{size}");
        ensure!(
            response.status() == StatusCode::PARTIAL_CONTENT
                && response
                    .headers()
                    .get(header::CONTENT_RANGE)
                    .is_some_and(|value| value == &expected),
            "Object Storage returned incorrect range"
        );
        let length = (end - begin + 1) as usize;
        let mut part = Vec::with_capacity(length);
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(reqwest::Error::without_url)?
        {
            ensure!(
                chunk.len() <= length - part.len(),
                "oversized Object Storage range"
            );
            part.extend_from_slice(&chunk);
        }
        ensure!(part.len() == length, "incomplete Object Storage range");
        Ok(part)
    }
}

fn millis_since(began: Instant) -> u64 {
    began.elapsed().as_millis() as u64
}

fn verify_bytes(bytes: &[u8], expected: &str) -> Result<()> {
    ensure!(
        hex::encode(Sha256::digest(bytes)) == expected,
        "artifact range SHA-256 mismatch"
    );
    Ok(())
}

pub async fn range_digests(path: PathBuf) -> Result<(String, Vec<String>)> {
    tokio::task::spawn_blocking(move || {
        use std::io::Read;
        let mut file = std::fs::File::open(path)?;
        let mut remaining = file.metadata()?.len();
        let mut buffer = vec![0; remaining.min(PART_BYTES) as usize];
        let mut full = Sha256::new();
        let mut ranges = Vec::new();
        while remaining > 0 {
            let length = remaining.min(PART_BYTES) as usize;
            let part = &mut buffer[..length];
            file.read_exact(part)?;
            full.update(&*part);
            ranges.push(hex::encode(Sha256::digest(part)));
            remaining -= length as u64;
        }
        Ok((hex::encode(full.finalize()), ranges))
    })
    .await?
}

pub async fn checked(response: Response) -> Result<Response> {
    Ok(response
        .error_for_status()
        .map_err(reqwest::Error::without_url)?)
}

async fn storage_checked(response: Response) -> Result<Response> {
    if response.status().is_success() {
        Ok(response)
    } else {
        Err(StorageError::from_response(response).await.into())
    }
}

pub async fn retry<T, Work, Pending>(mut operation: Work) -> Result<T>
where
    Work: FnMut() -> Pending,
    Pending: Future<Output = Result<T>>,
{
    for delay in [250, 500, 1_000, 2_000] {
        match operation().await {
            Ok(result) => return Ok(result),
            Err(error) => {
                if error
                    .downcast_ref::<reqwest::Error>()
                    .and_then(reqwest::Error::status)
                    .or_else(|| {
                        error
                            .downcast_ref::<StorageError>()
                            .map(|error| error.status)
                    })
                    .is_some_and(|status| {
                        status.is_client_error()
                            && !matches!(
                                status,
                                StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS
                            )
                    })
                {
                    return Err(error);
                }
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
        }
    }
    operation().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Bytes, http::HeaderMap, routing::get};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn bootstrap_descriptor_rejects_wrong_worker_or_digest() {
        let worker = uuid::Uuid::new_v4();
        let paths = ["model/config.json", "model/model.safetensors"];
        let descriptor = inferic_protocol::BootstrapArtifacts {
            worker,
            owner: uuid::Uuid::new_v4(),
            manifest: Manifest {
                release: inferic_artifacts::RELEASE.into(),
                revision: inferic_artifacts::REVISION.into(),
                image: inferic_artifacts::IMAGE.into(),
                files: paths
                    .iter()
                    .map(|path| Artifact {
                        path: (*path).into(),
                        sha256: "a".repeat(64),
                        bytes: 1,
                        range_sha256: vec![],
                    })
                    .collect(),
            },
            urls: paths
                .into_iter()
                .map(|path| (path.into(), "https://storage.example/model".into()))
                .collect(),
        };
        let bytes = serde_json::to_vec(&descriptor).unwrap();
        let digest = hex::encode(Sha256::digest(&bytes));
        assert!(decode_bootstrap(worker, &digest, &bytes).is_ok());
        assert!(decode_bootstrap(uuid::Uuid::new_v4(), &digest, &bytes).is_err());
        assert!(decode_bootstrap(worker, &"0".repeat(64), &bytes).is_err());
    }

    #[tokio::test]
    #[ignore = "requires loopback networking"]
    async fn verified_ranges_write_by_offset_and_legacy_files_publish_atomically() {
        let root = std::env::temp_dir().join(format!("inferic-transfer-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).await.unwrap();
        let mut data = vec![7; PART_BYTES as usize];
        data.extend_from_slice(b"last part");
        let sha256 = hex::encode(Sha256::digest(&data));
        let range_sha256 = data
            .chunks(PART_BYTES as usize)
            .map(|part| hex::encode(Sha256::digest(part)))
            .collect();
        let data = Bytes::from(data);
        let sample = data.clone();
        let attempts = Arc::new(AtomicUsize::new(0));
        let retries = attempts.clone();
        let router = Router::new().route(
            "/object",
            get(move |headers: HeaderMap| {
                let sample = sample.clone();
                let retries = retries.clone();
                async move {
                    let range = headers[header::RANGE]
                        .to_str()
                        .unwrap()
                        .strip_prefix("bytes=")
                        .unwrap();
                    let (start, end) = range.split_once('-').unwrap();
                    let start: usize = start.parse().unwrap();
                    let end: usize = end.parse().unwrap();
                    if start == 0 {
                        tokio::time::sleep(Duration::from_millis(400)).await;
                    }
                    let part = sample.slice(start..=end);
                    let part = if start > 0 && retries.fetch_add(1, Ordering::Relaxed) == 0 {
                        Bytes::from(vec![0; part.len()])
                    } else {
                        part
                    };
                    (
                        StatusCode::PARTIAL_CONTENT,
                        [(
                            header::CONTENT_RANGE,
                            format!("bytes {start}-{end}/{}", sample.len()),
                        )],
                        part,
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/object", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let storage = Storage {
            client: Client::builder().no_proxy().build().unwrap(),
            signer: String::new(),
            token: String::new(),
            release: String::new(),
        };
        let runtime = Artifact {
            path: "model/verified.safetensors".into(),
            bytes: data.len() as u64,
            sha256: sha256.clone(),
            range_sha256,
        };
        let tuning = RangeTuning::default();
        storage
            .download_with_progress(&runtime, Some(&url), &root, &tuning, |_| {})
            .await
            .unwrap();
        assert_eq!(
            fs::read(root.join(&runtime.path)).await.unwrap().as_slice(),
            data.as_ref()
        );
        assert_eq!(attempts.load(Ordering::Relaxed), 2);

        let mut legacy = Artifact {
            path: "model/test.safetensors".into(),
            bytes: data.len() as u64,
            sha256: "0".repeat(64),
            range_sha256: Vec::new(),
        };
        assert!(
            storage
                .download_with_progress(&legacy, Some(&url), &root, &tuning, |_| {})
                .await
                .is_err()
        );
        assert!(!root.join(&legacy.path).exists());
        legacy.sha256 = sha256;
        storage
            .download_with_progress(&legacy, Some(&url), &root, &tuning, |_| {})
            .await
            .unwrap();
        assert_eq!(
            fs::read(root.join(&legacy.path)).await.unwrap().as_slice(),
            data.as_ref()
        );
        server.abort();
        fs::remove_dir_all(root).await.unwrap();
    }
}
