use anyhow::{Result, ensure};
use hmac::{Hmac, Mac};
use inferic_artifacts::{Manifest, RELEASE, valid_digest, valid_path};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use time::OffsetDateTime;

#[derive(Serialize, Deserialize, Clone)]
pub struct Bucket {
    pub name: String,
    pub region: String,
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
