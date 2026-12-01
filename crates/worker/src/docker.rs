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
        let mut install = vec!["install", "-y"];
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
    if docker_output(["version", "--format", "{{.Server.Version}}"])
        .await
        .is_err()
    {
        tracing::info!("starting the system Docker daemon");
        let status = Command::new("systemctl")
            .kill_on_drop(true)
            .args(["start", "docker"])
            .status()
            .await?;
        ensure!(status.success(), "could not start Docker ({status})");
    }
    Ok(())
}

pub(crate) async fn docker_output<const N: usize>(args: [&str; N]) -> Result<String> {
    EngineDocker::system().output(args).await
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
    local: Option<LocalDocker>,
}

struct LocalDocker {
    in_ram: bool,
    data: std::path::PathBuf,
    socket: String,
    daemon: tokio::process::Child,
}

impl EngineDocker {
    pub fn system() -> Self {
        Self { local: None }
    }

    pub async fn isolated(root: &Path, ram_budget: Option<u64>) -> Result<Self> {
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
            "features": {"containerd-snapshotter": false},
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
        let spawned = Command::new("dockerd")
            .kill_on_drop(true)
            .args([
                "--host",
                &socket,
                "--storage-driver",
                "overlay2",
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
            .stderr(Stdio::from(stderr))
            .spawn();
        let daemon = match spawned {
            Ok(daemon) => daemon,
            Err(error) => {
                let bridge_removed = remove_bridge().await;
                if ram_budget.is_some() {
                    unmount(&data).await?;
                }
                bridge_removed?;
                return Err(error).context("start worker Docker daemon");
            }
        };
        let mut docker = Self {
            local: Some(LocalDocker {
                in_ram: ram_budget.is_some(),
                data,
                socket,
                daemon,
            }),
        };
        let ready = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if let Some(status) = docker.local.as_mut().unwrap().daemon.try_wait()? {
                    anyhow::bail!("worker Docker daemon exited with {status}");
                }
                if docker
                    .output(["info", "--format", "{{.Driver}}"])
                    .await
                    .is_ok_and(|driver| driver == "overlay2")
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
            docker.release().await?;
            let log = log_tail(root.join("docker-startup.log")).await;
            anyhow::bail!("{error:#} {log}");
        }
        Ok(docker)
    }

    pub async fn release(&mut self) -> Result<()> {
        use std::time::Duration;
        if let Some(mut ram) = self.local.take() {
            if let Some(pid) = ram.daemon.id()
                && ram.daemon.try_wait()?.is_none()
            {
                let _ = Command::new("kill")
                    .args(["-TERM", &pid.to_string()])
                    .status()
                    .await;
                if tokio::time::timeout(Duration::from_secs(8), ram.daemon.wait())
                    .await
                    .is_err()
                {
                    ram.daemon.kill().await?;
                }
            }
            let bridge_removed = remove_bridge().await;
            if ram.in_ram {
                crate::startup_storage::unmount(&ram.data).await?;
            }
            bridge_removed?;
        }
        Ok(())
    }

    pub fn in_ram(&self) -> bool {
        self.local.as_ref().is_some_and(|daemon| daemon.in_ram)
    }

    pub fn command(&self) -> Command {
        let mut command = Command::new("docker");
        command.kill_on_drop(true);
        if let Some(ram) = &self.local {
            command
                .env_remove("DOCKER_CONTEXT")
                .env("DOCKER_HOST", &ram.socket);
        }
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
