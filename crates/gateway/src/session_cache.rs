use axum::http::HeaderMap;
use inferic_protocol::{InferenceApi, SESSION_CACHE_PREFIX};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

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

#[cfg(test)]
mod tests {
    use super::*;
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
        assert!(first.starts_with(SESSION_CACHE_PREFIX));

        let mut spoof = json!({"cache_salt":first});
        scope_request(&mut spoof, &headers, "another-key", InferenceApi::Responses);
        assert!(
            !spoof["cache_salt"]
                .as_str()
                .unwrap()
                .starts_with(SESSION_CACHE_PREFIX)
        );
    }
}
