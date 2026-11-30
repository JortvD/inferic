use anyhow::{Context, Result, ensure};
use inferic_protocol::WorkerMode;
use std::path::Path;
use tokio::process::Command;

pub(crate) const IMAGE_TAG: &str = "inferic-vllm:0.34.0";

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

pub(crate) async fn ensure_docker(mode: WorkerMode) -> Result<()> {
    let mut packages = Vec::new();
    if package_missing("docker").await? {
        packages.push("docker.io");
    }
    if mode == WorkerMode::Stage && package_missing("patch").await? {
        packages.push("patch");
    }
    if !packages.is_empty() {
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
        let status = Command::new("systemctl")
            .kill_on_drop(true)
            .args(["start", "docker"])
            .status()
            .await?;
        ensure!(status.success(), "could not start Docker ({status})");
    }
    Ok(())
}

pub(crate) async fn docker<const N: usize>(args: [&str; N]) -> Result<()> {
    let status = Command::new("docker")
        .kill_on_drop(true)
        .args(args)
        .status()
        .await?;
    ensure!(status.success(), "docker {} failed ({status})", args[0]);
    Ok(())
}

pub(crate) async fn docker_output<const N: usize>(args: [&str; N]) -> Result<String> {
    let output = Command::new("docker")
        .kill_on_drop(true)
        .args(args)
        .output()
        .await?;
    ensure!(
        output.status.success(),
        "docker {} failed ({})",
        args[0],
        output.status
    );
    Ok(String::from_utf8(output.stdout)?.trim().into())
}

pub(crate) fn path(path: &Path) -> Result<&str> {
    path.to_str().context("worker path is not UTF-8")
}
