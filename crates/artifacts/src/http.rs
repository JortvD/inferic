use serde::Deserialize;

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
            "NoSuchLifecycleConfiguration" => Some("NoSuchLifecycleConfiguration"),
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
