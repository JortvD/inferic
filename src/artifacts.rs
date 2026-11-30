use anyhow::{Result, ensure};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use time::OffsetDateTime;

pub const MODEL: &str = "Qwen/Qwen3.8-27B-FP8";
pub const REVISION: &str = "c3a462cc3d38cf351f3b26cbd763469eeb74ef81";
pub const IMAGE: &str = "vllm/vllm-openai:v0.34.0@sha256:20fdb089454afbb324efa4110a2c025ff7b27cc1a086e07aa580b18df8ad1ce1";
pub const RELEASE: &str = "qwen38-27b-fp8-v1";
pub const RUNTIME_PATH: &str = "runtime.tar";
pub const PART_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Serialize, Deserialize, Clone)]
pub struct Bucket {
    pub name: String,
    pub region: String,
}

#[derive(Serialize, Deserialize)]
pub struct Manifest {
    pub release: String,
    pub revision: String,
    pub image: String,
    pub files: Vec<Artifact>,
}

#[derive(Serialize, Deserialize)]
pub struct Artifact {
    pub path: String,
    pub sha256: String,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub range_sha256: Vec<String>,
}

impl Artifact {
    pub fn key(&self) -> String {
        format!("{}/{}", self.sha256, self.path)
    }
}

impl Manifest {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.release == RELEASE && self.revision == REVISION && self.image == IMAGE,
            "artifact release mismatch"
        );
        let mut files = std::collections::HashSet::new();
        for file in &self.files {
            ensure!(
                valid_path(&file.path)
                    && files.insert(file.path.as_str())
                    && file.bytes > 0
                    && valid_digest(&file.sha256),
                "invalid artifact entry"
            );
            ensure!(
                file.range_sha256.is_empty()
                    || (file.path == RUNTIME_PATH
                        && file.range_sha256.len() as u64 == file.bytes.div_ceil(PART_BYTES)
                        && file.range_sha256.iter().all(|digest| valid_digest(digest))),
                "invalid runtime range digests"
            );
        }
        ensure!(
            files.contains(RUNTIME_PATH)
                && files.contains("model/config.json")
                && files.iter().any(|name| name.ends_with(".safetensors")),
            "incomplete artifact release"
        );
        Ok(())
    }
}

pub fn download_urls(
    bucket: &Bucket,
    access: &str,
    secret: &str,
    manifest: &Manifest,
) -> Result<BTreeMap<String, String>> {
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
            let url = sign(bucket, access, secret, &request, false)?;
            Ok((file.path.clone(), url))
        })
        .collect()
}

pub fn cached_manifest(store: &crate::store::Store) -> Result<Option<Value>> {
    Ok(store.get::<Value>("manifest")?.filter(|value| {
        serde_json::from_value::<Manifest>(value.clone())
            .is_ok_and(|manifest| manifest.validate().is_ok())
    }))
}

fn valid_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub(crate) fn valid_path(text: &str) -> bool {
    text.len() <= 350
        && text.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignRequest {
    pub method: String,
    pub key: String,
    #[serde(default)]
    pub query: BTreeMap<String, String>,
}

pub fn sign(
    bucket: &Bucket,
    access: &str,
    secret: &str,
    request: &SignRequest,
    staging: bool,
) -> Result<String> {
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
    let scope = format!("{date}/{}/s3/aws4_request", bucket.region);
    let host = format!("storage.{}.nebius.cloud", bucket.region);
    let path = format!("/{}/{}", bucket.name, request.key);
    let mut query = request.query.clone();
    query.extend([
        ("X-Amz-Algorithm".into(), "AWS4-HMAC-SHA256".into()),
        ("X-Amz-Credential".into(), format!("{access}/{scope}")),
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
    let date_key = mac(format!("AWS4{secret}").as_bytes(), &date);
    let region_key = mac(&date_key, &bucket.region);
    let service_key = mac(&region_key, "s3");
    let signing_key = mac(&service_key, "aws4_request");
    Ok(format!(
        "https://{host}{path}?{query}&X-Amz-Signature={}",
        hex::encode(mac(&signing_key, &payload))
    ))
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
        let bucket = Bucket {
            name: "inferic-test".into(),
            region: "eu-north1".into(),
        };
        let urls = download_urls(&bucket, "access", "secret", &manifest).unwrap();
        assert_eq!(urls.len(), manifest.files.len());
        let runtime = reqwest::Url::parse(&urls[RUNTIME_PATH]).unwrap();
        assert_eq!(runtime.host_str(), Some("storage.eu-north1.nebius.cloud"));
        assert_eq!(
            runtime.path(),
            format!("/inferic-test/{RELEASE}/{digest}/{RUNTIME_PATH}")
        );

        manifest.files[1].range_sha256 = vec![digest.clone(), digest];
        assert!(download_urls(&bucket, "access", "secret", &manifest).is_err());
    }
}

#[derive(Debug, thiserror::Error)]
#[error("Object Storage returned HTTP {status}{details}")]
pub struct StorageError {
    pub status: reqwest::StatusCode,
    pub code: Option<&'static str>,
    details: String,
}

impl StorageError {
    pub async fn from_response(mut response: reqwest::Response) -> Self {
        let status = response.status();
        let request_id = response
            .headers()
            .get("x-amz-request-id")
            .and_then(|value| value.to_str().ok())
            .and_then(storage_request_id)
            .map(str::to_owned);
        let mut body = Vec::new();
        while body.len() < 8192 {
            let Ok(Some(chunk)) = response.chunk().await else {
                break;
            };
            body.extend_from_slice(&chunk[..chunk.len().min(8192 - body.len())]);
        }
        Self::from_xml(status, &body, request_id.as_deref())
    }

    pub fn from_xml(status: reqwest::StatusCode, body: &[u8], request_id: Option<&str>) -> Self {
        #[derive(Deserialize)]
        #[serde(rename_all = "PascalCase")]
        struct ResponseError {
            code: String,
            request_id: Option<String>,
        }

        let parsed: Option<ResponseError> = std::str::from_utf8(body)
            .ok()
            .and_then(|text| quick_xml::de::from_str(text).ok());
        let code = parsed.as_ref().and_then(|error| match error.code.as_str() {
            "AccessDenied" => Some("AccessDenied"),
            "InvalidAccessKeyId" => Some("InvalidAccessKeyId"),
            "SignatureDoesNotMatch" => Some("SignatureDoesNotMatch"),
            "ExpiredToken" => Some("ExpiredToken"),
            "RequestTimeTooSkewed" => Some("RequestTimeTooSkewed"),
            "NoSuchBucket" => Some("NoSuchBucket"),
            "NoSuchKey" => Some("NoSuchKey"),
            "NoSuchUpload" => Some("NoSuchUpload"),
            "InvalidPart" => Some("InvalidPart"),
            "EntityTooSmall" => Some("EntityTooSmall"),
            "SlowDown" => Some("SlowDown"),
            "InvalidRequest" => Some("InvalidRequest"),
            "AuthorizationHeaderMalformed" => Some("AuthorizationHeaderMalformed"),
            _ => None,
        });
        let hint = match code {
            Some("AccessDenied") => {
                "check the Object Storage key’s access to the bucket in the selected project"
            }
            Some("InvalidAccessKeyId" | "ExpiredToken") => {
                "check that the Object Storage access key is active"
            }
            Some("SignatureDoesNotMatch") => {
                "check that the Object Storage access key ID and secret are a matching pair"
            }
            Some("RequestTimeTooSkewed") => "check the gateway clock",
            Some("NoSuchBucket") => "the bucket is unavailable in the configured storage region",
            Some("AuthorizationHeaderMalformed") => "check the configured Object Storage region",
            _ if status == reqwest::StatusCode::FORBIDDEN => {
                "check the Object Storage access key and bucket permissions"
            }
            _ => "",
        };
        let mut details = String::new();
        if let Some(code) = code {
            details.push_str(&format!(" · {code}"));
        }
        if !hint.is_empty() {
            details.push_str(&format!(" · {hint}"));
        }
        if let Some(id) = request_id.and_then(storage_request_id).or_else(|| {
            parsed
                .as_ref()?
                .request_id
                .as_deref()
                .and_then(storage_request_id)
        }) {
            details.push_str(&format!(" · request {id}"));
        }
        Self {
            status,
            code,
            details,
        }
    }
}

fn storage_request_id(id: &str) -> Option<&str> {
    (!id.is_empty()
        && id.len() <= 100
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
    .then_some(id)
}

#[cfg(test)]
mod storage_error_tests {
    use super::*;
    use reqwest::StatusCode;

    #[test]
    fn s3_errors_report_safe_codes_and_ids_without_echoing_xml_messages() {
        let error = StorageError::from_xml(
            StatusCode::FORBIDDEN,
            br#"<Error><Code>SignatureDoesNotMatch</Code><Message>secret example</Message><RequestId>request-fixture</RequestId></Error>"#,
            None,
        );
        let text = error.to_string();
        assert!(text.contains("SignatureDoesNotMatch"));
        assert!(text.contains("matching pair"));
        assert!(text.contains("request-fixture"));
        assert!(!text.contains("secret example"));
    }

    #[test]
    fn distinguishes_missing_bucket_from_missing_manifest() {
        let error = |body| StorageError::from_xml(StatusCode::NOT_FOUND, body, None);
        assert_eq!(
            error(b"<Error><Code>NoSuchKey</Code></Error>").code,
            Some("NoSuchKey")
        );
        assert!(
            error(b"<Error><Code>NoSuchBucket</Code></Error>")
                .to_string()
                .contains("bucket is unavailable")
        );
    }
}
