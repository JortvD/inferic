use crate::{app::Shared, chat, responses, worker};
use axum::{
    Json, Router,
    extract::DefaultBodyLimit,
    http::{HeaderMap, HeaderValue, StatusCode},
    response::Response,
    routing::{get, post},
};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use uuid::Uuid;

pub(crate) type ApiError = (StatusCode, Json<Value>);

pub(crate) fn with_request_id(mut response: Response, id: Uuid) -> Response {
    let value = HeaderValue::from_str(&id.simple().to_string()).expect("UUID is a header value");
    response.headers_mut().insert("x-request-id", value.clone());
    response.headers_mut().insert("request-id", value);
    response
}

pub(crate) fn public_router(app: Shared) -> Router {
    Router::new()
        .route("/v1/models", get(responses::models))
        .route("/v1/warm", post(crate::startup_warm::request))
        .route("/v1/chat/completions", post(chat::completions))
        .route("/v1/messages", post(crate::anthropic::messages))
        .route(
            "/v1/messages/count_tokens",
            post(crate::anthropic::count_tokens),
        )
        .route("/v1/responses", post(responses::responses))
        .route("/v1/responses/{id}/events", get(responses::resume))
        .route("/worker/{id}/connect", get(worker::connect))
        .route("/worker/{id}/exit", post(worker::guest_exit))
        .route("/worker/{id}/handoff", post(worker::handoff))
        .route("/worker/{id}/files/{name}", get(worker::worker_file))
        .route("/worker/{id}/sign", post(worker::sign_artifact))
        .route(
            "/worker/{id}/runtime-cache",
            post(worker::sign_runtime_cache),
        )
        .route("/worker/{id}/checkpoint", post(worker::sign_checkpoint))
        .route(
            "/worker/{id}/session-checkpoints",
            get(crate::session_cache::list).post(crate::session_cache::sign),
        )
        .layer(DefaultBodyLimit::max(24 * 1024 * 1024))
        .with_state(app)
}

pub(crate) fn api_error(status: StatusCode, message: impl std::fmt::Display) -> ApiError {
    (
        status,
        Json(json!({"error": {"message": message.to_string(), "type": "inferic_error"}})),
    )
}

pub(crate) fn invalid_request(param: impl std::fmt::Display, message: &str) -> ApiError {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error": {
            "type": "invalid_request_error", "message": message,
            "param": param.to_string(), "code": null
        }})),
    )
}

pub(crate) fn auth(headers: &HeaderMap, token: &str) -> bool {
    headers
        .get("authorization")
        .and_then(|header| header.to_str().ok())
        .and_then(|header| header.strip_prefix("Bearer "))
        .is_some_and(|value| bool::from(value.as_bytes().ct_eq(token.as_bytes())))
}

pub(crate) fn internal(error: anyhow::Error) -> ApiError {
    tracing::error!(%error, "local Inferic operation failed");
    api_error(StatusCode::INTERNAL_SERVER_ERROR, "gateway storage error")
}
