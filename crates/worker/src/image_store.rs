use crate::docker::path;
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    fs,
    io::AsyncWriteExt,
    process::{Child, Command},
};

const RELEASE_URL: &str = "https://github.com/containerd/containerd/releases/download/v2.3.7/containerd-2.3.7-linux-amd64.tar.gz";
const RELEASE_BYTES: usize = 34_821_378;
const RELEASE_SHA256: &str = "09a1b669ac6d21e7e24c3c33a9805b48987ba5845e8d88f039c47013a0c0025c";
pub(crate) const UNPACKS: usize = 8;

pub(crate) async fn install(root: &Path) -> Result<PathBuf> {
    let directory = root.join("image-tools");
    fs::create_dir_all(&directory).await?;
    let archive = directory.join("containerd.tar.gz");
    let result = tokio::time::timeout(Duration::from_secs(20), async {
        let mut response = crate::client(true)?
            .get(RELEASE_URL)
            .send()
            .await?
            .error_for_status()?;
        let mut file = fs::File::create(&archive).await?;
        let mut hash = Sha256::new();
        let mut length = 0;
        while let Some(chunk) = response.chunk().await? {
            length += chunk.len();
            ensure!(
                length <= RELEASE_BYTES,
                "containerd release exceeded its pinned length"
            );
            hash.update(&chunk);
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        ensure!(
            length == RELEASE_BYTES && hex::encode(hash.finalize()) == RELEASE_SHA256,
            "containerd release did not match its pinned length and SHA-256"
        );
        let output = Command::new("tar")
            .kill_on_drop(true)
            .arg("-xzf")
            .arg(&archive)
            .arg("-C")
            .arg(&directory)
            .args(["bin/containerd", "bin/ctr", "bin/containerd-shim-runc-v2"])
            .output()
            .await?;
        ensure!(
            output.status.success(),
            "extract containerd tools: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(directory.join("bin"))
    })
    .await
    .context("timed out preparing containerd")
    .and_then(|result| result);
    let _ = fs::remove_file(archive).await;
    result.context("prepare pinned containerd tools")
}

pub(crate) struct ImageStore {
    pub socket: PathBuf,
    pub daemon: Child,
    bin: PathBuf,
}

impl ImageStore {
    pub async fn start(root: &Path, data: &Path, bin: &Path, downloads: usize) -> Result<Self> {
        let socket = root.join("containerd.sock");
        let config_file = root.join("containerd.toml");
        fs::write(&config_file, format!(r#"version = 3
disabled_plugins = ["io.containerd.cri.v1.images", "io.containerd.cri.v1.runtime", "io.containerd.grpc.v1.cri"]
[plugins."io.containerd.transfer.v1.local"]
  max_concurrent_downloads = {downloads}
  max_concurrent_unpacks = {UNPACKS}
  concurrent_layer_fetch_buffer = 4194304
"#)).await?;
        let log = fs::File::create(root.join("containerd-startup.log"))
            .await?
            .into_std()
            .await;
        // containerd resolves the shim executable on PATH independently of dockerd.
        let mut paths = vec![bin.to_owned()];
        if let Some(system_path) = std::env::var_os("PATH") {
            paths.extend(std::env::split_paths(&system_path));
        }
        let daemon = Command::new(bin.join("containerd"))
            .kill_on_drop(true)
            .env("PATH", std::env::join_paths(paths)?)
            .arg("--config")
            .arg(config_file)
            .arg("--address")
            .arg(&socket)
            .arg("--root")
            .arg(data.join("image-store"))
            .arg("--state")
            .arg(root.join("containerd-state"))
            .stderr(Stdio::from(log.try_clone()?))
            .stdout(Stdio::from(log))
            .spawn()
            .context("start worker containerd")?;
        Ok(Self {
            socket,
            daemon,
            bin: bin.to_owned(),
        })
    }

    pub fn command(&self) -> Result<Command> {
        let mut command = Command::new(self.bin.join("ctr"));
        command
            .kill_on_drop(true)
            .args(["--address", path(&self.socket)?, "--namespace", "moby"]);
        Ok(command)
    }
}
