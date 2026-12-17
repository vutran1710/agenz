mod common;

use agenz_gateways::build_adapter;
use agenz_model::{
    AdapterKind, Caps, ChatRequest, Finish, GatewayError, Message, Part, ResponseFormat, ToolSpec, Usage, Value, json,
};
use agenz_ports::LlmAdapter;
use common::*;
use rstest::rstest;

fn adapter(mock: &Mock, provider: &str, extra: Value) -> std::sync::Arc<dyn LlmAdapter> {
    let mut config = json!({
        "account_id": "acct123",
        "gateway_id": "support-prod",
        "provider": provider,
        "api_key": "provider-key",
        "base_url": format!("{}/v1", mock.url),
    });
    config.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    build_adapter(&decl(AdapterKind::CloudflareAiGateway, config)).unwrap()
}

fn anthropic_message(content: Value, stop: &str) -> Value {
    json!({"id": "msg_1", "type": "message", "role": "assistant", "model": "claude-sonnet-5-5", "content": content,
           "stop_reason": stop, "usage": {"input_tokens": 11, "output_tokens": 6}})
}

fn completion(message: Value, finish: &str, usage: Value) -> Value {
    json!({"id": "c1", "model": "gpt-5-mini", "choices": [{"index": 0, "message": message, "finish_reason": finish}], "usage": usage})
}

fn tools() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "lookup_order".into(),
        description: None,
        input_schema: json!({"type": "object", "properties": {"id": {"type": "string"}}}),
    }]
}

#[tokio::test]
async fn anthropic_provider_with_gateway_headers() {
    let mock = Mock::start().await;
    let a = adapter(
        &mock,
        "anthropic",
        json!({
            "gateway_token": "cf-token",
            "cache_ttl": "3600",
            "skip_cache": false,
            "cache_key": "k1",
            "metadata": {"team": "AI", "user": 12345, "test": true},
            "request_timeout_ms": 30000,
            "byok_alias": "prod",
            "collect_log": "true",
        }),
    );
    mock.respond(Canned::json(
        200,
        anthropic_message(json!([{"type": "text", "text": "Hello from Claude"}]), "end_turn"),
    ));
    let mut r = ChatRequest { messages: vec![Message::system("sys"), Message::user("hi")], ..req("claude-sonnet-5-5") };
    r.params.insert("temperature".into(), json!(0.2));
    r.params.insert("max_tokens".into(), json!(2048));
    let resp = a.chat(r, &traced_cx(), None).await.unwrap();
    assert_eq!(resp.message, Message::assistant("Hello from Claude"));
    assert_eq!(resp.usage, Some(Usage { input_tokens: 11, output_tokens: 6, cost_usd: None }));

    let rec = mock.last();
    assert_eq!(rec.path, "/v1/acct123/support-prod/anthropic/v1/messages");
    assert_eq!(rec.header("x-api-key"), Some("provider-key"));
    assert_eq!(rec.header("authorization"), None);
    assert_eq!(rec.header("anthropic-version"), Some("2026-10-21"));
    assert_eq!(rec.header("cf-aig-authorization"), Some("Bearer cf-token"));
    assert_eq!(rec.header("cf-aig-cache-ttl"), Some("3600"));
    assert_eq!(rec.header("cf-aig-skip-cache"), Some("false"));
    assert_eq!(rec.header("cf-aig-cache-key"), Some("k1"));
    let meta: Value = serde_json::from_str(rec.header("cf-aig-metadata").unwrap()).unwrap();
    assert_eq!(meta, json!({"team": "AI", "user": 12345, "test": true}));
    assert_eq!(rec.header("cf-aig-request-timeout"), Some("30000"));
    assert_eq!(rec.header("cf-aig-byok-alias"), Some("prod"));
    assert_eq!(rec.header("cf-aig-collect-log"), Some("true"));
    assert_eq!(rec.header("traceparent"), Some(TRACEPARENT));
    assert_eq!(
        rec.body,
        json!({"model": "claude-sonnet-5-5", "max_tokens": 2048, "system": "sys",
               "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]})
    );
    assert_eq!(a.kind(), "cloudflare_ai_gateway");
    assert_eq!(a.caps("claude-sonnet-5-5"), Some(Caps::ALL));
    assert_eq!(a.caps("gpt-4.1"), None);
}

#[tokio::test]
async fn anthropic_provider_tools_structured_and_streaming() {
    let mock = Mock::start().await;
    let a = adapter(&mock, "anthropic", json!({}));

    // Tool calls.
    mock.respond(Canned::json(
        200,
        anthropic_message(
            json!([{"type": "tool_use", "id": "toolu_1", "name": "lookup_order", "input": {"id": "A1"}}]),
            "tool_use",
        ),
    ));
    let resp = a.chat(ChatRequest { tools: tools(), ..req("claude-sonnet-5-5") }, &cx(), None).await.unwrap();
    assert_eq!(resp.finish, Finish::ToolCalls);
    assert_eq!(resp.message.tool_calls(), vec![("toolu_1", "lookup_order", &json!({"id": "A1"}))]);
    assert_eq!(mock.last().body["tools"][0]["input_schema"]["type"], json!("object"));

    // Structured output.
    mock.respond(Canned::json(200, anthropic_message(json!([{"type": "text", "text": "{\"a\":1}"}]), "end_turn")));
    let schema = json!({"type": "object", "properties": {"a": {"type": "integer"}}, "required": ["a"], "additionalProperties": false});
    let r = ChatRequest {
        response_format: Some(ResponseFormat { name: "x".into(), schema: schema.clone() }),
        ..req("claude-sonnet-5-5")
    };
    a.chat(r, &cx(), None).await.unwrap();
    assert_eq!(mock.last().body["output_config"], json!({"format": {"type": "json_schema", "schema": schema}}));

    // Streaming text + tool deltas.
    let body = named_frames(&[
        json!({"type": "message_start", "message": {"model": "claude-sonnet-5-5", "content": [], "usage": {"input_tokens": 7, "output_tokens": 1}}}),
        json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "One sec."}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "toolu_2", "name": "lookup_order", "input": {}}}),
        json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{\"id\":"}}),
        json!({"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "\"B2\"}"}}),
        json!({"type": "content_block_stop", "index": 1}),
        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 30}}),
        json!({"type": "message_stop"}),
    ]);
    mock.respond(Canned::sse(&[&body]));
    let (sink, seen) = collector();
    let resp = a.chat(ChatRequest { tools: tools(), ..req("claude-sonnet-5-5") }, &cx(), Some(sink)).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec!["One sec."]);
    assert_eq!(
        resp.message.parts,
        vec![
            Part::Text { text: "One sec.".into() },
            Part::ToolCall { id: "toolu_2".into(), name: "lookup_order".into(), arguments: json!({"id": "B2"}) },
        ]
    );
    assert_eq!(resp.usage, Some(Usage { input_tokens: 7, output_tokens: 30, cost_usd: None }));
}

#[tokio::test]
async fn openai_provider() {
    let mock = Mock::start().await;
    let a = adapter(&mock, "openai", json!({}));
    mock.respond(Canned::json(
        200,
        completion(
            json!({"role": "assistant", "content": null, "tool_calls": [
                {"id": "call_1", "type": "function", "function": {"name": "lookup_order", "arguments": "{\"id\":\"A1\"}"}}]}),
            "tool_calls",
            json!({"prompt_tokens": 9, "completion_tokens": 8}),
        ),
    ));
    let mut r = ChatRequest { tools: tools(), ..req("gpt-5-mini") };
    r.params.insert("max_tokens".into(), json!(500));
    let resp = a.chat(r, &cx(), None).await.unwrap();
    assert_eq!(resp.finish, Finish::ToolCalls);
    assert_eq!(resp.message.tool_calls(), vec![("call_1", "lookup_order", &json!({"id": "A1"}))]);
    let rec = mock.last();
    assert_eq!(rec.path, "/v1/acct123/support-prod/openai/chat/completions");
    assert_eq!(rec.header("authorization"), Some("Bearer provider-key"));
    assert_eq!(rec.header("x-api-key"), None);
    assert_eq!(rec.body["max_completion_tokens"], json!(500));
    assert!(rec.body.get("max_tokens").is_none());
    assert_eq!(a.caps("gpt-5-mini"), Some(Caps::ALL));

    // Structured output.
    mock.respond(Canned::json(200, completion(json!({"content": "{}"}), "stop", Value::Null)));
    let r = ChatRequest {
        response_format: Some(ResponseFormat { name: "o".into(), schema: json!({"type": "object"}) }),
        ..req("gpt-5-mini")
    };
    a.chat(r, &cx(), None).await.unwrap();
    assert_eq!(mock.last().body["response_format"]["type"], json!("json_schema"));

    // Streaming text + tool-call deltas.
    let chunk = |delta: Value, finish: Value| json!({"model": "gpt-5-mini", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
    let body = data_frames(&[
        chunk(json!({"content": "ok"}), Value::Null),
        chunk(
            json!({"tool_calls": [{"index": 0, "id": "call_9", "function": {"name": "lookup_order", "arguments": "{\"id\""}}]}),
            Value::Null,
        ),
        chunk(json!({"tool_calls": [{"index": 0, "function": {"arguments": ":\"Z\"}"}}]}), Value::Null),
        chunk(json!({}), json!("tool_calls")),
        json!({"choices": [], "usage": {"prompt_tokens": 3, "completion_tokens": 4}}),
    ]) + "data: [DONE]\n\n";
    mock.respond(Canned::sse(&[&body]));
    let (sink, seen) = collector();
    let resp = a.chat(ChatRequest { tools: tools(), ..req("gpt-5-mini") }, &cx(), Some(sink)).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec!["ok"]);
    assert_eq!(resp.message.tool_calls(), vec![("call_9", "lookup_order", &json!({"id": "Z"}))]);
    assert_eq!(resp.usage, Some(Usage { input_tokens: 3, output_tokens: 4, cost_usd: None }));
    assert_eq!(mock.last().body["stream_options"], json!({"include_usage": true}));
}

#[tokio::test]
async fn openrouter_provider_with_cost() {
    let mock = Mock::start().await;
    let a = adapter(&mock, "openrouter", json!({"app_title": "Agenz"}));
    mock.respond(Canned::json(
        200,
        completion(
            json!({"content": "hi"}),
            "stop",
            json!({"prompt_tokens": 5, "completion_tokens": 1, "cost": 0.0001}),
        ),
    ));
    let resp = a.chat(req("anthropic/claude-sonnet-5-5"), &cx(), None).await.unwrap();
    assert_eq!(resp.usage, Some(Usage { input_tokens: 5, output_tokens: 1, cost_usd: Some(0.0001) }));
    let rec = mock.last();
    assert_eq!(rec.path, "/v1/acct123/support-prod/openrouter/chat/completions");
    assert_eq!(rec.header("authorization"), Some("Bearer provider-key"));
    assert_eq!(rec.header("x-openrouter-title"), Some("Agenz"));
    assert_eq!(a.caps("anthropic/claude-sonnet-5-5"), Some(Caps::ALL));
}

#[tokio::test]
async fn compat_and_other_providers() {
    let mock = Mock::start().await;
    // Unified API, no provider key (BYOK / Unified Billing), custom path for another provider.
    let a = build_adapter(&decl(
        AdapterKind::CloudflareAiGateway,
        json!({"account_id": "a", "gateway_id": "default", "provider": "compat", "base_url": mock.url, "gateway_token": "t"}),
    ))
    .unwrap();
    mock.respond(Canned::json(200, completion(json!({"content": "x"}), "stop", Value::Null)));
    a.chat(req("anthropic/claude-sonnet-5-5"), &cx(), None).await.unwrap();
    let rec = mock.last();
    assert_eq!(rec.path, "/a/default/compat/chat/completions");
    assert_eq!(rec.header("authorization"), None);
    assert_eq!(rec.header("cf-aig-authorization"), Some("Bearer t"));
    assert_eq!(rec.body["model"], json!("anthropic/claude-sonnet-5-5"));
    assert_eq!(a.caps("anthropic/claude-sonnet-5-5"), Some(Caps::ALL));
    assert_eq!(a.caps("workers-ai/@cf/meta/llama"), None);

    let b = build_adapter(&decl(
        AdapterKind::CloudflareAiGateway,
        json!({"account_id": "a", "gateway_id": "g", "provider": "mistral", "path": "/v1/chat/completions/", "api_key": "k", "base_url": mock.url}),
    ))
    .unwrap();
    mock.respond(Canned::json(200, completion(json!({"content": "x"}), "stop", Value::Null)));
    b.chat(req("mistral-large"), &cx(), None).await.unwrap();
    assert_eq!(mock.last().path, "/a/g/mistral/v1/chat/completions");
    assert_eq!(b.caps("mistral-large"), None);
}

#[rstest]
#[case::missing_account_id(json!({"gateway_id": "g", "provider": "openai"}), "account_id")]
#[case::provider_not_a_path_segment(json!({"account_id": "a", "gateway_id": "g", "provider": "../x"}), "provider")]
#[case::nested_metadata(
    json!({"account_id": "a", "gateway_id": "g", "provider": "openai", "metadata": {"nested": {"x": 1}}}),
    "metadata"
)]
fn config_errors(#[case] config: Value, #[case] expected: &str) {
    let e = build_adapter(&decl(AdapterKind::CloudflareAiGateway, config)).err().unwrap();
    assert!(e.to_string().contains(expected), "{e}");
}

error_battery_tests!(errors_cancellation_and_deadlines_anthropic, |mock: &Mock| {
    (adapter(mock, "anthropic", json!({})), "claude-sonnet-5-5", anthropic_error, anthropic_partial())
});

error_battery_tests!(errors_cancellation_and_deadlines_openai, |mock: &Mock| {
    (adapter(mock, "openai", json!({})), "gpt-5-mini", openai_error, openai_partial())
});

#[tokio::test]
async fn cloudflare_error_body() {
    let mock = Mock::start().await;
    let a = adapter(&mock, "openai", json!({}));
    mock.respond(Canned::json(
        401,
        json!({"success": false, "result": [], "errors": [{"code": 2009, "message": "Unauthorized"}]}),
    ));
    match a.chat(req("gpt-5-mini"), &cx(), None).await {
        Err(GatewayError::Client { status: 401, message }) => assert_eq!(message, "Unauthorized"),
        other => panic!("expected Client 401, got {other:?}"),
    }
}
