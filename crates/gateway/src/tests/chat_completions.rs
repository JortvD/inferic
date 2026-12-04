use super::*;
use inferic_protocol::InferenceApi;

fn chat_request(body: Value) -> Request<Body> {
    Request::post("/v1/chat/completions")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn prompt() -> Value {
    json!({"model":"inferic","messages":[{"role":"user","content":"Say hello."}]})
}

fn delta(value: Value, finish_reason: Value) -> Value {
    json!({
        "object":"chat.completion.chunk", "id":"upstream", "created":42, "model":"inferic",
        "choices":[{"index":0,"delta":value,"finish_reason":finish_reason,"logprobs":null}]
    })
}

fn terminal(finish_reason: &str, completion_tokens: u64) -> Value {
    json!({
        "type":"inferic.chat.completed", "finish_reason":finish_reason,
        "usage":{"prompt_tokens":12,"completion_tokens":completion_tokens,"total_tokens":12+completion_tokens}
    })
}

async fn finish(worker: &Worker, id: Uuid, ordinal: u64, event: Value) {
    deliver(
        worker,
        id,
        WorkerEvent::Frame {
            ordinal,
            pending: protocol::PendingFrame {
                frame: Frame {
                    chunk: None,
                    events: vec![event],
                },
                bytes: 0,
            },
            received: tokio::time::Instant::now(),
        },
    )
    .await;
}

async fn next_data(stream: &mut axum::body::BodyDataStream) -> String {
    loop {
        let bytes = stream.next().await.unwrap().unwrap();
        let data = String::from_utf8(bytes.to_vec()).unwrap();
        if let Some(value) = data.lines().find_map(|line| line.strip_prefix("data: ")) {
            assert!(data.lines().all(|line| !line.starts_with("event:")));
            return value.to_owned();
        }
    }
}

#[tokio::test]
async fn chat_stream_recovers_before_tokens_and_after_the_final_tool_frame() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (first, mut first_commands) = worker(&app);
    let mut request = prompt();
    request["stream"] = json!(true);
    request["stream_options"] = json!({"include_usage":true});
    request["tools"] = json!([{"type":"function","function":{"name":"check"}}]);
    let response = public_router(app.clone())
        .oneshot(chat_request(request))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let mut stream = response.into_body().into_data_stream();
    let Command::Infer {
        id,
        api: InferenceApi::ChatCompletions,
        attempt: 1,
        ..
    } = receive(&mut first_commands).await
    else {
        panic!("expected first Chat attempt");
    };
    first.disconnect();

    let (second, mut commands) = worker(&app);
    let Command::Infer {
        api: InferenceApi::ChatCompletions,
        attempt: 2,
        request: Some(request),
        tail,
        ..
    } = receive(&mut commands).await
    else {
        panic!("expected a cold Chat replacement");
    };
    assert!(tail.is_empty());
    assert_eq!(
        prepared_request(&request)["stream_options"]["include_usage"],
        true
    );
    frame(&second, id, 0, Some(chunk(vec![1], "{")), vec![
        delta(json!({"role":"assistant","content":""}), Value::Null),
        delta(json!({"tool_calls":[{"index":0,"id":"transient","type":"function","function":{"name":"check","arguments":"{"}}]}), Value::Null),
    ]).await;
    assert!(matches!(
        receive(&mut commands).await,
        Command::Consumed { end: 1, .. }
    ));
    let role: Value = serde_json::from_str(&next_data(&mut stream).await).unwrap();
    let first_delta: Value = serde_json::from_str(&next_data(&mut stream).await).unwrap();
    assert_eq!(role["choices"][0]["delta"]["role"], "assistant");
    assert_eq!(
        first_delta["choices"][0]["delta"]["tool_calls"][0]["id"],
        format!("call_{}_0", id.simple())
    );
    assert!(first_delta["usage"].is_null());

    let mut finished = chunk(vec![2], "}");
    finished.finish_reason = Some("stop".into());
    frame(
        &second,
        id,
        1,
        Some(finished),
        vec![delta(
            json!({"tool_calls":[{"index":0,"function":{"arguments":"}"}}]}),
            json!("tool_calls"),
        )],
    )
    .await;
    let last_delta: Value = serde_json::from_str(&next_data(&mut stream).await).unwrap();
    assert_eq!(
        last_delta["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"],
        "}"
    );
    assert_eq!(last_delta["choices"][0]["finish_reason"], "tool_calls");
    second.disconnect();

    let (third, mut commands) = worker(&app);
    let Command::Infer {
        api: InferenceApi::ChatCompletions,
        attempt: 3,
        request: Some(request),
        tail,
        resume_output_tokens: 2,
        ..
    } = receive(&mut commands).await
    else {
        panic!("expected a Chat replacement from gateway RAM");
    };
    assert!(request.contains("include_usage"));
    assert_eq!(tail.len(), 2);
    assert_eq!(tail[0].frame.chunk.as_ref().unwrap().tokens, vec![1]);
    assert_eq!(
        tail[1]
            .frame
            .chunk
            .as_ref()
            .unwrap()
            .finish_reason
            .as_deref(),
        Some("stop")
    );
    finish(&third, id, 2, terminal("tool_calls", 2)).await;
    let usage: Value = serde_json::from_str(&next_data(&mut stream).await).unwrap();
    for event in [&role, &first_delta, &last_delta, &usage] {
        assert_eq!(event["id"], format!("chatcmpl-{}", id.simple()));
        assert_eq!(event["created"], role["created"]);
    }
    assert_eq!(usage["choices"], json!([]));
    assert_eq!(usage["usage"]["completion_tokens"], 2);
    assert_eq!(next_data(&mut stream).await, "[DONE]");
    assert!(stream.next().await.is_none());
    assert!(
        matches!(receive(&mut commands).await, Command::Completed { id: ended } if ended == id)
    );
    assert!(!app.checkpoint_keys.lock().unwrap().contains_key(&id));
}

#[tokio::test]
async fn chat_json_assembles_tools_across_recovery() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (first, mut commands) = worker(&app);
    let mut request = prompt();
    request["messages"] = json!([
        {"role":"system","content":"Follow the fixture instructions."},
        {"role":"developer","content":"Use tools as needed."},
        {"role":"user","content":"Check this."},
        {"role":"assistant","tool_calls":[{"id":"call_prior","type":"function","function":{"name":"check","arguments":"{}"}}]},
        {"role":"tool","tool_call_id":"call_prior","content":"Checked."},
        {"role":"user","content":[{"type":"text","text":"Check this again."},{"type":"image_url","image_url":{"url":"data:image/png;base64,ZmFrZQ=="}}]}
    ]);
    request["max_tokens"] = json!(64);
    let result = tokio::spawn(public_router(app.clone()).oneshot(chat_request(request)));
    let Command::Infer {
        id,
        api: InferenceApi::ChatCompletions,
        request: Some(request),
        ..
    } = receive(&mut commands).await
    else {
        panic!("expected Chat request");
    };
    let request = prepared_request(&request);
    assert_eq!(request["stream"], true);
    assert_eq!(request["max_tokens"], 64);
    assert_eq!(
        request["messages"][0],
        json!({"role":"system","content":"Follow the fixture instructions.\n\nUse tools as needed."})
    );
    assert_eq!(request["messages"][3]["tool_call_id"], "call_prior");
    frame(&first, id, 0, Some(chunk(vec![1], "{\"value\":")), vec![
        delta(json!({"tool_calls":[{"index":0,"id":"transient","type":"function","function":{"name":"check","arguments":"{\"value\":"}}]}), Value::Null),
    ]).await;
    assert!(matches!(
        receive(&mut commands).await,
        Command::Consumed { end: 1, .. }
    ));
    let timeline =
        serde_json::to_value(app.store.request_timeline(id, None).unwrap().unwrap()).unwrap();
    assert!(
        !timeline["stages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|stage| stage["label"] == "First client output")
    );
    first.disconnect();
    let (second, mut commands) = worker(&app);
    let Command::Infer {
        api: InferenceApi::ChatCompletions,
        tail,
        ..
    } = receive(&mut commands).await
    else {
        panic!("expected Chat replacement");
    };
    assert_eq!(tail.len(), 1);
    frame(
        &second,
        id,
        1,
        Some(chunk(vec![2, 3], "true}")),
        vec![delta(
            json!({"tool_calls":[{"index":0,"function":{"arguments":"true}"}}]}),
            json!("tool_calls"),
        )],
    )
    .await;
    finish(&second, id, 2, terminal("tool_calls", 3)).await;
    let response = result.await.unwrap().unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 8192).await.unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["object"], "chat.completion");
    assert_eq!(body["id"], format!("chatcmpl-{}", id.simple()));
    assert_eq!(body["choices"][0]["finish_reason"], "tool_calls");
    let message = &body["choices"][0]["message"];
    assert_eq!(message["role"], "assistant");
    assert!(message["content"].is_null());
    let tool = &message["tool_calls"][0];
    assert_eq!(tool["id"], format!("call_{}_0", id.simple()));
    assert_eq!(
        tool["function"],
        json!({"name":"check","arguments":"{\"value\":true}"})
    );
    assert_eq!(body["usage"]["total_tokens"], 15);
    let timeline =
        serde_json::to_value(app.store.request_timeline(id, None).unwrap().unwrap()).unwrap();
    let stages = timeline["stages"].as_array().unwrap();
    let stage = |label| stages.iter().find(|stage| stage["label"] == label).unwrap();
    assert_eq!(
        stage("First client output")["start_ms"],
        stage("Deliver terminal response")["end_ms"]
    );
}

#[test]
fn chat_rejects_instruction_shapes_that_cannot_round_trip() {
    let system = json!({"role":"system","content":"Initial instructions.","name":"fixture"});
    let user = json!({"role":"user","content":"Check this."});
    for (messages, param) in [
        (
            vec![system.clone(), user.clone(), system.clone()],
            "messages.2.role",
        ),
        (vec![system.clone(), system.clone(), user], "messages"),
        (vec![system], "messages"),
    ] {
        let mut request = prompt();
        request["messages"] = json!(messages);
        let original = request.clone();
        let (status, axum::Json(body)) = match crate::chat::prepare(&mut request) {
            Ok(_) => panic!("expected invalid messages"),
            Err(error) => error,
        };
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["param"], param);
        assert_eq!(request, original);
    }
}

#[tokio::test]
async fn chat_validation_errors_and_disconnects_use_shared_admission() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (_, mut commands) = worker(&app);
    let route = public_router(app.clone());
    let mut unauthenticated = chat_request(prompt());
    unauthenticated.headers_mut().remove("authorization");
    assert_eq!(
        route
            .clone()
            .oneshot(unauthenticated)
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    let mut invalid_images = prompt();
    invalid_images["messages"][0]["content"] =
        json!([{"type":"image_url","image_url":{"url":"https://example.test/a.png"}}]);
    for body in [
        invalid_images,
        json!({"model":"inferic","messages":[{"role":"user","content":"text"}],"n":2}),
        json!({"model":"inferic","messages":[{"role":"user","content":"text"}],"store":true}),
    ] {
        let reply = route.clone().oneshot(chat_request(body)).await.unwrap();
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
    }
    assert!(commands.try_recv().is_err());

    let json_reply = tokio::spawn(route.clone().oneshot(chat_request(prompt())));
    let Command::Infer { id, .. } = receive(&mut commands).await else {
        panic!("expected Chat dispatch");
    };
    json_reply.abort();
    assert!(
        matches!(receive(&mut commands).await, Command::Cancel { id: cancelled } if cancelled == id)
    );
    assert!(!app.checkpoint_keys.lock().unwrap().contains_key(&id));

    let mut request = prompt();
    request["stream"] = json!(true);
    let reply = route.oneshot(chat_request(request)).await.unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    let Command::Infer { id, .. } = receive(&mut commands).await else {
        panic!("expected Chat dispatch");
    };
    drop(reply);
    assert!(
        matches!(receive(&mut commands).await, Command::Cancel { id: cancelled } if cancelled == id)
    );
}

#[tokio::test]
async fn chat_maps_upstream_rejections_in_json_and_after_sse_headers() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (worker, mut commands) = worker(&app);
    for stream in [false, true] {
        let mut request = prompt();
        request["stream"] = json!(stream);
        let reply = tokio::spawn(public_router(app.clone()).oneshot(chat_request(request)));
        let Command::Infer { id, .. } = receive(&mut commands).await else {
            panic!("expected Chat dispatch");
        };
        deliver(
            &worker,
            id,
            WorkerEvent::Failed {
                message: CONTEXT_REJECTION.into(),
                retryable: false,
                engine_error: None,
            },
        )
        .await;
        let reply = reply.await.unwrap().unwrap();
        assert_request_headers(&reply, id);
        assert_eq!(
            reply.status(),
            if stream {
                StatusCode::OK
            } else {
                StatusCode::BAD_REQUEST
            }
        );
        let body = to_bytes(reply.into_body(), 8192).await.unwrap();
        let error: Value = if stream {
            assert!(!String::from_utf8_lossy(&body).contains("[DONE]"));
            sse_data(&body).pop().unwrap()
        } else {
            serde_json::from_slice(&body).unwrap()
        };
        assert_eq!(error["error"]["code"], "context_length_exceeded");
        assert!(
            matches!(receive(&mut commands).await, Command::Cancel { id: cancelled } if cancelled == id)
        );
    }
}

#[tokio::test]
async fn chat_preserves_structured_validation_status_and_parameter() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (worker, mut commands) = worker(&app);
    for stream in [false, true] {
        let mut body = prompt();
        body["stream"] = json!(stream);
        let reply = tokio::spawn(public_router(app.clone()).oneshot(chat_request(body)));
        let Command::Infer { id, .. } = receive(&mut commands).await else {
            panic!("expected Chat dispatch");
        };
        deliver(
            &worker,
            id,
            WorkerEvent::Failed {
                message: "Fixture validation failure".into(),
                retryable: false,
                engine_error: Some(EngineError {
                    status: 422,
                    category: Some("UnprocessableEntityError".into()),
                    param: Some("messages.0.content".into()),
                }),
            },
        )
        .await;
        let reply = reply.await.unwrap().unwrap();
        assert_request_headers(&reply, id);
        assert_eq!(
            reply.status(),
            if stream {
                StatusCode::OK
            } else {
                StatusCode::UNPROCESSABLE_ENTITY
            }
        );
        let body = to_bytes(reply.into_body(), 4096).await.unwrap();
        let event: Value = if stream {
            sse_data(&body).pop().unwrap()
        } else {
            serde_json::from_slice(&body).unwrap()
        };
        assert_eq!(
            event["error"],
            json!({
                "type":"invalid_request_error","code":"inferic_inference_failed",
                "message":"Fixture validation failure","param":"messages.0.content"
            })
        );
        assert!(
            matches!(receive(&mut commands).await, Command::Cancel { id: cancelled } if cancelled == id)
        );
    }
}
