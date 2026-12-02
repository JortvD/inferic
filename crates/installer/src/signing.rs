use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use inferic_artifacts::{Manifest, RELEASE, SignRequest, valid_digest, valid_path};
use inferic_protocol::{BootstrapArtifacts, BootstrapObject};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path};
use time::OffsetDateTime;

/// A private S3-compatible bucket and the gateway's credentials for it.
pub struct ArtifactStore {
    bucket: String,
    region: String,
    host: String,
    access_key: String,
    secret_key: zeroize::Zeroizing<String>,
    http: reqwest::Client,
    worker_binary: tokio::sync::OnceCell<(String, String)>,
}

impl ArtifactStore {
    pub fn new(
        bucket: String,
        region: String,
        host: String,
        access_key: String,
        secret_key: String,
    ) -> Result<Self> {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(15))
            .build()?;
        Ok(Self {
            bucket,
            region,
            host,
            access_key,
            secret_key: zeroize::Zeroizing::new(secret_key),
            http,
            worker_binary: tokio::sync::OnceCell::new(),
        })
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    pub fn region(&self) -> &str {
        &self.region
    }

    pub async fn prepare_bootstrap(
        &self,
        owner: uuid::Uuid,
        worker: uuid::Uuid,
        manifest: Manifest,
        binary_path: &Path,
    ) -> Result<crate::bootstrap::Bootstrap> {
        let (key, digest) = self
            .worker_binary
            .get_or_try_init(|| async {
                let bytes = tokio::fs::read(binary_path)
                    .await
                    .context("read the worker executable")?;
                let digest = hex::encode(Sha256::digest(&bytes));
                let key = format!("bootstrap/{owner}/binary/{digest}");
                let response = self
                    .http
                    .head(self.bootstrap_url("HEAD", &key, 60)?)
                    .send()
                    .await
                    .map_err(reqwest::Error::without_url)?;
                if response.status() == reqwest::StatusCode::NOT_FOUND {
                    self.write_bootstrap(&key, bytes).await?;
                } else {
                    response
                        .error_for_status()
                        .map_err(reqwest::Error::without_url)?;
                }
                Ok::<_, anyhow::Error>((key, digest))
            })
            .await?;
        let binary = BootstrapObject {
            url: self.bootstrap_url("GET", key, 900)?,
            sha256: digest.clone(),
        };
        manifest.validate()?;
        let descriptor = serde_json::to_vec(&BootstrapArtifacts {
            worker,
            owner,
            manifest,
            urls: BTreeMap::new(),
        })?;
        let sha256 = hex::encode(Sha256::digest(&descriptor));
        let key = format!("bootstrap/{owner}/runs/{worker}");
        self.write_bootstrap(&key, descriptor).await?;
        Ok(crate::bootstrap::Bootstrap {
            binary,
            artifacts: BootstrapObject {
                url: self.bootstrap_url("GET", &key, 900)?,
                sha256,
            },
        })
    }

    fn bootstrap_url(&self, method: &str, key: &str, seconds: u32) -> Result<String> {
        self.presign(
            &SignRequest {
                method: method.into(),
                key: key.into(),
                query: BTreeMap::new(),
            },
            seconds,
        )
    }

    async fn write_bootstrap(&self, key: &str, bytes: Vec<u8>) -> Result<()> {
        let response = self
            .http
            .put(self.bootstrap_url("PUT", key, 60)?)
            .body(bytes)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        if !response.status().is_success() {
            return Err(inferic_artifacts::StorageError::from_response(response)
                .await
                .into());
        }
        Ok(())
    }

    pub fn download_urls(&self, manifest: &Manifest) -> Result<BTreeMap<String, String>> {
        manifest.validate()?;
        manifest
            .files
            .iter()
            .filter(|file| file.path != inferic_artifacts::RUNTIME_PATH)
            .map(|file| {
                let request = SignRequest {
                    method: "GET".into(),
                    key: format!("{}/{}", manifest.release, file.key()),
                    query: BTreeMap::new(),
                };
                Ok((file.path.clone(), self.sign(&request, false)?))
            })
            .collect()
    }

    pub async fn read_manifest(&self) -> Result<Option<Manifest>> {
        let url = self.sign(
            &SignRequest {
                method: "GET".into(),
                key: format!("{RELEASE}/manifest.json"),
                query: BTreeMap::new(),
            },
            false,
        )?;
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        if !response.status().is_success() {
            let error = inferic_artifacts::StorageError::from_response(response).await;
            if error.status == reqwest::StatusCode::NOT_FOUND && error.code == Some("NoSuchKey") {
                return Ok(None);
            }
            return Err(error.into());
        }
        let manifest: Manifest = response.json().await.map_err(reqwest::Error::without_url)?;
        manifest.validate()?;
        Ok(Some(manifest))
    }

    pub fn sign(&self, request: &SignRequest, staging: bool) -> Result<String> {
        let key = request
            .key
            .strip_prefix(&format!("{RELEASE}/"))
            .unwrap_or_default();
        let valid_key = key == "manifest.json"
            || key
                .split_once('/')
                .is_some_and(|(digest, path)| valid_digest(digest) && valid_path(path));
        ensure!(valid_key, "invalid release object");
        let fields = request.query.keys().map(String::as_str).collect::<Vec<_>>();
        let permitted = match (request.method.as_str(), fields.as_slice()) {
            ("GET" | "HEAD", []) => true,
            ("POST", ["uploads"] | ["uploadId"]) | ("DELETE", ["uploadId"]) => staging,
            ("PUT", [] | ["partNumber", "uploadId"]) => staging,
            _ => false,
        };
        ensure!(permitted, "operation not allowed for this worker");
        self.presign(request, 900)
    }

    pub fn sign_runtime_cache(
        &self,
        installation: uuid::Uuid,
        method: &str,
        digest: &str,
        checksum: Option<&str>,
    ) -> Result<String> {
        ensure!(valid_digest(digest), "invalid runtime cache key");
        let headers = match (method, checksum) {
            ("GET", None) => Vec::new(),
            ("PUT", Some(checksum)) if valid_digest(checksum) => {
                vec![("x-amz-meta-sha256", checksum)]
            }
            _ => anyhow::bail!("invalid runtime cache request"),
        };
        self.presign_with_headers(
            &SignRequest {
                method: method.into(),
                key: format!("runtime-cache/{installation}/{digest}.tar.gz"),
                query: BTreeMap::new(),
            },
            300,
            &headers,
        )
    }

    pub fn sign_checkpoint(
        &self,
        installation: uuid::Uuid,
        id: uuid::Uuid,
        method: &str,
        key: &str,
    ) -> Result<String> {
        ensure!(
            matches!(method, "GET" | "PUT" | "DELETE"),
            "invalid checkpoint method"
        );
        let name = key.strip_prefix(&format!("checkpoints/{installation}/{id}/"));
        ensure!(
            name.is_some_and(|name| {
                name.split_once('/').is_some_and(|(attempt, object)| {
                    uuid::Uuid::parse_str(attempt).is_ok() && valid_digest(object)
                })
            }),
            "invalid checkpoint key"
        );
        self.presign(
            &SignRequest {
                method: method.into(),
                key: key.into(),
                query: BTreeMap::new(),
            },
            60,
        )
    }

    pub async fn delete_checkpoint(
        &self,
        installation: uuid::Uuid,
        id: uuid::Uuid,
        key: &str,
    ) -> Result<()> {
        let url = self.sign_checkpoint(installation, id, "DELETE", key)?;
        self.http
            .delete(url)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?
            .error_for_status()
            .map_err(reqwest::Error::without_url)?;
        Ok(())
    }

    pub async fn ensure_checkpoint_expiry(&self, installation: uuid::Uuid) -> Result<()> {
        let request = |method: &str| SignRequest {
            method: method.into(),
            key: String::new(),
            query: BTreeMap::from([("lifecycle".into(), String::new())]),
        };
        let response = self
            .http
            .get(self.presign(&request("GET"), 60)?)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        let configuration = if response.status().is_success() {
            response.text().await.map_err(reqwest::Error::without_url)?
        } else {
            let error = inferic_artifacts::StorageError::from_response(response).await;
            if error.code != Some("NoSuchLifecycleConfiguration") {
                return Err(error.into());
            }
            "<LifecycleConfiguration xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"></LifecycleConfiguration>".into()
        };
        let Some(configuration) = add_checkpoint_expiry(configuration, installation)? else {
            return Ok(());
        };
        let checksum = STANDARD.encode(Sha256::digest(configuration.as_bytes()));
        let checksum_headers = [
            ("x-amz-checksum-sha256", checksum.as_str()),
            ("x-amz-sdk-checksum-algorithm", "SHA256"),
        ];
        let url = self.presign_with_headers(&request("PUT"), 60, &checksum_headers)?;
        let response = self
            .http
            .put(url)
            .header(reqwest::header::CONTENT_TYPE, "application/xml")
            .header(checksum_headers[0].0, checksum_headers[0].1)
            .header(checksum_headers[1].0, checksum_headers[1].1)
            .body(configuration)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        if !response.status().is_success() {
            return Err(inferic_artifacts::StorageError::from_response(response)
                .await
                .into());
        }
        Ok(())
    }

    fn presign(&self, request: &SignRequest, seconds: u32) -> Result<String> {
        self.presign_with_headers(request, seconds, &[])
    }

    fn presign_with_headers(
        &self,
        request: &SignRequest,
        seconds: u32,
        additional_headers: &[(&str, &str)],
    ) -> Result<String> {
        let now = OffsetDateTime::now_utc();
        let date = format!("{:04}{:02}{:02}", now.year(), now.month() as u8, now.day());
        let timestamp = format!(
            "{date}T{:02}{:02}{:02}Z",
            now.hour(),
            now.minute(),
            now.second()
        );
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let host = &self.host;
        let mut headers = BTreeMap::from([("host", host.as_str())]);
        headers.extend(additional_headers.iter().copied());
        let signed_headers = headers.keys().copied().collect::<Vec<_>>().join(";");
        let canonical_headers = headers
            .iter()
            .map(|(name, value)| format!("{name}:{value}\n"))
            .collect::<String>();
        let path = if request.key.is_empty() {
            format!("/{}", self.bucket)
        } else {
            format!("/{}/{}", self.bucket, request.key)
        };
        let mut query = request.query.clone();
        query.extend([
            ("X-Amz-Algorithm".into(), "AWS4-HMAC-SHA256".into()),
            (
                "X-Amz-Credential".into(),
                format!("{}/{scope}", self.access_key),
            ),
            ("X-Amz-Date".into(), timestamp.clone()),
            ("X-Amz-Expires".into(), seconds.to_string()),
            ("X-Amz-SignedHeaders".into(), signed_headers.clone()),
        ]);
        let query = query
            .iter()
            .map(|(key, value)| format!("{}={}", encode(key), encode(value)))
            .collect::<Vec<_>>()
            .join("&");
        let canonical = format!(
            "{}\n{path}\n{query}\n{canonical_headers}\n{signed_headers}\nUNSIGNED-PAYLOAD",
            request.method
        );
        let payload = format!(
            "AWS4-HMAC-SHA256\n{timestamp}\n{scope}\n{}",
            hex::encode(Sha256::digest(canonical))
        );
        let date_key = mac(
            format!("AWS4{}", self.secret_key.as_str()).as_bytes(),
            &date,
        );
        let region_key = mac(&date_key, &self.region);
        let service_key = mac(&region_key, "s3");
        let signing_key = mac(&service_key, "aws4_request");
        Ok(format!(
            "https://{host}{path}?{query}&X-Amz-Signature={}",
            hex::encode(mac(&signing_key, &payload))
        ))
    }
}

fn add_checkpoint_expiry(
    mut configuration: String,
    installation: uuid::Uuid,
) -> Result<Option<String>> {
    let mut changed = false;
    for (name, prefix) in [
        ("checkpoints", format!("checkpoints/{installation}/")),
        ("bootstrap", format!("bootstrap/{installation}/runs/")),
    ] {
        let id = format!("<ID>inferic-{name}-{installation}</ID>");
        if configuration.contains(&id) {
            continue;
        }
        let index = configuration
            .rfind("</LifecycleConfiguration>")
            .context("unexpected lifecycle configuration response")?;
        configuration.insert_str(index, &format!(
            "<Rule>{id}<Filter><Prefix>{prefix}</Prefix></Filter><Status>Enabled</Status><Expiration><Days>1</Days></Expiration><NoncurrentVersionExpiration><NoncurrentDays>1</NoncurrentDays></NoncurrentVersionExpiration></Rule>"
        ));
        changed = true;
    }
    Ok(changed.then_some(configuration))
}

fn mac(key: &[u8], text: &str) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts arbitrary key lengths");
    mac.update(text.as_bytes());
    mac.finalize().into_bytes().to_vec()
}

fn encode(value: &str) -> String {
    let mut escaped = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            escaped.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            write!(escaped, "%{byte:02X}").expect("string write");
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use super::*;
    use inferic_artifacts::{Artifact, IMAGE, PART_BYTES, REVISION, RUNTIME_PATH};

    #[test]
    fn lifecycle_upload_signs_the_checksum_headers() {
        let store = ArtifactStore::new(
            "test-bucket".into(),
            "eu-west2".into(),
            "storage.eu-west2.nebius.cloud".into(),
            "access-key".into(),
            "secret-key".into(),
        )
        .unwrap();
        let request = SignRequest {
            method: "PUT".into(),
            key: String::new(),
            query: BTreeMap::from([("lifecycle".into(), String::new())]),
        };
        let url = store
            .presign_with_headers(
                &request,
                60,
                &[
                    ("x-amz-sdk-checksum-algorithm", "SHA256"),
                    ("x-amz-checksum-sha256", "checksum"),
                ],
            )
            .unwrap();
        let url = reqwest::Url::parse(&url).unwrap();
        assert!(
            url.query_pairs()
                .any(|(key, value)| key == "X-Amz-SignedHeaders"
                    && value == "host;x-amz-checksum-sha256;x-amz-sdk-checksum-algorithm")
        );
        assert_eq!(url.path(), "/test-bucket");
    }

    #[test]
    fn checkpoint_expiry_preserves_existing_rules_and_is_idempotent() {
        let owner = uuid::Uuid::new_v4();
        let existing =
            "<LifecycleConfiguration><Rule><ID>existing</ID></Rule></LifecycleConfiguration>";
        let updated = add_checkpoint_expiry(existing.into(), owner)
            .unwrap()
            .unwrap();
        assert!(updated.contains("<Rule><ID>existing</ID></Rule>"));
        assert!(updated.contains(&format!("<Prefix>checkpoints/{owner}/</Prefix>")));
        assert!(add_checkpoint_expiry(updated, owner).unwrap().is_none());
    }

    #[test]
    fn download_urls_are_pinned_to_validated_release_objects() {
        let digest = "a".repeat(64);
        let artifact = |path: &str| Artifact {
            path: path.into(),
            sha256: digest.clone(),
            bytes: PART_BYTES + 1,
            range_sha256: Vec::new(),
        };
        let mut manifest = Manifest {
            release: RELEASE.into(),
            revision: REVISION.into(),
            image: IMAGE.into(),
            files: vec![
                artifact(RUNTIME_PATH),
                artifact("model/config.json"),
                artifact("model/model.safetensors"),
            ],
        };
        manifest.validate().unwrap();
        manifest.files[0].range_sha256 = vec![digest.clone()];
        assert!(manifest.validate().is_err());
        manifest.files[0].range_sha256.push(digest.clone());
        let store = ArtifactStore::new(
            "inferic-test".into(),
            "eu-north1".into(),
            "storage.eu-north1.example.test".into(),
            "access".into(),
            "secret".into(),
        )
        .unwrap();
        let urls = store.download_urls(&manifest).unwrap();
        assert_eq!(urls.len(), 2);
        assert!(!urls.contains_key(RUNTIME_PATH));

        manifest.files[1].range_sha256 = vec![digest.clone(), digest];
        assert!(store.download_urls(&manifest).is_ok());
        manifest.files[1].range_sha256.pop();
        assert!(store.download_urls(&manifest).is_err());
    }
    #[test]
    fn inference_urls_cannot_grant_write_access() {
        let store = ArtifactStore::new(
            "inferic-fixture".into(),
            "eu-west1".into(),
            "storage.eu-west1.nebius.cloud".into(),
            "test".into(),
            "secret".into(),
        )
        .unwrap();
        let good = format!("{}/{}/model/config.json", RELEASE, "a".repeat(64));
        let mut request = SignRequest {
            method: "GET".into(),
            key: good,
            query: Default::default(),
        };
        let url = store.sign(&request, false).unwrap();
        assert!(url.starts_with("https://storage.eu-west1.nebius.cloud/inferic-fixture/"));
        assert!(url.contains("X-Amz-Expires=900"));
        assert!(!url.contains("secret"));
        request.method = "PUT".into();
        assert!(store.sign(&request, false).is_err());
        assert!(store.sign(&request, true).is_ok());
        request.key = format!("{}/{}/../manifest.json", RELEASE, "a".repeat(64));
        assert!(store.sign(&request, true).is_err());
    }
}
