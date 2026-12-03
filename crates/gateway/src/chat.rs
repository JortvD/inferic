use crate::{
    app::Shared,
    http::{ApiError, api_error, invalid_request},
    responses, serving,
};
use axum::{
    Json,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response, sse::Event},
};
use futures::StreamExt;
use inferic_protocol::InferenceApi;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

pub(crate) const COMPLETED: &str = "inferic.chat.completed";
const ID_PREFIX: &str = "chatcmpl-";

pub async fn completions(State(app): State<Shared>, body: Request) -> Response {
    serving::serve(app, body, InferenceApi::ChatCompletions).await
}

pub(crate) struct Options {
    stream: bool,
    include_usage: bool,
}

pub(crate) fn prepare(request: &mut Value) -> Result<Options, ApiError> {
    let bad = |message: &str| api_error(StatusCode::BAD_REQUEST, message);
    let fields = request
        .as_object_mut()
        .ok_or_else(|| bad("expected a Chat Completions object"))?;
    for (field, value) in fields.iter() {
        if !matches!(
            field.as_str(),
            "model"
                | "messages"
                | "n"
                | "stream"
                | "stream_options"
                | "store"
                | "tools"
                | "tool_choice"
                | "parallel_tool_calls"
                | "response_format"
                | "reasoning_effort"
                | "temperature"
                | "top_p"
                | "stop"
                | "presence_penalty"
                | "frequency_penalty"
                | "max_completion_tokens"
                | "max_tokens"
                | "logprobs"
                | "top_logprobs"
                | "user"
        ) && !value.is_null()
        {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                format!("unsupported Chat Completions option: {field}"),
            ));
        }
    }
    if fields.get("model").and_then(Value::as_str) != Some("inferic") {
        return Err(bad("expected model inferic"));
    }
    if let Some(effort) = fields
        .get_mut("reasoning_effort")
        .filter(|value| !value.is_null())
    {
        if !matches!(
            effort.as_str(),
            Some("none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max")
        ) {
            return Err(bad("invalid reasoning_effort"));
        }
        serving::map_reasoning_effort(effort);
    }
    let stream =
        optional_bool(fields.get("stream")).ok_or_else(|| bad("stream must be a boolean"))?;
    if fields
        .get("n")
        .is_some_and(|n| !n.is_null() && n.as_u64() != Some(1))
    {
        return Err(bad("only n=1 is supported"));
    }
    for field in ["store", "logprobs"] {
        if optional_bool(fields.get(field)) != Some(false) {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                format!("{field} must be false or omitted"),
            ));
        }
    }
    if fields
        .get("top_logprobs")
        .is_some_and(|value| !value.is_null())
    {
        return Err(bad("top_logprobs is unsupported"));
    }

    let include_usage = match fields
        .get("stream_options")
        .filter(|value| !value.is_null())
    {
        Some(options) if stream => {
            let options = options
                .as_object()
                .ok_or_else(|| bad("stream_options must be an object"))?;
            if options
                .keys()
                .any(|key| key != "include_usage" && key != "include_obfuscation")
            {
                return Err(bad("unsupported stream_options field"));
            }
            if optional_bool(options.get("include_obfuscation")) != Some(false) {
                return Err(bad("stream obfuscation is unsupported"));
            }
            optional_bool(options.get("include_usage"))
                .ok_or_else(|| bad("include_usage must be a boolean"))?
        }
        Some(_) => return Err(bad("stream_options requires stream=true")),
        None => false,
    };

    let messages = fields
        .get_mut("messages")
        .and_then(Value::as_array_mut)
        .filter(|messages| !messages.is_empty())
        .ok_or_else(|| bad("messages must be a nonempty array"))?;
    for message in messages.iter_mut() {
        let role = message["role"]
            .as_str()
            .ok_or_else(|| bad("each message needs a role"))?;
        if !matches!(role, "system" | "developer" | "user" | "assistant" | "tool") {
            return Err(bad("unsupported message role"));
        }
        let assistant_tools = role == "assistant"
            && function_tools(&message["tool_calls"])
            && message["tool_calls"]
                .as_array()
                .is_some_and(|calls| !calls.is_empty());
        match &message["content"] {
            Value::String(_) => {}
            Value::Null if assistant_tools => {}
            Value::Array(parts)
                if parts.iter().all(|part| match part["type"].as_str() {
                    Some("text") => part["text"].is_string(),
                    Some("image_url") => {
                        role == "user" && responses::is_inline_image(&part["image_url"]["url"])
                    }
                    _ => false,
                }) => {}
            _ => {
                return Err(bad(
                    "message content must be text or supported inline PNG, JPEG, WEBP, or GIF images",
                ));
            }
        }
        if !message["tool_calls"].is_null()
            && (role != "assistant" || !function_tools(&message["tool_calls"]))
        {
            return Err(bad("assistant tool_calls must be function calls"));
        }
        if role == "tool" && !message["tool_call_id"].is_string() {
            return Err(bad("tool messages require tool_call_id"));
        }
        if role == "developer" {
            message["role"] = json!("system");
        }
    }
    if !messages.iter().any(|message| message["role"] == "user") {
        return Err(invalid_request(
            "messages",
            "No user query found in messages.",
        ));
    }
    let leading = messages
        .iter()
        .take_while(|message| message["role"] == "system")
        .count();
    if let Some((index, _)) = messages
        .iter()
        .enumerate()
        .skip(leading)
        .find(|(_, message)| message["role"] == "system")
    {
        return Err(invalid_request(
            format!("messages.{index}.role"),
            "System and developer instructions must precede the conversation.",
        ));
    }
    merge_leading_instructions(messages, leading)?;
    if fields
        .get("tools")
        .is_some_and(|value| !value.is_null() && !function_tools(value))
    {
        return Err(bad("tools must be function definitions"));
    }
    if let Some(format) = fields
        .get("response_format")
        .filter(|value| !value.is_null())
    {
        match format["type"].as_str() {
            Some("text" | "json_object") => {}
            Some("json_schema")
                if format["json_schema"]["name"].is_string()
                    && format["json_schema"]["schema"].is_object() => {}
            Some("json_schema") => {
                return Err(bad(
                    "response_format.json_schema requires a name and a schema object",
                ));
            }
            _ => {
                return Err(bad(
                    "response_format must be text, json_object, or json_schema",
                ));
            }
        }
    }
    if let Some(choice) = fields.get("tool_choice").filter(|value| !value.is_null())
        && !matches!(choice.as_str(), Some("none" | "auto" | "required"))
        && !(choice["type"] == "function" && choice["function"]["name"].is_string())
    {
        return Err(bad(
            "tool_choice must be none, auto, required, or a named function",
        ));
    }
    if optional_bool(fields.get("parallel_tool_calls")).is_none() {
        return Err(bad("parallel_tool_calls must be a boolean"));
    }
    for (name, min, max) in [
        ("temperature", 0.0, 2.0),
        ("top_p", 0.0, 1.0),
        ("presence_penalty", -2.0, 2.0),
        ("frequency_penalty", -2.0, 2.0),
    ] {
        if fields.get(name).is_some_and(|value| {
            !value.is_null()
                && !value
                    .as_f64()
                    .is_some_and(|number| (min..=max).contains(&number))
        }) {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                format!("invalid {name}"),
            ));
        }
    }
    for name in ["max_completion_tokens", "max_tokens"] {
        if fields.get(name).is_some_and(|value| {
            !value.is_null()
                && !value
                    .as_u64()
                    .is_some_and(|number| (1..=u64::from(u32::MAX)).contains(&number))
        }) {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                format!("{name} must be a positive token limit"),
            ));
        }
    }
    if fields.get("stop").is_some_and(|value| {
        !value.is_null()
            && !value.is_string()
            && !value
                .as_array()
                .is_some_and(|stops| stops.len() <= 4 && stops.iter().all(Value::is_string))
    }) {
        return Err(bad(
            "stop must be a string or an array of up to four strings",
        ));
    }
    if fields
        .get("max_completion_tokens")
        .is_some_and(|value| !value.is_null())
    {
        fields.remove("max_tokens");
    }
    fields.retain(|_, value| !value.is_null());
    fields.remove("user");
    fields.remove("store");
    fields.insert("stream".into(), json!(true));
    fields.insert("stream_options".into(), json!({"include_usage": true}));
    Ok(Options {
        stream,
        include_usage,
    })
}

fn merge_leading_instructions(messages: &mut Vec<Value>, leading: usize) -> Result<(), ApiError> {
    if leading < 2 {
        return Ok(());
    }

    // Qwen accepts one leading system message. Limit the merge to plain text
    // so attribution, content block metadata, and later roles stay intact.
    let Some(text) = messages[..leading]
        .iter()
        .map(|message| {
            let fields = message.as_object()?;
            if fields.len() != 2 {
                return None;
            }
            message["content"].as_str()
        })
        .collect::<Option<Vec<_>>>()
    else {
        return Err(invalid_request(
            "messages",
            "Use one leading system message when instructions contain names or content blocks.",
        ));
    };
    messages[0]["content"] = json!(text.join("\n\n"));
    messages.drain(1..leading);
    Ok(())
}

fn optional_bool(value: Option<&Value>) -> Option<bool> {
    value
        .filter(|value| !value.is_null())
        .map_or(Some(false), Value::as_bool)
}

fn function_tools(value: &Value) -> bool {
    value.as_array().is_some_and(|tools| {
        tools
            .iter()
            .all(|tool| tool["type"] == "function" && tool["function"]["name"].is_string())
    })
}

pub(crate) struct Identity {
    id: String,
    tool_id_prefix: String,
    created: u64,
}

impl Identity {
    pub(crate) fn new(id: Uuid) -> Self {
        Self {
            id: format!("{ID_PREFIX}{}", id.simple()),
            tool_id_prefix: format!("call_{}", id.simple()),
            created: crate::store::now(),
        }
    }

    pub(crate) fn normalize(&self, event: &mut Value) {
        if event["object"] != "chat.completion.chunk" && event["type"] != COMPLETED {
            return;
        }
        event["id"] = json!(self.id);
        event["created"] = json!(self.created);
        event["model"] = json!("inferic");
        if let Some(calls) = event
            .pointer_mut("/choices/0/delta/tool_calls")
            .and_then(Value::as_array_mut)
        {
            for call in calls {
                if let Some(index) = call["index"].as_u64().filter(|_| call["id"].is_string()) {
                    call["id"] = json!(format!("{}_{index}", self.tool_id_prefix));
                }
            }
        }
    }
}

pub(crate) fn parse_id(id: &str) -> Option<Uuid> {
    let suffix = id.strip_prefix(ID_PREFIX)?;
    (suffix.len() == 32)
        .then(|| Uuid::try_parse(suffix).ok())
        .flatten()
}

pub(crate) fn useful(event: &Value) -> bool {
    if event["object"] != "chat.completion.chunk" {
        return false;
    }
    let choice = &event["choices"][0];
    let delta = &choice["delta"];
    ["content", "refusal"]
        .iter()
        .any(|key| delta[key].as_str().is_some_and(|text| !text.is_empty()))
        || choice["finish_reason"] == "tool_calls"
}

pub(crate) fn failure(message: &str, code: &str) -> Value {
    // Recover the status from the existing worker failure message.
    let status = message
        .strip_prefix("vLLM returned HTTP ")
        .and_then(|code| code.split_whitespace().next())
        .and_then(|code| code.parse::<u16>().ok())
        .and_then(|code| StatusCode::from_u16(code).ok())
        .filter(StatusCode::is_client_error)
        .unwrap_or_else(|| {
            if message == serving::timeout() {
                StatusCode::GATEWAY_TIMEOUT
            } else {
                StatusCode::BAD_GATEWAY
            }
        });
    let kind = if status.is_client_error() {
        "invalid_request_error"
    } else {
        "server_error"
    };
    json!({"error":{"type":kind,"message":message,"code":code},"status":status.as_u16()})
}

pub(crate) async fn reply(mut receiver: mpsc::Receiver<Value>, options: Options) -> Response {
    if options.stream {
        let stream = ReceiverStream::new(receiver).flat_map(move |mut value| {
            let mut events = Vec::with_capacity(2);
            if value["type"] == COMPLETED {
                if options.include_usage {
                    events.push(Ok(sse(usage_chunk(&value))));
                }
                events.push(Ok(Event::default().data("[DONE]")));
            } else if let Some(error) = value.get("error") {
                events.push(Ok(sse(json!({"error":error}))));
            } else {
                if options.include_usage {
                    value["usage"] = Value::Null;
                } else if let Some(fields) = value.as_object_mut() {
                    fields.remove("usage");
                }
                events.push(Ok(sse(value)));
            }
            tokio_stream::iter(events)
        });
        return serving::sse(Box::pin(stream));
    }

    let mut completion = Completion::default();
    while let Some(value) = receiver.recv().await {
        if let Some(error) = value.get("error") {
            let status = value["status"]
                .as_u64()
                .and_then(|code| u16::try_from(code).ok())
                .and_then(|code| StatusCode::from_u16(code).ok())
                .unwrap_or(StatusCode::BAD_GATEWAY);
            return (status, Json(json!({"error":error}))).into_response();
        }
        if value["type"] == COMPLETED {
            return Json(completion.finish(&value)).into_response();
        }
        completion.push(&value);
    }
    api_error(
        StatusCode::BAD_GATEWAY,
        "Chat Completions ended before completion",
    )
    .into_response()
}

fn sse(value: Value) -> Event {
    Event::default().data(value.to_string())
}

fn usage_chunk(terminal: &Value) -> Value {
    let mut chunk = json!({
        "id": terminal["id"], "object": "chat.completion.chunk",
        "created": terminal["created"], "model": terminal["model"], "choices": [],
        "usage": terminal["usage"]
    });
    if let Some(fingerprint) = terminal["system_fingerprint"].as_str() {
        chunk["system_fingerprint"] = json!(fingerprint);
    }
    chunk
}

#[derive(Default)]
struct Completion {
    content: Option<String>,
    reasoning: Option<String>,
    refusal: Option<String>,
    tools: std::collections::BTreeMap<u64, ToolCall>,
}

#[derive(Default)]
struct ToolCall {
    id: String,
    name: String,
    arguments: String,
}

fn append(target: &mut Option<String>, value: &Value) {
    if let Some(text) = value.as_str().filter(|text| !text.is_empty()) {
        target.get_or_insert_with(String::new).push_str(text);
    }
}

impl Completion {
    fn push(&mut self, value: &Value) {
        let delta = &value["choices"][0]["delta"];
        append(&mut self.content, &delta["content"]);
        append(&mut self.reasoning, &delta["reasoning"]);
        append(&mut self.refusal, &delta["refusal"]);
        if let Some(calls) = delta["tool_calls"].as_array() {
            for call in calls {
                if let Some(index) = call["index"].as_u64() {
                    let tool = self.tools.entry(index).or_default();
                    if let Some(id) = call["id"].as_str() {
                        id.clone_into(&mut tool.id);
                    }
                    if let Some(name) = call["function"]["name"].as_str() {
                        tool.name.push_str(name);
                    }
                    if let Some(arguments) = call["function"]["arguments"].as_str() {
                        tool.arguments.push_str(arguments);
                    }
                }
            }
        }
    }

    fn finish(self, terminal: &Value) -> Value {
        let mut message = json!({"role":"assistant","content":self.content});
        if let Some(reasoning) = self.reasoning {
            message["reasoning"] = json!(reasoning);
        }
        if let Some(refusal) = self.refusal {
            message["refusal"] = json!(refusal);
        }
        if !self.tools.is_empty() {
            message["tool_calls"] = Value::Array(self.tools.into_values().map(|tool| json!({
                "type":"function", "id":tool.id, "function":{"name":tool.name,"arguments":tool.arguments}
            })).collect());
        }
        let mut result = json!({
            "id":terminal["id"],"object":"chat.completion","created":terminal["created"],
            "model":terminal["model"],"usage":terminal["usage"],
            "choices":[{"index":0,"message":message,"finish_reason":terminal["finish_reason"],"logprobs":null}]
        });
        if let Some(fingerprint) = terminal["system_fingerprint"].as_str() {
            result["system_fingerprint"] = json!(fingerprint);
        }
        result
    }
}
