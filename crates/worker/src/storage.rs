use anyhow::{Context, Result, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use inferic_artifacts::{Artifact, Manifest, PART_BYTES, SignRequest, StorageError};
use reqwest::{Client, Method, Response, StatusCode, header};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    future::Future,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncSeekExt, SeekFrom},
};

pub async fn verify_file_digest(path: &Path, size: u64, expected: &str) -> Result<bool> {
    let path = path.to_owned();
    let expected = expected.to_owned();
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
    ) -> Result<bool> {
        let key = artifact.key();
        let path = root.join(&artifact.path);
        if retry(|| self.exists(&key, artifact.bytes)).await? {
            return Ok(false);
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
        Ok(true)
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
            urls: Default::default(),
        };
        let bytes = serde_json::to_vec(&descriptor).unwrap();
        let digest = hex::encode(Sha256::digest(&bytes));
        assert!(decode_bootstrap(worker, &digest, &bytes).is_ok());
        assert!(decode_bootstrap(uuid::Uuid::new_v4(), &digest, &bytes).is_err());
        assert!(decode_bootstrap(worker, &"0".repeat(64), &bytes).is_err());
    }
}
