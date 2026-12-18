mod common;

use agenz_gateways::build_adapter;
use agenz_model::{
    Caps, ChatRequest, Finish, GatewayError, GatewayKind, Message, Part, ResponseFormat, Role, ToolSpec, Usage, Value,
    json,
};
use agenz_ports::LlmAdapter;
use common::*;
use rstest::rstest;

fn adapter_with(mock: &Mock, extra: Value) -> std::sync::Arc<dyn LlmAdapter> {
    let mut config = json!({"api_key": "sk-ant-test", "url": mock.url});
    config.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    build_adapter(&decl(GatewayKind::Anthropic, config)).unwrap()
}

fn adapter(mock: &Mock) -> std::sync::Arc<dyn LlmAdapter> {
    adapter_with(mock, json!({}))
}

fn message(content: Value, stop: &str) -> Value {
    json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": "claude-sonnet-5-5",
        "content": content, "stop_reason": stop, "stop_sequence": null,
        "usage": {"input_tokens": 10, "output_tokens": 4, "cache_read_input_tokens": 5, "cache_creation_input_tokens": 0},
    })
}

fn tool_request() -> ChatRequest {
    ChatRequest {
        model: "claude-sonnet-5-5".into(),
        messages: vec![
            Message::system("You are support."),
            Message::user("Where is order A1?"),
            Message {
                role: Role::Assistant,
                parts: vec![
                    Part::Text { text: "Let me look.".into() },
                    Part::ToolCall {
                        id: "toolu_0".into(),
                        name: "lookup_order".into(),
                        arguments: json!({"id": "A0"}),
                    },
                ],
            },
            Message {
                role: Role::Tool,
                parts: vec![Part::ToolResult {
                    call_id: "toolu_0".into(),
                    content: json!({"status": "shipped"}),
                    is_error: false,
                }],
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
async fn plain_text_strips_sampling_on_current_version() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    mock.respond(Canned::json(
        200,
        message(json!([{"type": "text", "text": "Hi "}, {"type": "text", "text": "there"}]), "end_turn"),
    ));
    let mut r = ChatRequest {
        model: "claude-sonnet-5-5".into(),
        messages: vec![Message::system("Be brief."), Message::system("Be kind."), Message::user("Hi")],
        ..Default::default()
    };
    r.params.insert("temperature".into(), json!(0.2));
    r.params.insert("top_p".into(), json!(0.9));
    r.params.insert("max_tokens".into(), json!(256));
    let resp = a.chat(r, &traced_cx(), None).await.unwrap();

    assert_eq!(resp.message, Message::assistant("Hi there"));
    assert_eq!(resp.finish, Finish::Stop);
    assert_eq!(resp.usage, Some(Usage { input_tokens: 15, output_tokens: 4, cost_usd: None }));
    assert_eq!(resp.model.as_deref(), Some("claude-sonnet-5-5"));

    let rec = mock.last();
    assert_eq!(rec.path, "/v1/messages");
    assert_eq!(rec.header("x-api-key"), Some("sk-ant-test"));
    assert_eq!(rec.header("authorization"), None);
    assert_eq!(rec.header("anthropic-version"), Some("2026-10-21"));
    assert_eq!(rec.header("traceparent"), Some(TRACEPARENT));
    assert_eq!(
        rec.body,
        json!({
            "model": "claude-sonnet-5-5",
            "max_tokens": 256,
            "system": "Be brief.\n\nBe kind.",
            "messages": [{"role": "user", "content": [{"type": "text", "text": "Hi"}]}],
        })
    );
    assert_eq!(a.kind(), "anthropic");
    assert_eq!(a.caps("claude-sonnet-5-5"), Some(Caps::ALL));
    assert_eq!(a.caps("claude-2.1"), None);
}

#[tokio::test]
async fn old_version_passes_sampling_and_defaults_max_tokens() {
    let mock = Mock::start().await;
    let a =
        adapter_with(&mock, json!({"anthropic_version": "2023-06-01", "beta": ["a-1", "b-2"], "max_tokens": "1000"}));
    mock.respond(Canned::json(200, message(json!([{"type": "text", "text": "ok"}]), "max_tokens")));
    let mut r = req("claude-haiku-4-5");
    r.params.insert("temperature".into(), json!(0.2));
    let resp = a.chat(r, &cx(), None).await.unwrap();
    assert_eq!(resp.finish, Finish::Length);
    let rec = mock.last();
    assert_eq!(rec.header("anthropic-version"), Some("2023-06-01"));
    assert_eq!(rec.header("anthropic-beta"), Some("a-1,b-2"));
    assert_eq!(rec.body["temperature"], json!(0.2));
    assert_eq!(rec.body["max_tokens"], json!(1000));
}

#[tokio::test]
async fn tool_calls() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    mock.respond(Canned::json(
        200,
        message(
            json!([
                {"type": "thinking", "thinking": "", "signature": "sig"},
                {"type": "text", "text": "Checking A1."},
                {"type": "tool_use", "id": "toolu_1", "name": "lookup_order", "input": {"id": "A1"}},
            ]),
            "tool_use",
        ),
    ));
    let resp = a.chat(tool_request(), &cx(), None).await.unwrap();
    assert_eq!(resp.finish, Finish::ToolCalls);
    assert_eq!(
        resp.message.parts,
        vec![
            Part::Text { text: "Checking A1.".into() },
            Part::ToolCall { id: "toolu_1".into(), name: "lookup_order".into(), arguments: json!({"id": "A1"}) },
        ]
    );

    let body = mock.last().body;
    assert_eq!(body["max_tokens"], json!(4096));
    assert_eq!(
        body["tools"],
        json!([{"name": "lookup_order", "description": "Find an order",
                "input_schema": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]}}])
    );
    assert!(body.get("tool_choice").is_none());
    assert_eq!(
        body["messages"],
        json!([
            {"role": "user", "content": [{"type": "text", "text": "Where is order A1?"}]},
            {"role": "assistant", "content": [
                {"type": "text", "text": "Let me look."},
                {"type": "tool_use", "id": "toolu_0", "name": "lookup_order", "input": {"id": "A0"}},
            ]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_0", "content": "{\"status\":\"shipped\"}"}]},
        ])
    );
}

#[tokio::test]
async fn structured_output() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    mock.respond(Canned::json(200, message(json!([{"type": "text", "text": "{\"pass\":true}"}]), "end_turn")));
    let schema = json!({"type": "object", "properties": {"pass": {"type": "boolean"}}, "required": ["pass"], "additionalProperties": false});
    let mut r = ChatRequest {
        response_format: Some(ResponseFormat { name: "critique".into(), schema: schema.clone() }),
        ..req("claude-opus-5-5")
    };
    r.params.insert("output_config".into(), json!({"effort": "high"}));
    let resp = a.chat(r, &cx(), None).await.unwrap();
    assert_eq!(resp.message.joined_text(), "{\"pass\":true}");
    let body = mock.last().body;
    assert_eq!(body["output_config"], json!({"effort": "high", "format": {"type": "json_schema", "schema": schema}}));
    assert!(body.get("output_format").is_none() && body.get("response_format").is_none());
}

fn stream_events(blocks: Vec<Value>, stop: &str, output_tokens: u64) -> String {
    let mut events = vec![
        json!({"type": "message_start", "message": {"id": "msg_s", "type": "message", "role": "assistant", "model": "claude-opus-5-5",
            "content": [], "stop_reason": null, "stop_sequence": null, "usage": {"input_tokens": 472, "output_tokens": 2}}}),
        json!({"type": "ping"}),
    ];
    events.extend(blocks);
    events.push(json!({"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": null}, "usage": {"output_tokens": output_tokens}}));
    events.push(json!({"type": "message_stop"}));
    named_frames(&events)
}

#[tokio::test]
async fn streaming_text() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    let body = stream_events(
        vec![
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hel"}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "lo"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "brand_new_event", "index": 0}),
        ],
        "end_turn",
        9,
    );
    let (x, y) = body.split_at(101);
    mock.respond(Canned::sse(&[x, y]));
    let (sink, seen) = collector();
    let resp = a.chat(req("claude-opus-5-5"), &cx(), Some(sink)).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec!["Hel", "lo"]);
    assert_eq!(resp.message, Message::assistant("Hello"));
    assert_eq!(resp.finish, Finish::Stop);
    assert_eq!(resp.usage, Some(Usage { input_tokens: 472, output_tokens: 9, cost_usd: None }));
    assert_eq!(resp.model.as_deref(), Some("claude-opus-5-5"));
    let rec = mock.last();
    assert_eq!(rec.body["stream"], json!(true));
    assert_eq!(rec.header("accept"), Some("text/event-stream"));
}

#[tokio::test]
async fn streaming_tool_use() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    let body = stream_events(
        vec![
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "hmm"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "Looking up."}}),
            json!({"type": "content_block_stop", "index": 1}),
            json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "toolu_A", "name": "get_weather", "input": {}}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": ""}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "{\"location\": \"San Fra"}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "ncisco\"}"}}),
            json!({"type": "content_block_stop", "index": 2}),
            json!({"type": "content_block_start", "index": 3, "content_block": {"type": "tool_use", "id": "toolu_B", "name": "now", "input": {}}}),
            json!({"type": "content_block_stop", "index": 3}),
        ],
        "tool_use",
        89,
    );
    mock.respond(Canned::sse(&[&body]));
    let (sink, seen) = collector();
    let resp = a.chat(tool_request(), &cx(), Some(sink)).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec!["Looking up."]);
    assert_eq!(resp.finish, Finish::ToolCalls);
    assert_eq!(
        resp.message.parts,
        vec![
            Part::Text { text: "Looking up.".into() },
            Part::ToolCall {
                id: "toolu_A".into(),
                name: "get_weather".into(),
                arguments: json!({"location": "San Francisco"})
            },
            Part::ToolCall { id: "toolu_B".into(), name: "now".into(), arguments: json!({}) },
        ]
    );
    assert_eq!(resp.usage, Some(Usage { input_tokens: 472, output_tokens: 89, cost_usd: None }));
}

/// A stream that starts a text block, then ends with `last` (or nothing).
#[rstest]
#[case::mid_stream_error_event(
    Some(json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}})),
    Expected::Server(529, "Overloaded")
)]
#[case::truncated_stream_is_a_connection_error(None, Expected::Connection)]
#[tokio::test]
async fn stream_breaks_off(#[case] last: Option<Value>, #[case] expected: Expected) {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    let mut events = vec![
        json!({"type": "message_start", "message": {"model": "m", "content": [], "usage": {"input_tokens": 1}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "par"}}),
    ];
    events.extend(last);
    mock.respond(Canned::sse(&[&named_frames(&events)]));
    let (sink, _) = collector();
    expected.check(a.chat(req("m"), &cx(), Some(sink)).await);
}

#[tokio::test]
async fn api_key_is_required() {
    let e = build_adapter(&decl(GatewayKind::Anthropic, json!({}))).err().unwrap();
    assert!(matches!(&e, GatewayError::Config(m) if m.contains("api_key") && m.contains("ANTHROPIC_API_KEY")), "{e}");
}

error_battery_tests!(errors_cancellation_and_deadlines, |mock: &Mock| {
    (adapter(mock), "claude-sonnet-5-5", anthropic_error, anthropic_partial())
});
