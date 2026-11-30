use anyhow::Result;
use inferic_artifacts::{IMAGE, MODEL, RELEASE, REVISION};
use inferic_protocol::{WORKER_CONFIG_PATH, WorkerConfig, WorkerMode};
use uuid::Uuid;

use crate::CONTEXT_LIMIT;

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
    let bootstrap = format!(
        r#"#!/bin/bash
set -eu
umask 077
install -d /opt/inferic
curl -fsS --compressed --retry 5 --retry-all-errors -H 'Authorization: Bearer {token}' \
  '{origin}/worker/{id}/files/inferic' -o /opt/inferic/inferic
chmod 700 /opt/inferic/inferic
cat > {WORKER_CONFIG_PATH} <<'INFERIC_CONFIG'
{}
INFERIC_CONFIG
status=0
/opt/inferic/inferic || status=$?
shutdown -h now
exit "$status"
"#,
        serde_json::to_string(&config)?
    );
    Ok(format!(
        "#cloud-config\nwrite_files:\n  - path: /opt/inferic/bootstrap.sh\n    owner: root:root\n    permissions: '0700'\n    content: {}\nruncmd:\n  - [/opt/inferic/bootstrap.sh]\n",
        serde_json::Value::String(bootstrap)
    ))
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
    }
}
