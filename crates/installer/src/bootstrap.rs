use anyhow::Result;
use inferic_artifacts::{CONTEXT_LIMIT, IMAGE, MODEL, RELEASE, REVISION};
use inferic_protocol::{WORKER_CONFIG_PATH, WorkerConfig, WorkerMode};
use uuid::Uuid;

pub fn user_data(origin: &str, id: Uuid, token: &str, mode: WorkerMode) -> Result<String> {
    let config = WorkerConfig {
        origin: origin.into(),
        id,
        token: token.into(),
        mode,
        release: RELEASE.into(),
        image: IMAGE.into(),
        model: MODEL.into(),
        revision: REVISION.into(),
        context: CONTEXT_LIMIT,
    };
    let header = shell_quote(&format!("Authorization: Bearer {token}"));
    let binary_url = shell_quote(&format!("{origin}/worker/{id}/files/inferic"));
    let bootstrap = format!(
        r#"#!/bin/bash
set -eu
umask 077
install -d /opt/inferic
curl -fsS --compressed --retry 5 --retry-all-errors -H {header} \
  {binary_url} -o /opt/inferic/inferic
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
After=network.target network-online.target docker.service
Wants=network-online.target

[Service]
Type=exec
ExecStart=/opt/inferic/inferic
ExecStopPost=/opt/inferic/worker-stopped
KillMode=mixed
TimeoutStopSec=55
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

    #[test]
    fn user_data_runs_a_root_only_bootstrap_from_cloud_config() {
        let user_data = user_data(
            "https://inferic.example.test",
            Uuid::nil(),
            "test-token",
            WorkerMode::Stage,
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
        assert_eq!(decoded.context, CONTEXT_LIMIT);
        assert_eq!(decoded.release, RELEASE);
    }
}
