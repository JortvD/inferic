use anyhow::Result;
use inferic_artifacts::{IMAGE, MODEL, RELEASE, REVISION};
use inferic_protocol::{
    BootstrapObject, HandoffSettings, WORKER_CONFIG_PATH, WorkerCapacity, WorkerConfig, WorkerMode,
};
use uuid::Uuid;

pub struct Bootstrap {
    pub(crate) binary: BootstrapObject,
    pub(crate) artifacts: BootstrapObject,
}

#[expect(
    clippy::too_many_arguments,
    reason = "The bootstrap captures the worker's launch settings."
)]
pub fn user_data(
    origin: &str,
    id: Uuid,
    token: &str,
    mode: WorkerMode,
    capacity: WorkerCapacity,
    automatic_capacity: bool,
    context: u32,
    handoff: HandoffSettings,
    early: Option<Bootstrap>,
) -> Result<String> {
    let (binary, artifacts) = match early {
        Some(early) => (Some(early.binary), Some(early.artifacts)),
        None => (None, None),
    };
    let config = WorkerConfig {
        origin: origin.into(),
        id,
        token: token.into(),
        mode,
        release: RELEASE.into(),
        image: IMAGE.into(),
        model: MODEL.into(),
        revision: REVISION.into(),
        context,
        capacity,
        automatic_capacity,
        handoff,
        bootstrap: artifacts,
    };
    let stop_timeout = HandoffSettings::SERVICE_TIMEOUT_SECONDS;
    let header = shell_quote(&format!("Authorization: Bearer {token}"));
    let binary_url = shell_quote(&format!("{origin}/worker/{id}/files/inferic"));
    let fallback = format!(
        "curl -fsS --compressed --retry 5 --retry-all-errors -H {header} {binary_url} -o /opt/inferic/inferic.partial"
    );
    let fetch_binary = if let Some(binary) = binary {
        let url = shell_quote(&binary.url);
        let checksum = shell_quote(&format!("{}  /opt/inferic/inferic.partial", binary.sha256));
        format!(
            "if ! (curl -fs --max-time 20 {url} -o /opt/inferic/inferic.partial && printf '%s\\n' {checksum} | sha256sum --check --status); then\n  printf '%s\\n' 'Object Storage worker bootstrap unavailable, using the gateway'\n  {fallback}\n  printf '%s\\n' {checksum} | sha256sum --check --status\nfi",
        )
    } else {
        fallback
    };
    let bootstrap = format!(
        r#"#!/bin/bash
set -eu
umask 077
install -d /opt/inferic
{fetch_binary}
mv /opt/inferic/inferic.partial /opt/inferic/inferic
chmod 700 /opt/inferic/inferic
cat > {WORKER_CONFIG_PATH} <<'INFERIC_CONFIG'
{}
INFERIC_CONFIG
cat > /opt/inferic/worker-stopped <<'INFERIC_STOP'
#!/bin/sh
summary="Inferic worker exited (result=${{SERVICE_RESULT:-unknown}}, exit_code=${{EXIT_CODE:-unknown}}, exit_status=${{EXIT_STATUS:-unknown}}); requesting guest poweroff"
printf '%s\n' "$summary"
printf '%s\n' "$summary" > /dev/console || :
if [ "${{SERVICE_RESULT:-unknown}}" != success ]; then
  /opt/inferic/inferic report-exit "${{SERVICE_RESULT:-unknown}}" "${{EXIT_CODE:-unknown}}" "${{EXIT_STATUS:-unknown}}" || :
fi
exec /usr/bin/systemctl --no-block poweroff
INFERIC_STOP
chmod 700 /opt/inferic/worker-stopped
cat > /etc/systemd/system/inferic-worker.service <<'INFERIC_SERVICE'
[Unit]
Description=Inferic inference or staging worker
After=network.target network-online.target
Wants=network-online.target

[Service]
Type=exec
ExecStart=/opt/inferic/inferic
ExecStopPost=/opt/inferic/worker-stopped
KillMode=mixed
TimeoutStopSec={stop_timeout}
INFERIC_SERVICE
systemctl daemon-reload
systemctl start --no-block inferic-worker.service
"#,
        serde_json::to_string(&config)?
    );
    Ok(format!(
        "#cloud-config\nwrite_files:\n  - path: /opt/inferic/bootstrap.sh\n    owner: root:root\n    permissions: '0700'\n    content: {}\nruncmd:\n  - [/opt/inferic/bootstrap.sh]\n",
        serde_json::Value::String(bootstrap)
    ))
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use inferic_artifacts::MAX_CONTEXT_WINDOW;

    #[test]
    fn user_data_runs_a_root_only_bootstrap_from_cloud_config() {
        let user_data = user_data(
            "https://inferic.example.test",
            Uuid::nil(),
            "test-token",
            WorkerMode::Stage,
            WorkerCapacity::default(),
            false,
            MAX_CONTEXT_WINDOW,
            HandoffSettings::default(),
            None,
        )
        .unwrap();
        assert!(user_data.starts_with("#cloud-config\n"));
        assert!(user_data.contains("permissions: '0700'"));
        assert!(user_data.contains("runcmd:\n  - [/opt/inferic/bootstrap.sh]"));
        let script: String = serde_json::from_str(
            user_data
                .lines()
                .find_map(|line| line.strip_prefix("    content: "))
                .unwrap(),
        )
        .unwrap();
        assert!(script.starts_with("#!/bin/bash\n"));
        assert!(script.contains("/opt/inferic/inferic"));
        assert!(script.contains("Authorization: Bearer test-token"));
        let config = script.split_once("<<'INFERIC_CONFIG'\n").unwrap().1;
        let config = config.split_once("\nINFERIC_CONFIG").unwrap().0;
        let decoded: WorkerConfig = serde_json::from_str(config).unwrap();
        assert!(decoded.mode == WorkerMode::Stage);
        assert_eq!(decoded.context, MAX_CONTEXT_WINDOW);
        assert_eq!(decoded.handoff, HandoffSettings::default());
        assert!(script.contains("TimeoutStopSec=59"));
        let mut legacy: serde_json::Value = serde_json::from_str(config).unwrap();
        legacy.as_object_mut().unwrap().remove("handoff");
        let legacy: WorkerConfig = serde_json::from_value(legacy).unwrap();
        assert_eq!(legacy.handoff, HandoffSettings::default());
        assert_eq!(decoded.release, RELEASE);
    }
}
