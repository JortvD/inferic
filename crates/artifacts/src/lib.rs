//! Artifact release metadata and the worker's signing request format.

#[cfg(feature = "http")]
mod http;
#[cfg(feature = "http")]
pub use http::StorageError;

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

pub const MODEL: &str = "Qwen/Qwen4-35B-A3B-FP8";
pub const REVISION: &str = "4d35041fcd017a5608bd83bb65388757919d029c";
pub const IMAGE: &str = "docker.io/vllm/vllm-openai@sha256:5db74326d369be645e368454e81e0fd46e5bc0b383996254838bd776ebcd88ae";
pub const RELEASE: &str = "qwen4-35b-a3b-fp8-v1";
pub const RUNTIME_PATH: &str = "runtime.tar"; // Legacy manifest entry.
pub const IMAGE_DOWNLOAD_BYTES: u64 = 9_696_070_205;
pub const MAX_CONTEXT_WINDOW: u32 = 262_144;
pub const PART_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub release: String,
    pub revision: String,
    pub image: String,
    pub files: Vec<Artifact>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    /// LFS SHA-256 values come from the pinned Hub revision. The remaining
    /// files were checked against their Git blob IDs before hashing.
    pub fn hugging_face() -> Result<Self> {
        let manifest: Self = serde_json::from_str(include_str!("../qwen4-fp8-hub.json"))?;
        manifest.validate()?;
        Ok(manifest)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.release == RELEASE && self.revision == REVISION && self.image == IMAGE,
            "artifact release mismatch"
        );
        let mut files = std::collections::HashSet::new();
        for file in &self.files {
            ensure!(
                valid_path(&file.path)
                    && (file.path.starts_with("model/") || file.path == RUNTIME_PATH)
                    && files.insert(file.path.as_str())
                    && file.bytes > 0
                    && valid_digest(&file.sha256),
                "invalid artifact entry"
            );
            ensure!(
                file.range_sha256.is_empty()
                    || (file.range_sha256.len() as u64 == file.bytes.div_ceil(PART_BYTES)
                        && file.range_sha256.iter().all(|digest| valid_digest(digest))),
                "invalid artifact range digests"
            );
        }
        ensure!(
            files.contains("model/config.json")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_hub_snapshot_contains_both_tokenizers_and_model_weights() {
        let manifest = Manifest::hugging_face().unwrap();
        assert_eq!(manifest.revision, REVISION);
        for required in [
            "model/tokenizer-compat/chat_template.jinja",
            "model/tokenizer-compat/tokenizer.json",
            "model/tokenization_qwen4.py",
            "model/tiktoken.model",
            "model/preprocessor_config.json",
            "model/model.safetensors.index.json",
        ] {
            assert!(manifest.files.iter().any(|file| file.path == required));
        }
        assert_eq!(
            manifest
                .files
                .iter()
                .filter(|file| file.path.ends_with(".safetensors"))
                .count(),
            33
        );
        assert!(
            manifest
                .files
                .iter()
                .all(|file| !file.path.starts_with("runtime"))
        );
    }

    #[test]
    fn staged_model_manifests_require_the_pinned_runtime() {
        let mut manifest = Manifest {
            release: RELEASE.into(),
            revision: REVISION.into(),
            image: IMAGE.into(),
            files: ["model/config.json", "model/model.safetensors"]
                .into_iter()
                .map(|path| Artifact {
                    path: path.into(),
                    sha256: "a".repeat(64),
                    bytes: 1,
                    range_sha256: Vec::new(),
                })
                .collect(),
        };
        manifest.validate().unwrap();
        manifest.image = "vllm/vllm-openai:latest".into();
        assert!(manifest.validate().is_err());
    }
}
