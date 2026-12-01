use crate::docker::{EngineDocker, path};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{path::Path, time::Duration};

pub const VERSION: &str = "0.3.5";
const NAME: &str = "fastokens-0.3.5-cp39-abi3-manylinux_2_17_x86_64.manylinux2014_x86_64.whl";
const HASH: &str = "e1cd218c61dacc3f30228c67a4d26d498076b6e9a5b30d89a09109ca06f1480a";
const WHEEL: &[u8] = include_bytes!(
    "../../vendor/fastokens-0.3.5-cp39-abi3-manylinux_2_17_x86_64.manylinux2014_x86_64.whl"
);

pub async fn prepare(docker: &EngineDocker, root: &Path, image: &str) -> Result<Value> {
    ensure!(
        hex::encode(Sha256::digest(WHEEL)) == HASH,
        "fastokens wheel checksum mismatch"
    );
    let extension = root.join("fastokens");
    tokio::fs::create_dir_all(&extension).await?;
    tokio::fs::write(root.join(NAME), WHEEL).await?;
    tokio::fs::write(
        root.join("fastokens_check.py"),
        include_str!("../../fastokens_check.py"),
    )
    .await?;
    let wheel = format!("{}:/wheel.whl:ro", path(&root.join(NAME))?);
    let script = format!("{}:/check.py:ro", path(&root.join("fastokens_check.py"))?);
    let extension = format!("{}:/extension", path(&extension)?);
    let model = format!("{}:/model:ro", path(&root.join("model"))?);
    let output = tokio::time::timeout(
        Duration::from_secs(90),
        docker.output([
            "run",
            "--rm",
            "--pull=never",
            "--network=none",
            "--entrypoint",
            "python3",
            "-v",
            &wheel,
            "-v",
            &script,
            "-v",
            &extension,
            "-v",
            &model,
            image,
            "/check.py",
            "/wheel.whl",
        ]),
    )
    .await
    .context("tokenizer parity probe timed out")??;
    let evidence: Value = serde_json::from_str(
        output
            .lines()
            .find_map(|line| line.strip_prefix("INFERIC_FASTOKENS "))
            .context("tokenizer parity probe did not return evidence")?,
    )?;
    Ok(evidence)
}

pub fn passed(evidence: &Value) -> bool {
    evidence["version"] == VERSION
        && evidence["active"] == true
        && [
            "text",
            "code_whitespace",
            "unicode",
            "tool_arguments",
            "multimodal",
        ]
        .iter()
        .all(|case| evidence["parity"][case] == true)
}
