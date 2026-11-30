use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SignRequest {
    pub method: String,
    pub key: String,
    #[serde(default)]
    pub query: BTreeMap<String, String>,
}

pub const MODEL: &str = "Qwen/Qwen3.8-27B-FP8";
pub const REVISION: &str = "c3a462cc3d38cf351f3b26cbd763469eeb74ef81";
pub const IMAGE: &str = "vllm/vllm-openai:v0.34.0@sha256:20fdb089454afbb324efa4110a2c025ff7b27cc1a086e07aa580b18df8ad1ce1";
pub const RELEASE: &str = "qwen38-27b-fp8-v1";
pub const RUNTIME_PATH: &str = "runtime.tar";
pub const PART_BYTES: u64 = 32 * 1024 * 1024;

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

pub fn valid_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

pub fn valid_path(text: &str) -> bool {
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
