use super::*;
use inferic_protocol::InferenceApi;

fn request(path: &str, body: Value) -> Request<Body> {
    Request::post(path)
        .header("content-type", "application/json")
        .header("x-api-key", TOKEN)
        .header("anthropic-version", "2023-06-01")
        .body(Body::from(body.to_string()))
        .unwrap()
}

fn prompt() -> Value {
    json!({
        "model": "inferic",
        "max_tokens": 64,
        "messages": [{"role": "user", "content": "Check the fixture"}],
    })
}

#[tokio::test]
async fn messages_reject_inline_system_roles_with_a_client_retry_error() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (_, mut commands) = worker(&app);
    let router = public_router(app);
    for path in ["/v1/messages", "/v1/messages/count_tokens"] {
        let mut body = prompt();
        body["system"] = json!([{"type":"text","text":"Static fixture instructions"}]);
        body["messages"].as_array_mut().unwrap().push(json!({
            "role":"system","content":[{"type":"text","text":"Fixture reminder"}]
        }));
        let reply = router.clone().oneshot(request(path, body)).await.unwrap();
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
        let request_id = reply.headers()["request-id"].to_str().unwrap().to_owned();
        assert_request_headers(&reply, Uuid::try_parse(&request_id).unwrap());
        let body = to_bytes(reply.into_body(), 1024).await.unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"type":"error","request_id":request_id,"error":{
                "type":"invalid_request_error",
                "message":"messages.1.role: Input should be 'user' or 'assistant'"
            }})
        );
    }
    assert!(matches!(
        commands.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn messages_identifies_unsupported_features_before_worker_admission() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (_, mut commands) = worker(&app);
    let router = public_router(app.clone());
    let mut reference = prompt();
    reference["messages"][0]["content"] = json!([{
        "type":"tool_result","tool_use_id":"toolu_fixture","content":[
            {"type":"text","text":"fixture"},
            {"type":"tool_reference","tool_name":"fixture_tool"}
        ]
    }]);
    let mut compacted = prompt();
    compacted["messages"].as_array_mut().unwrap().insert(
        0,
        json!({
            "role":"assistant","content":[{"type":"compaction","content":"fixture summary"}]
        }),
    );
    let mut server_tool = prompt();
    server_tool["tools"] = json!([
        {"type":"custom","name":"read","input_schema":{"type":"object"}},
        {"type":"web_search_20250305","name":"web_search"}
    ]);
    for (body, expected) in [
        (
            reference,
            "messages.0.content.0.content.1: Tool Search tool_reference blocks are not supported.",
        ),
        (
            compacted,
            "messages.0.content.0: unsupported Messages content block 'compaction'",
        ),
        (
            server_tool,
            "tools.1.type: Input tag 'web_search_20250305' is not supported. Use a client tool with an input_schema.",
        ),
    ] {
        for path in ["/v1/messages", "/v1/messages/count_tokens"] {
            let reply = router
                .clone()
                .oneshot(request(path, body.clone()))
                .await
                .unwrap();
            assert_eq!(reply.status(), StatusCode::BAD_REQUEST);
            let body = to_bytes(reply.into_body(), 1024).await.unwrap();
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap()["error"]["message"],
                expected
            );
        }
    }
    assert_eq!(app.demand.load(Ordering::Acquire), 0);
    assert!(matches!(
        commands.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn messages_context_overflow_uses_the_client_error_shape() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (worker, mut commands) = worker(&app);
    let router = public_router(app);
    for stream in [false, true] {
        let mut body = prompt();
        body["stream"] = json!(stream);
        let response = tokio::spawn(router.clone().oneshot(request("/v1/messages", body)));
        let Command::Infer { id, .. } = receive(&mut commands).await else {
            panic!("expected worker request");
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
        let response = response.await.unwrap().unwrap();
        assert_request_headers(&response, id);
        assert_eq!(
            response.status(),
            if stream {
                StatusCode::OK
            } else {
                StatusCode::BAD_REQUEST
            }
        );
        let body = to_bytes(response.into_body(), 4096).await.unwrap();
        let text = std::str::from_utf8(&body).unwrap();
        let event = if stream {
            text.lines()
                .find_map(|line| line.strip_prefix("data: "))
                .unwrap()
        } else {
            text
        };
        let event: Value = serde_json::from_str(event).unwrap();
        assert_eq!(event["request_id"], id.simple().to_string());
        assert_eq!(event["error"]["type"], "invalid_request_error");
        assert_eq!(
            event["error"]["message"],
            format!("prompt is too long: {CONTEXT_REJECTION}")
        );
        assert!(
            matches!(receive(&mut commands).await, Command::Cancel { id: cancelled } if cancelled == id)
        );
    }
}

#[tokio::test]
async fn count_tokens_preserves_the_structured_rate_limit() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (worker, mut commands) = worker(&app);
    let reply =
        tokio::spawn(public_router(app).oneshot(request("/v1/messages/count_tokens", prompt())));
    let Command::Infer {
        id,
        api: InferenceApi::CountTokens,
        ..
    } = receive(&mut commands).await
    else {
        panic!("expected token counting");
    };
    deliver(
        &worker,
        id,
        WorkerEvent::Failed {
            message: "Fixture rate limit".into(),
            retryable: false,
            engine_error: Some(EngineError {
                status: 429,
                category: Some("rate_limit_error".into()),
                param: None,
            }),
        },
    )
    .await;
    let reply = reply.await.unwrap().unwrap();
    assert_request_headers(&reply, id);
    assert_eq!(reply.status(), StatusCode::TOO_MANY_REQUESTS);
    let body = to_bytes(reply.into_body(), 1024).await.unwrap();
    let event: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(event["error"]["type"], "rate_limit_error");
    assert_eq!(event["request_id"], id.simple().to_string());
}

#[tokio::test]
async fn count_tokens_uses_the_worker_without_a_generation_checkpoint() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (worker, mut commands) = worker(&app);
    let reply =
        tokio::spawn(public_router(app).oneshot(request("/v1/messages/count_tokens", prompt())));
    let Command::Infer {
        id,
        api: InferenceApi::CountTokens,
        prefix_frames,
        tail,
        ..
    } = receive(&mut commands).await
    else {
        panic!("expected model tokenization");
    };
    assert_eq!(prefix_frames, 0);
    assert!(tail.is_empty());
    frame(
        &worker,
        id,
        0,
        None,
        vec![json!({"type":"inferic.messages.counted","input_tokens":37})],
    )
    .await;
    let reply = reply.await.unwrap().unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    assert_request_headers(&reply, id);
    let body = to_bytes(reply.into_body(), 1024).await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap(),
        json!({"input_tokens":37})
    );
    assert!(
        matches!(receive(&mut commands).await, Command::Completed { id: completed } if completed == id)
    );
}

#[tokio::test]
async fn messages_recover_a_partial_tool_call_and_keep_checkpoint_events_private() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (first, mut first_commands) = worker(&app);
    let mut body = prompt();
    body["stream"] = json!(true);
    body["tools"] = json!([{"name":"check", "input_schema":{"type":"object"}}]);
    let reply = public_router(app.clone())
        .oneshot(request("/v1/messages", body))
        .await
        .unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    let Command::Infer {
        id,
        api: InferenceApi::Messages,
        request,
        ..
    } = receive(&mut first_commands).await
    else {
        panic!("expected Messages");
    };
    assert_eq!(
        prepared_request(&request.unwrap())["tools"][0]["name"],
        "check"
    );
    frame(&first, id, 0, Some(chunk(vec![1], "{")), vec![
        json!({"type":"message_start", "message":{"id":"fixture","type":"message","role":"assistant","content":[]}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"fixture-tool","name":"check","input":{}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{"}}),
    ]).await;
    assert!(matches!(
        receive(&mut first_commands).await,
        Command::Consumed { end: 1, .. }
    ));
    first.disconnect();

    let (second, mut commands) = worker(&app);
    let Command::Infer {
        id: recovered,
        api: InferenceApi::Messages,
        attempt: 2,
        tail,
        ..
    } = receive(&mut commands).await
    else {
        panic!("expected Messages recovery");
    };
    assert_eq!(recovered, id);
    assert_eq!(tail.len(), 1);
    frame(&second, id, 1, Some(chunk(vec![2], "}")), vec![
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"}"}}),
    ]).await;
    frame(&second, id, 2, None, vec![
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"input_tokens":8,"output_tokens":2}}),
        json!({"type":"inferic.messages.completed","stop_reason":"tool_use","usage":{"input_tokens":8,"output_tokens":2}}),
    ]).await;
    let body = to_bytes(reply.into_body(), 16_384).await.unwrap();
    let text = std::str::from_utf8(&body).unwrap();
    assert_eq!(text.matches("event: message_start").count(), 1);
    assert_eq!(text.matches("event: content_block_delta").count(), 2);
    assert_eq!(text.matches("event: message_stop").count(), 1);
    assert!(!text.contains("inferic.messages"));
}

#[tokio::test]
async fn messages_cancel_on_disconnect_and_reject_external_images() {
    let dir = TestDir::new();
    let app = app(&dir);
    let (_, mut commands) = worker(&app);
    let router = public_router(app);
    let mut external = prompt();
    external["messages"][0]["content"] =
        json!([{"type":"image","source":{"type":"url","url":"https://example.invalid/image.png"}}]);
    let denied = router
        .clone()
        .oneshot(request("/v1/messages", external))
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::BAD_REQUEST);
    let body = to_bytes(denied.into_body(), 1024).await.unwrap();
    let error = serde_json::from_slice::<Value>(&body).unwrap();
    assert_eq!(
        error["error"]["message"],
        "messages.0.content.0: image must contain inline base64 PNG, JPEG, WEBP, or GIF data"
    );
    let mut body = prompt();
    body["stream"] = json!(true);
    let reply = router.oneshot(request("/v1/messages", body)).await.unwrap();
    let Command::Infer { id, .. } = receive(&mut commands).await else {
        panic!("expected Messages");
    };
    drop(reply);
    assert!(
        matches!(receive(&mut commands).await, Command::Cancel { id: cancelled } if id == cancelled)
    );
}
