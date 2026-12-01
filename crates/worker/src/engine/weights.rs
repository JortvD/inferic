use anyhow::{Context, Result, ensure};
use inferic_artifacts::{Artifact, valid_path};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};
use tokio::fs;

pub(super) const MOUNT: &str = "/inferic-weights";
pub(super) const DIRECTORY: &str = "weight-barrier";

pub(super) struct WeightGate(PathBuf);

impl WeightGate {
    pub(super) async fn reset(root: &Path) -> Result<Self> {
        let directory = root.join(DIRECTORY);
        fs::create_dir_all(&directory).await?;
        if let Err(error) = fs::remove_file(directory.join("ready")).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
        Ok(Self(directory))
    }

    #[cfg(test)]
    fn directory(&self) -> &Path {
        &self.0
    }

    pub(super) async fn publish(&self) -> Result<()> {
        fs::write(self.0.join("ready.partial"), []).await?;
        fs::rename(self.0.join("ready.partial"), self.0.join("ready")).await?;
        Ok(())
    }
}

pub(super) async fn check_index(
    root: &Path,
    metadata: &[&Artifact],
    shards: &[&Artifact],
) -> Result<()> {
    const INDEX: &str = "model/model.safetensors.index.json";
    if !metadata.iter().any(|entry| entry.path == INDEX) {
        return Ok(());
    }
    #[derive(Deserialize)]
    struct Index {
        weight_map: HashMap<String, String>,
    }

    let bytes = fs::read(root.join(INDEX))
        .await
        .context("read verified safetensors index")?;
    let index: Index =
        serde_json::from_slice(&bytes).context("decode verified safetensors index")?;
    let supplied: HashSet<_> = shards
        .iter()
        .filter_map(|entry| entry.path.strip_prefix("model/"))
        .collect();
    ensure!(
        !index.weight_map.is_empty(),
        "safetensors index has no weights"
    );
    for name in index.weight_map.values() {
        ensure!(
            valid_path(name) && supplied.contains(name.as_str()),
            "safetensors index references a shard missing from the release"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn weight_gate_clears_stale_markers_and_publishes_only_after_index_check() {
        let root = std::env::temp_dir().join(format!("inferic-weights-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(root.join("model")).await.unwrap();
        fs::write(
            root.join("model/model.safetensors.index.json"),
            r#"{"weight_map":{"tensor":"expected.safetensors"}}"#,
        )
        .await
        .unwrap();

        let artifact = |path: &str| Artifact {
            path: path.into(),
            sha256: "a".repeat(64),
            bytes: 1,
            range_sha256: vec![],
        };
        let index = artifact("model/model.safetensors.index.json");
        let shard = artifact("model/expected.safetensors");
        let gate = WeightGate::reset(&root).await.unwrap();
        let marker = gate.directory().join("ready");
        assert!(check_index(&root, &[&index], &[]).await.is_err());
        assert!(!marker.exists());
        check_index(&root, &[&index], &[&shard]).await.unwrap();
        gate.publish().await.unwrap();
        assert!(marker.is_file());
        assert!(!gate.directory().join("ready.partial").exists());
        WeightGate::reset(&root).await.unwrap();
        assert!(!marker.exists());
        fs::remove_dir_all(root).await.unwrap();
    }
}
