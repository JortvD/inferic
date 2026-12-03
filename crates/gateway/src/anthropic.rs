use crate::{
    app::Shared,
    http::{ApiError, api_error},
    serving,
};
use axum::{
    Json,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response, sse::Event},
};
use inferic_protocol::InferenceApi;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use uuid::Uuid;

pub(crate) const COUNTED: &str = "inferic.messages.counted";
pub(crate) const COMPLETED: &str = "inferic.messages.completed";

pub async fn messages(State(app): State<Shared>, body: Request) -> Response {
    serving::serve(app, body, InferenceApi::Messages).await
}

pub async fn count_tokens(State(app): State<Shared>, body: Request) -> Response {
    serving::serve(app, body, InferenceApi::CountTokens).await
}

pub(crate) fn prepare(request: &mut Value, count: bool) -> Result<bool, ApiError> {
    let bad = |message| api_error(StatusCode::BAD_REQUEST, message);
    if request["model"] != "inferic" {
        return Err(bad("expected model inferic"));
    }
    let messages = request["messages"]
        .as_array()
        .filter(|messages| !messages.is_empty())
        .ok_or_else(|| bad("messages must be a nonempty array"))?;
    for (index, message) in messages.iter().enumerate() {
        if !matches!(message["role"].as_str(), Some("assistant" | "user")) {
            // Claude Code recognizes this shape and retries inline system entries
            // as user content.
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                format!("messages.{index}.role: Input should be 'user' or 'assistant'"),
            ));
        }
        let content = &message["content"];
        if let Some(blocks) = content.as_array() {
            for (block_index, block) in blocks.iter().enumerate() {
                validate_block(block, &format!("messages.{index}.content.{block_index}"))?;
            }
        } else if !content.is_string() {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                format!("messages.{index}.content: expected text or an array of content blocks"),
            ));
        }
    }
    if !messages.iter().any(|message| message["role"] == "user") {
        return Err(bad("messages: No user query found in messages."));
    }
    if request.get("system").is_some_and(|system| {
        !system.is_null()
            && !system.is_string()
            && !system.as_array().is_some_and(|blocks| {
                blocks
                    .iter()
                    .all(|block| block["type"] == "text" && block["text"].is_string())
            })
    }) {
        return Err(bad("system must contain text"));
    }
    if let Some(tools) = request["tools"].as_array() {
        for (index, tool) in tools.iter().enumerate() {
            if tool["type"].is_null() || tool["type"] == "custom" {
                continue;
            }
            let detail = match safe_tag(&tool["type"]) {
                Some(tag) => format!(
                    "Input tag '{tag}' is not supported. Use a client tool with an input_schema."
                ),
                None => "expected a client tool with an input_schema".to_owned(),
            };
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                format!("tools.{index}.type: {detail}"),
            ));
        }
    }
    let fields = request
        .as_object_mut()
        .ok_or_else(|| bad("expected a Messages object"))?;
    // These are vLLM extensions. Only the gateway may populate the internal fields.
    fields.retain(|name, _| {
        matches!(
            name.as_str(),
            "model"
                | "messages"
                | "system"
                | "metadata"
                | "max_tokens"
                | "stream"
                | "tools"
                | "tool_choice"
                | "temperature"
                | "top_k"
                | "top_p"
                | "stop_sequences"
                | "thinking"
                | "output_config"
                | "context_management"
        )
    });
    let stream = match fields.get("stream") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(stream)) => *stream,
        _ => return Err(bad("stream must be a boolean")),
    };
    if count {
        fields.remove("stream");
        return Ok(false);
    }
    if fields
        .get("max_tokens")
        .and_then(Value::as_u64)
        .is_none_or(|value| value == 0)
    {
        return Err(bad("max_tokens must be a positive integer"));
    }
    fields.insert("stream".into(), json!(true));
    Ok(stream)
}

fn validate_block(block: &Value, path: &str) -> Result<(), ApiError> {
    let invalid = |detail: &str| api_error(StatusCode::BAD_REQUEST, format!("{path}: {detail}"));
    let kind = block["type"].as_str();
    match kind {
        Some("text" | "image") if text_or_image(block) => Ok(()),
        Some("text") => Err(invalid("text must be a string")),
        Some("image") => Err(invalid(
            "image must contain inline base64 PNG, JPEG, WEBP, or GIF data",
        )),
        Some("tool_result") => {
            let content = &block["content"];
            if content.is_null() || content.is_string() {
                return Ok(());
            }
            let parts = content.as_array().ok_or_else(|| {
                invalid("tool_result.content must contain text or an array of content blocks")
            })?;
            for (index, part) in parts.iter().enumerate() {
                if !text_or_image(part) {
                    return Err(api_error(
                        StatusCode::BAD_REQUEST,
                        format!("{path}.content.{index}: {}", unsupported_block(part)),
                    ));
                }
            }
            Ok(())
        }
        Some("thinking" | "redacted_thinking" | "tool_use" | "tool_reference") => Ok(()),
        _ => Err(invalid(&unsupported_block(block))),
    }
}

fn unsupported_block(block: &Value) -> String {
    match safe_tag(&block["type"]) {
        Some("tool_reference") => "Tool Search tool_reference blocks are not supported.".into(),
        Some("tool_addition" | "tool_removal") => "Dynamic tool changes are not supported.".into(),
        Some(kind) => format!("unsupported Messages content block '{kind}'"),
        None => "unsupported Messages content block".into(),
    }
}

fn safe_tag(value: &Value) -> Option<&str> {
    value.as_str().filter(|tag| {
        !tag.is_empty()
            && tag.len() <= 64
            && tag
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    })
}

fn text_or_image(block: &Value) -> bool {
    match block["type"].as_str() {
        Some("text") => block["text"].is_string(),
        Some("image") => inline_image(&block["source"]),
        _ => false,
    }
}

fn inline_image(source: &Value) -> bool {
    source["type"] == "base64"
        && source["data"].as_str().is_some_and(|data| !data.is_empty())
        && matches!(
            source["media_type"].as_str(),
            Some("image/png" | "image/jpeg" | "image/webp" | "image/gif")
        )
}

pub(crate) fn authenticate(headers: &mut HeaderMap) {
    if !headers.contains_key(axum::http::header::AUTHORIZATION)
        && let Some(key) = headers
            .get("x-api-key")
            .and_then(|value| value.to_str().ok())
        && let Ok(bearer) = format!("Bearer {key}").parse()
    {
        headers.insert(axum::http::header::AUTHORIZATION, bearer);
    }
}

pub(crate) fn error(id: Uuid, status: StatusCode, message: impl Into<String>) -> Value {
    let kind = match status {
        StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => "invalid_request_error",
        StatusCode::UNAUTHORIZED => "authentication_error",
        StatusCode::FORBIDDEN => "permission_error",
        StatusCode::NOT_FOUND => "not_found_error",
        StatusCode::TOO_MANY_REQUESTS => "rate_limit_error",
        StatusCode::SERVICE_UNAVAILABLE => "overloaded_error",
        _ => "api_error",
    };
    json!({
        "type": "error", "error": {"type": kind, "message": message.into()},
        "request_id": id.simple().to_string()
    })
}

pub(crate) fn api_response(id: Uuid, (status, Json(body)): ApiError) -> Response {
    let message = body["error"]["message"]
        .as_str()
        .unwrap_or("Inferic could not admit the request");
    (status, Json(error(id, status, message))).into_response()
}

pub(crate) fn useful(event: &Value) -> bool {
    event["type"] == "content_block_delta"
        && event["delta"]["type"] == "text_delta"
        && event["delta"]["text"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
        || event["type"] == "message_delta" && event["delta"]["stop_reason"] == "tool_use"
}

pub(crate) async fn reply(
    id: Uuid,
    mut receiver: mpsc::Receiver<Value>,
    stream: bool,
    count: bool,
) -> Response {
    if stream {
        let output = futures::stream::unfold(receiver, |mut receiver| async {
            let event = receiver.recv().await?;
            let kind = event["type"].as_str()?;
            let event = if kind == COMPLETED {
                Event::default()
                    .event("message_stop")
                    .data(r#"{"type":"message_stop"}"#)
            } else {
                Event::default().event(kind).data(event.to_string())
            };
            Some((Ok(event), receiver))
        });
        return serving::sse(Box::pin(output));
    }
    let mut message = Value::Null;
    let mut blocks = Vec::<(Value, String)>::new();
    while let Some(event) = receiver.recv().await {
        match event["type"].as_str() {
            Some(COUNTED) if count => {
                return Json(json!({"input_tokens": event["input_tokens"]})).into_response();
            }
            Some("message_start") => message = event["message"].clone(),
            Some("content_block_start") => {
                blocks.push((event["content_block"].clone(), String::new()))
            }
            Some("content_block_delta") => {
                if let Some((block, arguments)) = event["index"]
                    .as_u64()
                    .and_then(|index| usize::try_from(index).ok())
                    .and_then(|index| blocks.get_mut(index))
                {
                    let delta = &event["delta"];
                    match delta["type"].as_str() {
                        Some("input_json_delta") => {
                            arguments.push_str(delta["partial_json"].as_str().unwrap_or_default())
                        }
                        Some("text_delta") => append(block, delta, "text"),
                        Some("thinking_delta") => append(block, delta, "thinking"),
                        Some("signature_delta") => append(block, delta, "signature"),
                        _ => {}
                    }
                }
            }
            Some("message_delta") if message.is_object() => {
                message["stop_reason"] = event["delta"]["stop_reason"].clone();
                message["stop_sequence"] = event["delta"]["stop_sequence"].clone();
                if let Some(usage) = event["usage"].as_object() {
                    for (field, value) in usage {
                        message["usage"][field] = value.clone();
                    }
                }
            }
            Some(COMPLETED) if message.is_object() => {
                let content = blocks
                    .into_iter()
                    .map(|(mut block, arguments)| {
                        if !arguments.is_empty() {
                            block["input"] = serde_json::from_str(&arguments)?;
                        }
                        Ok(block)
                    })
                    .collect::<Result<Vec<_>, serde_json::Error>>();
                if let Ok(mut content) = content {
                    if content.is_empty() {
                        content.push(json!({"type":"text","text":""}));
                    }
                    message["content"] = json!(content);
                    return Json(message).into_response();
                }
                break;
            }
            Some("error") => {
                let status = match event["error"]["type"].as_str() {
                    Some("invalid_request_error") => StatusCode::BAD_REQUEST,
                    Some("rate_limit_error") => StatusCode::TOO_MANY_REQUESTS,
                    Some("overloaded_error") => StatusCode::SERVICE_UNAVAILABLE,
                    _ => StatusCode::BAD_GATEWAY,
                };
                return (status, Json(event)).into_response();
            }
            _ => {}
        }
    }
    let status = StatusCode::BAD_GATEWAY;
    (
        status,
        Json(error(
            id,
            status,
            "worker closed the Messages response prematurely",
        )),
    )
        .into_response()
}

fn append(block: &mut Value, delta: &Value, field: &str) {
    if let Some(part) = delta[field].as_str() {
        let mut value = block[field].as_str().unwrap_or_default().to_owned();
        value.push_str(part);
        block[field] = json!(value);
    }
}
