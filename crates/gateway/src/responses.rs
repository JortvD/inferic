use crate::{
    app::Shared,
    http::{ApiError, api_error, invalid_request, with_request_id},
    replay::{AttachError, EventStream},
    serving::{self, authorize},
    store::timelines::{parse_response_id, response_id},
};
use axum::{
    Json,
    extract::{Path, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::Response,
};
use inferic_protocol::{CONTEXT_LENGTH_EXCEEDED, InferenceApi};
use serde_json::{Value, json};
use uuid::Uuid;

pub async fn models(
    State(app): State<Shared>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    authorize(&headers, &app)?;
    let context_window = app
        .serving_context()
        .unwrap_or_else(|| app.inference_limits().context_window);
    Ok(Json(
        json!({"object":"list","data":[{"id":"inferic","object":"model","created":0,
        "owned_by":"inferic","max_model_len":context_window}]}),
    ))
}

pub async fn resume(
    State(app): State<Shared>,
    Path(response): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let key_id = authorize(&headers, &app)?;
    let id = parse_response_id(&response)
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "Response is unavailable"))?;
    let cursor = headers
        .get("last-event-id")
        .map(|value| {
            value
                .to_str()
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "Invalid Last-Event-ID"))
        })
        .transpose()?
        .unwrap_or_default();
    let stream = app
        .replay
        .attach(id, &key_id, cursor)
        .map_err(|error| match error {
            AttachError::Missing => api_error(StatusCode::NOT_FOUND, "Response is unavailable"),
            AttachError::Active => {
                api_error(StatusCode::CONFLICT, "Response already has a subscriber")
            }
            AttachError::Gone => {
                api_error(StatusCode::GONE, "Requested events are no longer buffered")
            }
            AttachError::Cursor => api_error(
                StatusCode::BAD_REQUEST,
                "Last-Event-ID is beyond the response",
            ),
        })?;
    app.metrics.stream_reconnected();
    Ok(with_request_id(sse_response(id, stream), id))
}

pub async fn responses(State(app): State<Shared>, body: Request) -> Response {
    serving::serve(app, body, InferenceApi::Responses).await
}

pub(crate) fn sse_response(id: Uuid, events: EventStream) -> Response {
    let mut response = serving::sse(events);
    response.headers_mut().insert(
        "inferic-response-id",
        HeaderValue::from_str(&response_id(id)).expect("response IDs are HTTP header values"),
    );
    response
}

pub(crate) fn prepare(request: &mut Value) -> Result<Option<Value>, ApiError> {
    let invalid = |message| api_error(StatusCode::BAD_REQUEST, message);
    if request["model"] != "inferic" || request["stream"] != true || request["input"].is_null() {
        return Err(invalid(
            "expected a streaming inferic Responses request with inline input",
        ));
    }
    if request["background"] == true
        || !request["previous_response_id"].is_null()
        || !request["conversation"].is_null()
    {
        return Err(invalid("this provider requires self-contained requests"));
    }
    if !inline_images(&request["input"]) {
        return Err(invalid(
            "image inputs must be inline PNG, JPEG, WEBP, or GIF data URLs",
        ));
    }
    if let Some(tools) = request["tools"].as_array() {
        for (index, tool) in tools.iter().enumerate() {
            let param = format!("tools.{index}");
            match tool["type"].as_str() {
                Some("function" | "custom") => {}
                Some("namespace") => {
                    let nested = tool["tools"].as_array().ok_or_else(|| {
                        invalid_request(format!("{param}.tools"), "Expected an array of tools.")
                    })?;
                    if let Some(index) = nested.iter().position(|tool| {
                        !matches!(tool["type"].as_str(), Some("function" | "custom"))
                    }) {
                        return Err(invalid_request(
                            format!("{param}.tools.{index}.type"),
                            "Only client function and custom tools are supported in namespaces.",
                        ));
                    }
                }
                _ => {
                    return Err(invalid_request(
                        format!("{param}.type"),
                        "Only client function, custom, and namespace tools are supported.",
                    ));
                }
            }
        }
    }
    if request["input"]
        .as_array()
        .is_some_and(|input| !input.iter().any(|item| item["role"] == "user"))
    {
        return Err(invalid_request("input", "No user query found in messages."));
    }
    prepare_instructions(request)
}

// vLLM renders Responses `instructions` as one leading system message.
// Return the public value so the gateway can preserve it in response events.
fn prepare_instructions(request: &mut Value) -> Result<Option<Value>, ApiError> {
    let Some(input) = request["input"].as_array() else {
        return Ok(None);
    };
    let leading = input
        .iter()
        .take_while(|item| instruction_role(item).is_some())
        .count();
    if let Some((index, _)) = input
        .iter()
        .enumerate()
        .skip(leading)
        .find(|(_, item)| instruction_role(item).is_some())
    {
        return Err(invalid_request(
            format!("input.{index}.role"),
            "System and developer instructions must precede the conversation.",
        ));
    }

    let original = &request["instructions"];
    if leading == 0
        || leading == 1 && input[0]["role"] == "system" && (original.is_null() || original == "")
    {
        return Ok(None);
    }
    let mut instructions = match original {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        _ => {
            return Err(invalid_request(
                "instructions",
                "Expected text instructions.",
            ));
        }
    };
    let role = input[0]["role"].as_str().unwrap();
    for (index, item) in input[..leading].iter().enumerate() {
        if item["role"] != role {
            return Err(invalid_request(
                format!("input.{index}.role"),
                "Inferic cannot combine separate system and developer roles in this model's instruction block.",
            ));
        }
        let fields = item.as_object().unwrap();
        if fields
            .keys()
            .any(|key| !matches!(key.as_str(), "role" | "type" | "content" | "id" | "status"))
            || !(item["id"].is_null() || item["id"].is_string())
            || !(item["status"].is_null() || item["status"] == "completed")
        {
            return Err(invalid_request(
                format!("input.{index}"),
                "Leading instructions must contain only text and message identity fields.",
            ));
        }
        let text = instruction_text(&item["content"], index)?;
        if !instructions.is_empty() && !text.is_empty() {
            instructions.push_str("\n\n");
        }
        instructions.push_str(&text);
    }
    let original = std::mem::replace(&mut request["instructions"], json!(instructions));
    request["input"].as_array_mut().unwrap().drain(..leading);
    Ok(Some(original))
}

fn instruction_role(item: &Value) -> Option<&str> {
    if !item["type"].is_null() && item["type"] != "message" {
        return None;
    }
    item["role"]
        .as_str()
        .filter(|role| matches!(*role, "system" | "developer"))
}

fn instruction_text(content: &Value, index: usize) -> Result<String, ApiError> {
    if let Some(text) = content.as_str() {
        return Ok(text.to_owned());
    }
    let parts = content.as_array().ok_or_else(|| {
        invalid_request(
            format!("input.{index}.content"),
            "Expected instruction text.",
        )
    })?;
    let mut text = Vec::with_capacity(parts.len());
    for (part_index, part) in parts.iter().enumerate() {
        let plain = part.as_object().filter(|fields| fields.len() == 2);
        let Some(value) = plain
            .filter(|_| part["type"] == "input_text")
            .and_then(|_| part["text"].as_str())
        else {
            return Err(invalid_request(
                format!("input.{index}.content.{part_index}"),
                "Expected a plain input_text instruction block.",
            ));
        };
        text.push(value);
    }
    Ok(text.join("\n"))
}

fn inline_images(value: &Value) -> bool {
    match value {
        Value::Array(values) => values.iter().all(inline_images),
        Value::Object(fields) => {
            if fields.get("type").and_then(Value::as_str) == Some("input_image") {
                return fields.get("image_url").is_some_and(is_inline_image);
            }
            fields.values().all(inline_images)
        }
        _ => true,
    }
}

pub(crate) fn is_inline_image(value: &Value) -> bool {
    value.as_str().is_some_and(|url| {
        [
            "data:image/png;base64,",
            "data:image/jpeg;base64,",
            "data:image/webp;base64,",
            "data:image/gif;base64,",
        ]
        .iter()
        .any(|prefix| url.starts_with(prefix))
    })
}

pub(crate) fn label_context_exhaustion(
    event: &mut Value,
    output_limit: Option<u64>,
    context_window: u32,
) {
    if event["type"] != "response.incomplete"
        || event["response"]["incomplete_details"]["reason"] != "max_output_tokens"
    {
        return;
    }

    let usage = &event["response"]["usage"];
    let (Some(input), Some(output)) = (
        usage["input_tokens"].as_u64(),
        usage["output_tokens"].as_u64(),
    ) else {
        return;
    };
    if input.saturating_add(output) < u64::from(context_window)
        || output_limit.is_some_and(|limit| output >= limit)
    {
        return;
    }

    event["type"] = json!("response.failed");
    let response = event["response"].as_object_mut().unwrap();
    response.remove("incomplete_details");
    response.insert("status".into(), json!("failed"));
    response.insert(
        "error".into(),
        json!({
            "code": CONTEXT_LENGTH_EXCEEDED,
            "message": "Inferic exhausted the model context window. Compact the conversation or reduce the input before continuing."
        }),
    );
}
