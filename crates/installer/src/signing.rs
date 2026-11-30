use anyhow::{Result, ensure};
use hmac::{Hmac, Mac};
use inferic_artifacts::{Manifest, RELEASE, SignRequest, valid_digest, valid_path};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use time::OffsetDateTime;

/// A private S3-compatible bucket and the gateway's credentials for it.
pub struct ArtifactStore {
    bucket: String,
    region: String,
    host: String,
    access_key: String,
    secret_key: zeroize::Zeroizing<String>,
    http: reqwest::Client,
}

impl ArtifactStore {
    pub(crate) fn new(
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
        })
    }

    pub fn bucket(&self) -> &str {
        &self.bucket
    }

    pub fn region(&self) -> &str {
        &self.region
    }

    pub fn download_urls(&self, manifest: &Manifest) -> Result<BTreeMap<String, String>> {
        manifest.validate()?;
        manifest
            .files
            .iter()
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
        let path = format!("/{}/{}", self.bucket, request.key);
        let mut query = request.query.clone();
        query.extend([
            ("X-Amz-Algorithm".into(), "AWS4-HMAC-SHA256".into()),
            (
                "X-Amz-Credential".into(),
                format!("{}/{scope}", self.access_key),
            ),
            ("X-Amz-Date".into(), timestamp.clone()),
            ("X-Amz-Expires".into(), "900".into()),
            ("X-Amz-SignedHeaders".into(), "host".into()),
        ]);
        let query = query
            .iter()
            .map(|(key, value)| format!("{}={}", encode(key), encode(value)))
            .collect::<Vec<_>>()
            .join("&");
        let canonical = format!(
            "{}\n{path}\n{query}\nhost:{host}\n\nhost\nUNSIGNED-PAYLOAD",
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
        assert_eq!(urls.len(), manifest.files.len());
        let runtime = reqwest::Url::parse(&urls[RUNTIME_PATH]).unwrap();
        assert_eq!(runtime.host_str(), Some("storage.eu-north1.example.test"));
        assert_eq!(
            runtime.path(),
            format!("/inferic-test/{RELEASE}/{digest}/{RUNTIME_PATH}")
        );

        manifest.files[1].range_sha256 = vec![digest.clone(), digest];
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
