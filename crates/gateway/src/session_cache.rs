use crate::{
    app::Shared,
    http::{ApiError, api_error, internal},
    store::now,
    worker::authorize_worker,
};
use anyhow::{Result, ensure};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use inferic_artifacts::{valid_digest, valid_path};
use inferic_protocol::{
    CheckpointAccess, GPU_CACHE_BLOCK_LIMIT, InferenceApi, SESSION_CACHE_BYTES,
    SESSION_CACHE_PREFIX, SESSION_CACHE_SECONDS, SESSION_CACHE_SLOTS, SessionSnapshot,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

pub(crate) fn scope_request(
    request: &mut Value,
    headers: &HeaderMap,
    key: &str,
    api: InferenceApi,
) {
    if api == InferenceApi::CountTokens {
        return;
    }
    let header = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let metadata = &request["client_metadata"];
    let codex_turn = header("x-codex-turn-metadata")
        .or_else(|| metadata["x-codex-turn-metadata"].as_str())
        .filter(|value| value.len() <= 8192)
        .and_then(|value| serde_json::from_str::<Value>(value).ok());
    let codex = || {
        (api == InferenceApi::Responses).then_some(())?;
        let turn = codex_turn.as_ref().unwrap_or(&Value::Null);
        [
            &metadata["thread_id"],
            &turn["thread_id"],
            &metadata["session_id"],
            &turn["session_id"],
        ]
        .into_iter()
        .find_map(Value::as_str)
        .or_else(|| header("session_id"))
        .or_else(|| header("x-session-id"))
    };
    let session = header("inferic-session-id")
        .or_else(codex)
        .filter(|value| !value.is_empty() && value.len() <= 256);
    let salt = request["cache_salt"].as_str().unwrap_or_default();
    if let Some(session) = session {
        let scope = json!(["inferic-session-v1", key, session, salt]);
        let digest = hex::encode(Sha256::digest(scope.to_string()));
        request["cache_salt"] = json!(format!("{SESSION_CACHE_PREFIX}{digest}"));
    } else if salt.starts_with(SESSION_CACHE_PREFIX) {
        // Never allow an unscoped request to select an internal namespace.
        request["cache_salt"] = json!(hex::encode(Sha256::digest(salt)));
    }
}

#[derive(Deserialize)]
pub(crate) struct Selection {
    session: Option<String>,
    compatibility: String,
}

pub(crate) async fn list(
    State(app): State<Shared>,
    Path(worker): Path<Uuid>,
    Query(selection): Query<Selection>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    inference_worker(&app, worker, &headers)?;
    if !valid_digest(&selection.compatibility)
        || selection
            .session
            .as_deref()
            .is_some_and(|session| !valid_digest(session))
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid session cache scope",
        ));
    }
    let snapshots = app
        .store
        .session_snapshots(
            selection.session.as_deref(),
            worker,
            &selection.compatibility,
        )
        .map_err(internal)?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(snapshots),
    )
        .into_response())
}

pub(crate) async fn sign(
    State(app): State<Shared>,
    Path(worker): Path<Uuid>,
    headers: HeaderMap,
    Json(access): Json<CheckpointAccess>,
) -> Result<Response, ApiError> {
    inference_worker(&app, worker, &headers)?;
    let denied = || {
        api_error(
            StatusCode::FORBIDDEN,
            "session checkpoint object is outside the snapshot",
        )
    };
    let source = if access.write {
        if !app.draining.lock().unwrap().contains_key(&worker) || access.request == worker {
            return Err(denied());
        }
        worker
    } else {
        app.store
            .session_snapshot_source(access.request)
            .map_err(internal)?
            .ok_or_else(denied)?
    };
    let object = &access.object;
    if object.key
        != format!(
            "checkpoints/{}/{}/{source}/{}",
            app.owner, access.request, object.sha256
        )
        || !valid_digest(&object.sha256)
        || !(1..=GPU_CACHE_BLOCK_LIMIT).contains(&object.bytes)
    {
        return Err(denied());
    }
    let cloud = app
        .installed
        .lock()
        .await
        .clone()
        .ok_or_else(|| api_error(StatusCode::SERVICE_UNAVAILABLE, "Nebius is unavailable"))?;
    let method = if access.write { "PUT" } else { "GET" };
    let url = cloud
        .artifacts
        .sign_checkpoint(app.owner, access.request, method, &object.key)
        .map_err(|_| denied())?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(json!({"url":url})),
    )
        .into_response())
}

fn inference_worker(app: &Shared, worker: Uuid, headers: &HeaderMap) -> Result<(), ApiError> {
    if authorize_worker(app, worker, headers)? {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "inference worker required",
        ));
    }
    Ok(())
}

pub(crate) fn publish(
    app: &Shared,
    worker: Uuid,
    mut snapshots: Vec<SessionSnapshot>,
) -> Result<()> {
    if !app.draining.lock().unwrap().contains_key(&worker) {
        return Ok(());
    }
    validate_snapshots(app.owner, worker, &mut snapshots)?;
    app.store.save_session_snapshots(&snapshots)
}

pub(crate) fn validate_snapshots(
    owner: Uuid,
    worker: Uuid,
    snapshots: &mut [SessionSnapshot],
) -> Result<()> {
    ensure!(
        snapshots.len() <= SESSION_CACHE_SLOTS,
        "too many session snapshots"
    );
    let mut total = 0u64;
    let mut sessions = HashSet::new();
    let expires = now() + SESSION_CACHE_SECONDS;
    for snapshot in snapshots {
        ensure!(
            snapshot.gpu.worker == worker
                && snapshot.id != worker
                && valid_digest(&snapshot.session)
                && valid_digest(&snapshot.compatibility)
                && sessions.insert(&snapshot.session)
                && !snapshot.gpu.files.is_empty(),
            "invalid session snapshot"
        );
        snapshot.expires = expires;
        let mut paths = HashSet::new();
        let mut layouts = HashMap::<_, HashSet<u32>>::new();
        for file in &snapshot.gpu.files {
            let object = &file.object;
            ensure!(
                valid_path(&file.path)
                    && paths.insert(&file.path)
                    && valid_digest(&object.sha256)
                    && object.key
                        == format!(
                            "checkpoints/{owner}/{}/{worker}/{}",
                            snapshot.id, object.sha256
                        )
                    && (1..=GPU_CACHE_BLOCK_LIMIT).contains(&object.bytes),
                "invalid session snapshot block"
            );
            let mut parts = file.path.split('/');
            let layout = parts
                .next()
                .and_then(|rank| rank.rsplit_once("_r"))
                .filter(|(_, rank)| rank.parse::<u32>().is_ok())
                .map(|(layout, _)| layout);
            let group = parts
                .nth(1)
                .and_then(|directory| directory.rsplit_once("_g"))
                .and_then(|(_, group)| group.parse::<u32>().ok());
            if let (Some(layout), Some(group)) = (layout, group) {
                layouts.entry(layout).or_default().insert(group);
            } else {
                anyhow::bail!("invalid session cache layout");
            }
            total = total.saturating_add(object.bytes as u64);
        }
        ensure!(
            layouts.values().all(|groups| groups.len() >= 2),
            "session snapshot lacks both cache groups"
        );
    }
    ensure!(
        total <= SESSION_CACHE_BYTES,
        "session snapshots exceed the storage limit"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{store::Store, tests::TestDir};
    use inferic_protocol::GpuCheckpoint;

    #[test]
    fn session_salt_is_stable_and_scoped_to_the_inferic_key() {
        let body = || json!({"model":"inferic","client_metadata":{"thread_id":"thread-fixture"}});
        let headers = HeaderMap::new();
        let salt = |key| {
            let mut request = body();
            scope_request(&mut request, &headers, key, InferenceApi::Responses);
            request["cache_salt"].as_str().unwrap().to_owned()
        };
        let first = salt("fixture-key");
        assert_eq!(first, salt("fixture-key"));
        assert_ne!(first, salt("another-key"));
        assert!(inferic_protocol::session_cache_salt(&first).is_some());

        let mut spoof = json!({"cache_salt":first});
        scope_request(&mut spoof, &headers, "another-key", InferenceApi::Responses);
        assert!(
            inferic_protocol::session_cache_salt(spoof["cache_salt"].as_str().unwrap()).is_none()
        );
    }

    #[test]
    fn retained_sessions_survive_restart_and_filter_by_scope_expiration_and_layout() {
        let dir = TestDir::new();
        let database = dir.0.join("sessions.sqlite");
        let source = Uuid::new_v4();
        let destination = Uuid::new_v4();
        let layout = "a".repeat(64);
        let snapshot = |label: &str, expires| SessionSnapshot {
            id: Uuid::new_v4(),
            session: label.repeat(64),
            compatibility: layout.clone(),
            expires,
            gpu: GpuCheckpoint {
                worker: source,
                files: Vec::new(),
            },
        };
        let old = snapshot("1", now().saturating_sub(1));
        let active = snapshot("2", now() + 60);
        let other = snapshot("3", now() + 120);
        Store::open(&database)
            .unwrap()
            .save_session_snapshots(&[old.clone(), active.clone(), other.clone()])
            .unwrap();
        let store = Store::open(&database).unwrap();
        assert_eq!(store.session_snapshot_source(old.id).unwrap(), None);
        assert_eq!(
            store.session_snapshot_source(active.id).unwrap(),
            Some(source)
        );
        assert_eq!(
            store.session_snapshots(None, destination, &layout).unwrap()[0].id,
            other.id
        );
        assert_eq!(
            store
                .session_snapshots(Some(&active.session), destination, &layout)
                .unwrap()[0]
                .id,
            active.id
        );
        assert!(
            store
                .session_snapshots(None, source, &layout)
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .session_snapshots(None, destination, &"b".repeat(64))
                .unwrap()
                .is_empty()
        );
    }
}
