use super::*;
use crate::responses::prepare;

#[test]
#[ignore = "requires INFERIC_QWEN_ENCODER pointing to the pinned Qwen4 encoder"]
fn client_requests_render_with_pinned_qwen_encoder() {
    use std::{
        io::Write,
        path::Path,
        process::{Command, Stdio},
    };

    let mut compacted = json!({
        "model":"inferic","stream":true,"instructions":"Base fixture instructions",
        "input":[
            {"type":"message","role":"developer","content":[{"type":"input_text","text":"Compacted fixture summary"}]},
            {"type":"message","role":"user","content":[{"type":"input_text","text":"Continue the fixture"}]},
            {"type":"function_call","call_id":"call_fixture","name":"read","arguments":"{\"path\":\"fixture.txt\"}"},
            {"type":"function_call_output","call_id":"call_fixture","output":"Retained tool result"}
        ]
    });
    prepare(&mut compacted).unwrap();
    let mut chat = json!({
        "model":"inferic","stream":true,"messages":[
            {"role":"system","content":"Initial fixture rules"},
            {"role":"developer","content":"Second fixture rule"},
            {"role":"user","content":"OpenCode fixture question"},
            {"role":"assistant","tool_calls":[{"id":"call_open","type":"function","function":{"name":"read","arguments":"{}"}}]},
            {"role":"tool","tool_call_id":"call_open","content":"OpenCode retained result"},
            {"role":"user","content":"Resume OpenCode fixture"}
        ]
    });
    crate::chat::prepare(&mut chat).unwrap();
    let mut claude = json!({
        "model":"inferic","stream":true,"max_tokens":64,"system":"Claude fixture instructions",
        "messages":[{"role":"user","content":[
            {"type":"text","text":"Claude fixture question"},
            {"type":"text","text":"Claude retry reminder"}
        ]},{
            "role":"assistant","content":[{"type":"tool_use","id":"toolu_fixture","name":"Read","input":{}}]
        },{
            "role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_fixture",
                "content":[{"type":"text","text":"Claude retained result"}]}]
        },{
            "role":"user","content":"Resume Claude fixture"
        }]
    });
    crate::anthropic::prepare(&mut claude, false).unwrap();
    let python = std::env::var_os("INFERIC_TEST_PYTHON").unwrap_or_else(|| "python3".into());
    let encoder = std::env::var_os("INFERIC_QWEN_ENCODER").expect("set INFERIC_QWEN_ENCODER");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/qwen_template.py");
    let mut child = Command::new(python)
        .arg(script)
        .arg(encoder)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    serde_json::to_writer(
        &mut stdin,
        &json!({
            "compacted_responses":compacted,"chat":chat,"claude_retry":claude
        }),
    )
    .unwrap();
    stdin.flush().unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());
}

#[test]
fn responses_prepares_leading_instructions_without_rewriting_history() {
    let tail = json!([
        {"role":"user","content":[{"type":"input_image","image_url":"data:image/png;base64,AAAA"}]},
        {"type":"function_call","call_id":"call_fixture","name":"read","arguments":"{}"},
        {"type":"function_call_output","call_id":"call_fixture","output":"fixture output"},
        {"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"fixture"}]}
    ]);
    let mut input = vec![
        json!({"type":"message","id":"msg_fixture","role":"developer","content":[
            {"type":"input_text","text":"Project instructions"},
            {"type":"input_text","text":"Additional details"}
        ]}),
        json!({"role":"developer","content":"Workspace instructions","status":"completed"}),
    ];
    input.extend(tail.as_array().unwrap().iter().cloned());
    let mut request = json!({
        "model":"inferic","stream":true,"instructions":"Base instructions","input":input
    });
    assert_eq!(
        prepare(&mut request).unwrap(),
        Some(json!("Base instructions"))
    );
    assert_eq!(
        request["instructions"],
        "Base instructions\n\nProject instructions\nAdditional details\n\nWorkspace instructions"
    );
    assert_eq!(request["input"], tail);
    assert_eq!(prepare(&mut request).unwrap(), None);
}

#[test]
fn responses_rejects_instruction_shapes_that_cannot_round_trip() {
    let user = json!({"role":"user","content":"fixture"});
    let cases = [
        (
            vec![user.clone(), json!({"role":"developer","content":"late"})],
            "input.1.role",
        ),
        (
            vec![
                json!({"role":"system","content":"first"}),
                json!({"role":"developer","content":"second"}),
                user.clone(),
            ],
            "input.1.role",
        ),
        (
            vec![
                json!({"role":"developer","content":[{"type":"input_text","text":"fixture","prompt_cache_breakpoint":{"mode":"explicit"}}]}),
                user,
            ],
            "input.0.content.0",
        ),
    ];
    for (input, param) in cases {
        let mut request = json!({"model":"inferic","stream":true,"input":input});
        let original = request.clone();
        let (status, axum::Json(body)) = prepare(&mut request).unwrap_err();
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["type"], "invalid_request_error");
        assert_eq!(body["error"]["param"], param);
        assert_eq!(request, original);
    }
}

#[test]
fn responses_returns_indexed_tool_and_missing_user_errors() {
    let user = json!({"role":"user","content":"fixture"});
    let cases = [
        (
            json!([{"role":"assistant","content":"fixture"}]),
            json!([]),
            "input",
        ),
        (
            json!([user.clone()]),
            json!([{"type":"web_search"}]),
            "tools.0.type",
        ),
        (
            json!([user]),
            json!([{"type":"namespace","tools":[{"type":"function"},{"type":"web_search"}]}]),
            "tools.0.tools.1.type",
        ),
    ];
    for (input, tools, param) in cases {
        let mut request = json!({"model":"inferic","stream":true,"input":input,"tools":tools});
        let (status, axum::Json(body)) = prepare(&mut request).unwrap_err();
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(body["error"]["param"], param);
        assert_eq!(body["error"]["type"], "invalid_request_error");
    }
}

#[tokio::test]
async fn responses_echoes_the_public_instructions_after_normalization() {
    let dir = TestDir::new();
    let app = app(&dir);
    let router = public_router(app.clone());
    let (worker, mut commands) = worker(&app);
    let request = Request::post("/v1/responses")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::from(json!({
            "model":"inferic","stream":true,"instructions":"Base",
            "input":[{"role":"developer","content":"Fixture guide"},{"role":"user","content":"Say hello."}]
        }).to_string()))
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let Command::Infer {
        id,
        request: Some(request),
        ..
    } = receive(&mut commands).await
    else {
        panic!("expected normalized request");
    };
    let request = prepared_request(&request);
    assert_eq!(request["instructions"], "Base\n\nFixture guide");
    frame(&worker, id, 0, None, vec![json!({
        "type":"response.completed","response":{"id":"fixture","instructions":request["instructions"],"output":[]}
    })]).await;
    let body = to_bytes(response.into_body(), 8192).await.unwrap();
    let text = std::str::from_utf8(&body).unwrap();
    let event: Value = serde_json::from_str(
        text.lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(event["response"]["instructions"], "Base");
}
