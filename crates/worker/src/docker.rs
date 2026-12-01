use crate::image_store::ImageStore;
use anyhow::{Context, Result, ensure};
use std::path::Path;
use tokio::process::Command;

async fn package_missing(command: &str) -> Result<bool> {
    match Command::new(command).arg("--version").output().await {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error).with_context(|| format!("run {command} --version")),
        Ok(output) => {
            ensure!(
                output.status.success(),
                "{command} --version exited with {}",
                output.status
            );
            Ok(false)
        }
    }
}

pub(crate) async fn ensure_docker() -> Result<()> {
    let mut packages = Vec::new();
    if package_missing("docker").await? {
        packages.push("docker.io");
    }
    if package_missing("patch").await? {
        packages.push("patch");
    }
    if !packages.is_empty() {
        tracing::info!(?packages, "installing worker runtime packages");
        let mut install = vec!["install", "-y", "--no-install-recommends"];
        install.extend_from_slice(&packages);
        for args in [&["update", "-qq"][..], install.as_slice()] {
            let status = Command::new("apt-get")
                .kill_on_drop(true)
                .env("DEBIAN_FRONTEND", "noninteractive")
                .args(["-o", "DPkg::Lock::Timeout=60"])
                .args(args)
                .status()
                .await
                .context("run apt-get")?;
            ensure!(
                status.success(),
                "apt-get {} failed with {status} while preparing {}",
                args[0],
                packages.join(", ")
            );
        }
    }
    Ok(())
}

pub(crate) fn path(path: &Path) -> Result<&str> {
    path.to_str().context("worker path is not UTF-8")
}

const RAM_BRIDGE: &str = "inferic-ram0";

async fn bridge<const N: usize>(args: [&str; N]) -> Result<()> {
    let output = Command::new("ip")
        .kill_on_drop(true)
        .args(args)
        .output()
        .await
        .context("configure the private Docker bridge")?;
    ensure!(
        output.status.success(),
        "private Docker bridge: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

async fn remove_bridge() -> Result<()> {
    bridge(["link", "delete", "dev", RAM_BRIDGE]).await
}

/// A worker-local Docker daemon for an executable tmpfs layer store.
pub(crate) struct EngineDocker {
    in_ram: bool,
    data: std::path::PathBuf,
    socket: String,
    daemon: tokio::process::Child,
    image_store: Option<ImageStore>,
}

impl EngineDocker {
    pub async fn isolated(
        root: &Path,
        ram_budget: Option<u64>,
        tools: Option<&Path>,
    ) -> Result<Self> {
        use crate::startup_storage::{mount_tmpfs, unmount};
        use serde_json::{Value, json};
        use std::{process::Stdio, time::Duration};
        use tokio::fs;

        let data = root.join("docker-data");
        let exec = root.join("docker-exec");
        let socket = format!("unix://{}/docker.sock", path(root)?);
        let config_file = root.join("docker.json");
        let downloads = std::thread::available_parallelism().map_or(3, |cores| cores.get().min(16));
        let mut config = json!({
            "features": {"containerd-snapshotter": tools.is_some()},
            "max-concurrent-downloads": downloads,
        });
        tracing::info!(
            downloads,
            in_ram = ram_budget.is_some(),
            "configured Docker layer downloads"
        );
        // Preserve the GPU runtime registration without inheriting the host daemon's
        // sockets, data roots or networking.
        match fs::read("/etc/docker/daemon.json").await {
            Ok(bytes) => {
                let host_config: Value =
                    serde_json::from_slice(&bytes).context("read Docker runtime configuration")?;
                for key in ["runtimes", "default-runtime"] {
                    if let Some(value) = host_config.get(key) {
                        config[key] = value.clone();
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("read host Docker configuration"),
        }
        fs::write(&config_file, serde_json::to_vec(&config)?).await?;
        let log = fs::File::create(root.join("docker-startup.log"))
            .await?
            .into_std()
            .await;
        let stderr = log.try_clone()?;
        if let Some(size) = ram_budget {
            mount_tmpfs(&data, size, true).await?;
        } else {
            fs::create_dir_all(&data).await?;
        }
        // Docker's `--bridge=none` can delete the system daemon's docker0.
        if let Err(error) = bridge(["link", "add", "name", RAM_BRIDGE, "type", "bridge"]).await {
            if ram_budget.is_some() {
                unmount(&data).await?;
            }
            return Err(error);
        }
        let mut command = Command::new("dockerd");
        command
            .kill_on_drop(true)
            .args([
                "--host",
                &socket,
                "--bridge",
                RAM_BRIDGE,
                "--default-address-pool",
                "base=192.0.2.0/29,size=29",
                "--iptables=false",
                "--ip6tables=false",
                "--ip-forward=false",
                "--ip-masq=false",
                "--config-file",
            ])
            .arg(config_file)
            .arg("--data-root")
            .arg(&data)
            .arg("--exec-root")
            .arg(&exec)
            .arg("--pidfile")
            .arg(root.join("dockerd.pid"))
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(stderr));
        let launch = async {
            let image_store = if let Some(bin) = tools {
                let store = ImageStore::start(root, &data, bin, downloads).await?;
                command.arg("--containerd").arg(&store.socket);
                Some(store)
            } else {
                command.args(["--storage-driver", "overlay2"]);
                None
            };
            let daemon = command.spawn().context("start worker Docker daemon")?;
            Ok::<_, anyhow::Error>((daemon, image_store))
        };
        let (daemon, image_store) = match launch.await {
            Ok(processes) => processes,
            Err(error) => {
                let bridge_removed = remove_bridge().await;
                if ram_budget.is_some() {
                    unmount(&data).await?;
                }
                bridge_removed?;
                return Err(error);
            }
        };
        let mut docker = Self {
            in_ram: ram_budget.is_some(),
            data,
            socket,
            daemon,
            image_store,
        };
        let expected_driver = if tools.is_some() {
            "overlayfs"
        } else {
            "overlay2"
        };
        let ready = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if let Some(status) = docker.daemon.try_wait()? {
                    anyhow::bail!("worker Docker daemon exited with {status}");
                }
                if docker
                    .output(["info", "--format", "{{.Driver}}"])
                    .await
                    .is_ok_and(|driver| driver == expected_driver)
                {
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
        })
        .await
        .context("worker Docker daemon did not become ready")
        .and_then(|result| result);
        if let Err(error) = ready {
            let cleanup = docker.release().await;
            let log = log_tail(root.join("docker-startup.log")).await;
            let store_log = if tools.is_some() {
                log_tail(root.join("containerd-startup.log")).await
            } else {
                String::new()
            };
            anyhow::bail!("{error:#} {log} {store_log} {cleanup:?}");
        }
        Ok(docker)
    }

    pub async fn release(mut self) -> Result<()> {
        let docker = stop(&mut self.daemon).await;
        let store = match self.image_store.as_mut() {
            Some(store) => stop(&mut store.daemon).await,
            None => Ok(()),
        };
        let bridge = remove_bridge().await;
        if self.in_ram {
            crate::startup_storage::unmount(&self.data).await?;
        }
        docker?;
        store?;
        bridge?;
        Ok(())
    }

    pub fn in_ram(&self) -> bool {
        self.in_ram
    }

    pub fn image_store(&self) -> Option<&ImageStore> {
        self.image_store.as_ref()
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new("docker");
        command
            .kill_on_drop(true)
            .env_remove("DOCKER_CONTEXT")
            .env("DOCKER_HOST", &self.socket);
        command
    }

    pub async fn logs(&self, container: &str) -> Option<String> {
        let output = self
            .log_output(
                container,
                &["--tail", "24"],
                std::time::Duration::from_secs(3),
            )
            .await?;
        let mut bytes = output.stdout;
        bytes.extend(output.stderr);
        Some(
            String::from_utf8_lossy(&bytes[bytes.len().saturating_sub(4096)..])
                .trim()
                .to_owned(),
        )
    }

    pub async fn startup_logs(&self, container: &str) -> Option<String> {
        let log = self
            .log_output(
                container,
                &["--timestamps", "--tail", "200"],
                std::time::Duration::from_secs(1),
            )
            .await?;
        let mut text = String::from_utf8_lossy(&log.stdout).into_owned();
        text.push('\n');
        text.push_str(&String::from_utf8_lossy(&log.stderr));
        Some(text)
    }

    async fn log_output(
        &self,
        container: &str,
        options: &[&str],
        timeout: std::time::Duration,
    ) -> Option<std::process::Output> {
        let output = tokio::time::timeout(
            timeout,
            self.command()
                .arg("logs")
                .args(options)
                .arg(container)
                .output(),
        )
        .await
        .ok()?
        .ok()?;
        output.status.success().then_some(output)
    }

    pub async fn output<'a>(&self, args: impl AsRef<[&'a str]>) -> Result<String> {
        command_output(self.command(), args.as_ref()).await
    }
}

async fn stop(child: &mut tokio::process::Child) -> Result<()> {
    use std::time::Duration;
    if let Some(pid) = child.id()
        && child.try_wait()?.is_none()
    {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status()
            .await;
        if tokio::time::timeout(Duration::from_secs(8), child.wait())
            .await
            .is_err()
        {
            child.kill().await?;
        }
    }
    Ok(())
}

async fn log_tail(path: std::path::PathBuf) -> String {
    use std::io::SeekFrom;
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let result = async {
        let mut file = tokio::fs::File::open(path).await?;
        let start = file.metadata().await?.len().saturating_sub(4096);
        file.seek(SeekFrom::Start(start)).await?;
        let mut bytes = Vec::new();
        file.take(4096).read_to_end(&mut bytes).await?;
        Ok::<_, std::io::Error>(String::from_utf8_lossy(&bytes).trim().to_owned())
    }
    .await;
    result.unwrap_or_default()
}

async fn command_output(mut command: Command, args: &[&str]) -> Result<String> {
    let output = command
        .args(args)
        .output()
        .await
        .with_context(|| format!("run docker {}", args[0]))?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    let tail: String = stderr
        .chars()
        .rev()
        .take(2048)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    ensure!(
        output.status.success(),
        "docker {} failed ({}): {}",
        args[0],
        output.status,
        tail.trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
