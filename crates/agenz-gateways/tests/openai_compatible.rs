mod common;

use agenz_gateways::build_adapter;
use agenz_model::{
    AdapterKind, Caps, ChatRequest, Finish, GatewayError, Message, Part, ResponseFormat, Role, ToolSpec, Usage, Value,
    json,
};
use agenz_ports::LlmAdapter;
use common::*;
use rstest::rstest;

fn adapter(mock: &Mock) -> std::sync::Arc<dyn LlmAdapter> {
    build_adapter(&decl(
        AdapterKind::OpenaiCompatible,
        json!({
            "base_url": format!("{}/v1/", mock.url),
            "api_key": "sk-test",
            "organization": "org-1",
            "headers": {"x-extra": "yes"},
        }),
    ))
    .unwrap()
}

fn completion(message: Value, finish: &str) -> Value {
    json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "model": "gpt-4.1-2025-04-14",
        "choices": [{"index": 0, "message": message, "finish_reason": finish}],
        "usage": {"prompt_tokens": 12, "completion_tokens": 3, "total_tokens": 15},
    })
}

fn tool_request() -> ChatRequest {
    ChatRequest {
        model: "gpt-4.1".into(),
        messages: vec![
            Message::system("You are support."),
            Message::user("Where is order A1?"),
            Message {
                role: Role::Assistant,
                parts: vec![Part::ToolCall {
                    id: "call_0".into(),
                    name: "lookup_order".into(),
                    arguments: json!({"id": "A0"}),
                }],
            },
            Message {
                role: Role::Tool,
                parts: vec![Part::ToolResult { call_id: "call_0".into(), content: json!("not found"), is_error: true }],
            },
        ],
        tools: vec![ToolSpec {
            name: "lookup_order".into(),
            description: Some("Find an order".into()),
            input_schema: json!({"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}),
        }],
        ..Default::default()
    }
}

#[tokio::test]
async fn plain_text() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    mock.respond(Canned::json(200, completion(json!({"role": "assistant", "content": "Hello!"}), "stop")));
    let mut r = ChatRequest {
        model: "gpt-4.1".into(),
        messages: vec![Message::system("Be brief."), Message::user("Hi")],
        ..Default::default()
    };
    r.params.insert("temperature".into(), json!(0.2));
    r.params.insert("max_tokens".into(), json!(100));
    r.params.insert("model".into(), json!("ignored"));
    let resp = a.chat(r, &traced_cx(), None).await.unwrap();

    assert_eq!(resp.message, Message::assistant("Hello!"));
    assert_eq!(resp.finish, Finish::Stop);
    assert_eq!(resp.usage, Some(Usage { input_tokens: 12, output_tokens: 3, cost_usd: None }));
    assert_eq!(resp.model.as_deref(), Some("gpt-4.1-2025-04-14"));

    let rec = mock.last();
    assert_eq!(rec.method, "POST");
    assert_eq!(rec.path, "/v1/chat/completions");
    assert_eq!(rec.header("authorization"), Some("Bearer sk-test"));
    assert_eq!(rec.header("openai-organization"), Some("org-1"));
    assert_eq!(rec.header("x-extra"), Some("yes"));
    assert_eq!(rec.header("traceparent"), Some(TRACEPARENT));
    assert_eq!(rec.header("content-type"), Some("application/json"));
    assert_eq!(
        rec.body,
        json!({
            "model": "gpt-4.1",
            "messages": [{"role": "system", "content": "Be brief."}, {"role": "user", "content": "Hi"}],
            "temperature": 0.2,
            "max_tokens": 100,
        })
    );
    assert_eq!(a.kind(), "openai_compatible");
    assert_eq!(a.caps("gpt-4.1"), Some(Caps::ALL));
    assert_eq!(a.caps("my-local-llama"), None);
}

#[tokio::test]
async fn tool_calls() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    mock.respond(Canned::json(
        200,
        completion(
            json!({"role": "assistant", "content": null, "tool_calls": [
                {"id": "call_1", "type": "function", "function": {"name": "lookup_order", "arguments": "{\"id\":\"A1\"}"}},
                {"id": "call_2", "type": "function", "function": {"name": "lookup_order", "arguments": "{bad json"}},
            ]}),
            "tool_calls",
        ),
    ));
    let resp = a.chat(tool_request(), &cx(), None).await.unwrap();
    assert_eq!(resp.finish, Finish::ToolCalls);
    assert_eq!(
        resp.message.parts,
        vec![
            Part::ToolCall { id: "call_1".into(), name: "lookup_order".into(), arguments: json!({"id": "A1"}) },
            Part::ToolCall { id: "call_2".into(), name: "lookup_order".into(), arguments: json!("{bad json") },
        ]
    );

    let body = mock.last().body;
    assert_eq!(
        body["tools"],
        json!([{"type": "function", "function": {
            "name": "lookup_order",
            "description": "Find an order",
            "parameters": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]},
        }}])
    );
    assert_eq!(
        body["messages"][2],
        json!({"role": "assistant", "content": null, "tool_calls": [
            {"id": "call_0", "type": "function", "function": {"name": "lookup_order", "arguments": "{\"id\":\"A0\"}"}}
        ]})
    );
    assert_eq!(body["messages"][3], json!({"role": "tool", "tool_call_id": "call_0", "content": "Error: not found"}));
    assert!(body.get("tool_choice").is_none());
}

#[tokio::test]
async fn structured_output() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    mock.respond(Canned::json(200, completion(json!({"role": "assistant", "content": "{\"pass\":true}"}), "stop")));
    let schema = json!({"type": "object", "properties": {"pass": {"type": "boolean"}}, "required": ["pass"], "additionalProperties": false});
    let r = ChatRequest {
        response_format: Some(ResponseFormat { name: "critique".into(), schema: schema.clone() }),
        ..req("gpt-4.1")
    };
    let resp = a.chat(r, &cx(), None).await.unwrap();
    assert_eq!(resp.message.joined_text(), "{\"pass\":true}");
    assert_eq!(
        mock.last().body["response_format"],
        json!({"type": "json_schema", "json_schema": {"name": "critique", "schema": schema, "strict": true}})
    );
}

#[tokio::test]
async fn streaming_text_with_usage() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    let chunk = |delta: Value, finish: Value| json!({"id": "c", "object": "chat.completion.chunk", "model": "gpt-4.1", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}], "usage": null});
    let body = data_frames(&[
        chunk(json!({"role": "assistant", "content": ""}), Value::Null),
        chunk(json!({"content": "Hel"}), Value::Null),
        chunk(json!({"content": "lo"}), Value::Null),
        chunk(json!({}), json!("stop")),
        json!({"id": "c", "object": "chat.completion.chunk", "model": "gpt-4.1", "choices": [], "usage": {"prompt_tokens": 20, "completion_tokens": 2, "total_tokens": 22}}),
    ]) + "data: [DONE]\n\n";
    // Split mid-frame to exercise the SSE parser.
    let (x, y) = body.split_at(37);
    mock.respond(Canned::sse(&[x, y]));
    let (sink, seen) = collector();
    let resp = a.chat(req("gpt-4.1"), &cx(), Some(sink)).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec!["Hel", "lo"]);
    assert_eq!(resp.message, Message::assistant("Hello"));
    assert_eq!(resp.finish, Finish::Stop);
    assert_eq!(resp.usage, Some(Usage { input_tokens: 20, output_tokens: 2, cost_usd: None }));

    let rec = mock.last();
    assert_eq!(rec.header("accept"), Some("text/event-stream"));
    assert_eq!(rec.body["stream"], json!(true));
    assert_eq!(rec.body["stream_options"], json!({"include_usage": true}));
}

#[tokio::test]
async fn streaming_tool_call_deltas() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    let chunk = |delta: Value, finish: Value| json!({"model": "gpt-4.1", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
    let body = data_frames(&[
        chunk(json!({"role": "assistant", "content": "Checking."}), Value::Null),
        chunk(
            json!({"tool_calls": [{"index": 0, "id": "call_a", "type": "function", "function": {"name": "lookup_order", "arguments": ""}}]}),
            Value::Null,
        ),
        chunk(json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"id\":"}}]}), Value::Null),
        chunk(
            json!({"tool_calls": [{"index": 1, "id": "call_b", "type": "function", "function": {"name": "refund", "arguments": "{}"}}]}),
            Value::Null,
        ),
        chunk(json!({"tool_calls": [{"index": 0, "function": {"arguments": "\"A1\"}"}}]}), Value::Null),
        chunk(json!({}), json!("tool_calls")),
    ]) + "data: [DONE]\n\n";
    mock.respond(Canned::sse(&[&body]));
    let (sink, seen) = collector();
    let resp = a.chat(tool_request(), &cx(), Some(sink)).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec!["Checking."]);
    assert_eq!(resp.finish, Finish::ToolCalls);
    assert_eq!(
        resp.message.parts,
        vec![
            Part::Text { text: "Checking.".into() },
            Part::ToolCall { id: "call_a".into(), name: "lookup_order".into(), arguments: json!({"id": "A1"}) },
            Part::ToolCall { id: "call_b".into(), name: "refund".into(), arguments: json!({}) },
        ]
    );
    assert_eq!(resp.usage, None);
}

#[tokio::test]
async fn stream_requested_but_json_returned() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    mock.respond(Canned::json(200, completion(json!({"role": "assistant", "content": "whole"}), "stop")));
    let (sink, seen) = collector();
    let resp = a.chat(req("m"), &cx(), Some(sink)).await.unwrap();
    assert_eq!(resp.message.joined_text(), "whole");
    assert_eq!(*seen.lock().unwrap(), vec!["whole"]);
}

#[tokio::test]
async fn truncated_stream_is_a_connection_error() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    let body = data_frames(&[json!({"choices": [{"index": 0, "delta": {"content": "par"}, "finish_reason": null}]})]);
    mock.respond(Canned::sse(&[&body]));
    let (sink, _) = collector();
    let err = a.chat(req("m"), &cx(), Some(sink)).await.unwrap_err();
    assert!(matches!(err, GatewayError::Connection(_)), "{err:?}");
    assert!(err.retryable());
}

#[tokio::test]
async fn invalid_json_is_a_decode_error() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    mock.respond(Canned::text(200, "<html>oops</html>"));
    assert!(matches!(a.chat(req("m"), &cx(), None).await, Err(GatewayError::Decode(_))));
}

#[tokio::test]
async fn connection_refused() {
    let a = build_adapter(&decl(AdapterKind::OpenaiCompatible, json!({"base_url": "http://127.0.0.1:1/v1"}))).unwrap();
    let err = a.chat(req("m"), &cx(), None).await.unwrap_err();
    assert!(matches!(err, GatewayError::Connection(_)), "{err:?}");
}

#[rstest]
#[case::missing_base_url(json!({}), "base_url")]
#[case::base_url_without_scheme(json!({"base_url": "localhost:8000"}), "http(s) URL")]
#[case::invalid_header_name(json!({"base_url": "http://x", "headers": {"bad header": "v"}}), "bad header")]
fn config_errors(#[case] config: Value, #[case] expected: &str) {
    let e = build_adapter(&decl(AdapterKind::OpenaiCompatible, config)).err().unwrap();
    assert!(matches!(e, GatewayError::Config(_)), "{e:?}");
    assert!(e.to_string().contains(expected), "{e}");
}

#[tokio::test]
async fn no_api_key_sends_no_authorization() {
    let mock = Mock::start().await;
    let a = build_adapter(&decl(AdapterKind::OpenaiCompatible, json!({"base_url": mock.url, "stream_usage": "false"})))
        .unwrap();
    mock.respond(Canned::json(200, completion(json!({"content": "x"}), "stop")));
    let (sink, _) = collector();
    a.chat(req("m"), &cx(), Some(sink)).await.unwrap();
    let rec = mock.last();
    assert_eq!(rec.path, "/chat/completions");
    assert_eq!(rec.header("authorization"), None);
    assert!(rec.body.get("stream_options").is_none());
}

error_battery_tests!(errors_cancellation_and_deadlines, |mock: &Mock| {
    (adapter(mock), "gpt-4.1", openai_error, openai_partial())
});
