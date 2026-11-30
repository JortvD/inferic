use crate::artifacts::{Artifact, Manifest};
use anyhow::{Context, Result, anyhow, ensure};
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::{Client, Method, Response, StatusCode, header};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    future::Future,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, SeekFrom},
};

const MIB: u64 = 1024 * 1024;
const PART_SIZE: u64 = 32 * MIB;
const RANGE_SIZE: u64 = 64 * MIB;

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
        let query = fields
            .iter()
            .copied()
            .collect::<std::collections::BTreeMap<_, _>>();
        let payload = json!({"method": method.as_str(), "key": format!("{}/{key}", self.release), "query": query});
        let response = checked(
            self.client
                .post(&self.signer)
                .bearer_auth(&self.token)
                .json(&payload)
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
        let length = checked(response)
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
        if artifact.bytes <= PART_SIZE {
            let bytes = fs::read(path).await?;
            retry(|| async {
                checked(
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
        let response = checked(
            self.object(Method::POST, key, &[("uploads", "")], Some(Vec::new()))
                .await?,
        )
        .await?;
        let xml = response.text().await.map_err(reqwest::Error::without_url)?;
        let initiated: Initiated = quick_xml::de::from_str(&xml)?;
        let id = initiated.id;
        let result = async {
            let parts = stream::iter(1..=size.div_ceil(PART_SIZE))
                .map(|number| {
                    let id = &id;
                    async move {
                        let start = (number - 1) * PART_SIZE;
                        let length = (size - start).min(PART_SIZE);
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
                            let response = checked(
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
            let response = checked(
                self.object(
                    Method::POST,
                    key,
                    &[("uploadId", &id)],
                    Some(complete.into_bytes()),
                )
                .await?,
            )
            .await?;
            let xml = response.text().await.map_err(reqwest::Error::without_url)?;
            ensure!(
                xml.contains("CompleteMultipartUploadResult"),
                "Object Storage rejected upload completion"
            );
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
            checked(
                self.object(Method::PUT, "manifest.json", &[], Some(bytes.clone()))
                    .await?,
            )
            .await?;
            Ok(())
        })
        .await
    }

    pub async fn download(&self, manifest: &Manifest, root: &Path) -> Result<Duration> {
        let mut files = Vec::new();
        let mut ranges = Vec::new();
        for artifact in &manifest.files {
            let target = root.join(&artifact.path);
            fs::create_dir_all(
                target
                    .parent()
                    .context("artifact has no parent directory")?,
            )
            .await?;
            let temporary = root.join(format!("{}.inferic.partial", artifact.path));
            let file = fs::File::create(&temporary).await?;
            file.set_len(artifact.bytes).await?;
            let key = artifact.key();
            let url = retry(|| self.sign(Method::GET, &key, &[])).await?;
            for offset in (0..artifact.bytes).step_by(RANGE_SIZE as usize) {
                ranges.push((&artifact.bytes, offset, url.clone(), temporary.clone()));
            }
            files.push((artifact, target, temporary));
        }
        stream::iter(ranges)
            .map(|(size, begin, url, target)| async move {
                let end = (begin + RANGE_SIZE).min(*size) - 1;
                retry(|| self.range(&url, &target, begin, end, *size)).await
            })
            .buffer_unordered(24)
            .try_collect::<Vec<_>>()
            .await?;
        let began = Instant::now();
        stream::iter(files)
            .map(|(artifact, target, temporary)| async move {
                verify(&temporary, &artifact.sha256)
                    .await
                    .with_context(|| format!("verify {}", artifact.path))?;
                fs::rename(temporary, target).await?;
                Ok::<_, anyhow::Error>(())
            })
            .buffer_unordered(4)
            .try_collect::<Vec<_>>()
            .await?;
        Ok(began.elapsed())
    }

    async fn range(&self, url: &str, path: &Path, begin: u64, end: u64, size: u64) -> Result<()> {
        let mut response = checked(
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
        let mut file = fs::OpenOptions::new().write(true).open(path).await?;
        file.seek(SeekFrom::Start(begin)).await?;
        let mut left = end - begin + 1;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(reqwest::Error::without_url)?
        {
            ensure!(chunk.len() as u64 <= left, "oversized Object Storage range");
            file.write_all(&chunk).await?;
            left -= chunk.len() as u64;
        }
        ensure!(left == 0, "incomplete Object Storage range");
        file.flush().await?;
        Ok(())
    }
}

impl Artifact {
    fn key(&self) -> String {
        format!("{}/{}", self.sha256, self.path)
    }
}

pub async fn digest(path: PathBuf) -> Result<String> {
    tokio::task::spawn_blocking(move || {
        let mut file = std::io::BufReader::new(std::fs::File::open(path)?);
        let mut hash = Sha256::new();
        std::io::copy(&mut file, &mut hash)?;
        Ok(hex::encode(hash.finalize()))
    })
    .await?
}

pub async fn verify(path: &Path, expected: &str) -> Result<()> {
    ensure!(digest(path.into()).await? == expected, "SHA-256 mismatch");
    Ok(())
}

pub async fn checked(response: Response) -> Result<Response> {
    Ok(response
        .error_for_status()
        .map_err(reqwest::Error::without_url)?)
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
    operation().await.map_err(|error| anyhow!("{error}"))
}
