mod common;

use agenz_gateways::{OpenRouterAdapter, build_adapter};
use agenz_model::{
    Caps, ChatRequest, Finish, GatewayError, GatewayKind, Message, Part, ResponseFormat, ToolSpec, Usage, Value, json,
};
use agenz_ports::LlmAdapter;
use common::*;
use rstest::rstest;

fn config(mock: &Mock) -> Value {
    json!({
        "api_key": "sk-or-v1-test",
        "url": format!("{}/api/v1", mock.url),
        "app_url": "https://example.com/app",
        "app_title": "Agenz Tests",
    })
}

fn adapter(mock: &Mock) -> std::sync::Arc<dyn LlmAdapter> {
    build_adapter(&decl(GatewayKind::Openrouter, config(mock))).unwrap()
}

fn completion(message: Value, finish: &str) -> Value {
    json!({
        "id": "gen-1", "object": "chat.completion", "model": "anthropic/claude-sonnet-5-5", "provider": "Anthropic",
        "choices": [{"index": 0, "message": message, "finish_reason": finish, "native_finish_reason": finish}],
        "usage": {"prompt_tokens": 30, "completion_tokens": 5, "total_tokens": 35, "cost": 0.00042, "is_byok": false},
    })
}

fn tools() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "lookup_order".into(),
        description: None,
        input_schema: json!({"type": "object", "properties": {}}),
    }]
}

#[tokio::test]
async fn plain_text_with_cost_and_attribution() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    mock.respond(Canned::json(
        200,
        completion(json!({"role": "assistant", "content": "Hi!", "reasoning": null}), "stop"),
    ));
    let mut r = req("anthropic/claude-sonnet-5-5");
    r.params.insert("temperature".into(), json!(0.3));
    let resp = a.chat(r, &traced_cx(), None).await.unwrap();
    assert_eq!(resp.message, Message::assistant("Hi!"));
    assert_eq!(resp.finish, Finish::Stop);
    assert_eq!(resp.usage, Some(Usage { input_tokens: 30, output_tokens: 5, cost_usd: Some(0.00042) }));

    let rec = mock.last();
    assert_eq!(rec.path, "/api/v1/chat/completions");
    assert_eq!(rec.header("authorization"), Some("Bearer sk-or-v1-test"));
    assert_eq!(rec.header("http-referer"), Some("https://example.com/app"));
    assert_eq!(rec.header("x-openrouter-title"), Some("Agenz Tests"));
    assert_eq!(rec.header("traceparent"), Some(TRACEPARENT));
    assert_eq!(rec.body["temperature"], json!(0.3));
    // Plain requests are not restricted to parameter-honoring endpoints.
    assert!(rec.body.get("provider").is_none());
    assert_eq!(a.kind(), "openrouter");
    assert_eq!(a.caps("anthropic/claude-sonnet-4.5"), Some(Caps::ALL));
    assert_eq!(a.caps("mistralai/mistral-small"), None);
}

#[tokio::test]
async fn byok_cost_includes_upstream() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    let mut body = completion(json!({"content": "x"}), "stop");
    body["usage"] = json!({"prompt_tokens": 1, "completion_tokens": 1, "cost": 0.001, "is_byok": true,
        "cost_details": {"upstream_inference_cost": 0.02}});
    mock.respond(Canned::json(200, body));
    let resp = a.chat(req("openai/gpt-4.1"), &cx(), None).await.unwrap();
    let cost = resp.usage.unwrap().cost_usd.unwrap();
    assert!((cost - 0.021).abs() < 1e-12, "{cost}");
}

#[tokio::test]
async fn tool_calls_require_parameters() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    mock.respond(Canned::json(
        200,
        completion(
            json!({"role": "assistant", "content": "", "tool_calls": [
                {"id": "toolu_x", "type": "function", "function": {"name": "lookup_order", "arguments": "{\"id\":\"A1\"}"}}
            ]}),
            "tool_calls",
        ),
    ));
    let r = ChatRequest { tools: tools(), ..req("anthropic/claude-sonnet-5-5") };
    let resp = a.chat(r, &cx(), None).await.unwrap();
    assert_eq!(resp.finish, Finish::ToolCalls);
    assert_eq!(
        resp.message.parts,
        vec![Part::ToolCall { id: "toolu_x".into(), name: "lookup_order".into(), arguments: json!({"id": "A1"}) }]
    );
    let body = mock.last().body;
    assert_eq!(body["provider"], json!({"require_parameters": true}));
    assert_eq!(body["tools"][0]["function"]["name"], json!("lookup_order"));
}

#[tokio::test]
async fn structured_output_keeps_user_provider_prefs() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    mock.respond(Canned::json(200, completion(json!({"content": "{\"ok\":true}"}), "stop")));
    let schema = json!({"type": "object", "properties": {"ok": {"type": "boolean"}}, "required": ["ok"], "additionalProperties": false});
    let mut r = ChatRequest {
        response_format: Some(ResponseFormat { name: "out".into(), schema: schema.clone() }),
        ..req("openai/gpt-4.1")
    };
    r.params.insert("provider".into(), json!({"order": ["openai"]}));
    let resp = a.chat(r, &cx(), None).await.unwrap();
    assert_eq!(resp.message.joined_text(), "{\"ok\":true}");
    let body = mock.last().body;
    assert_eq!(
        body["response_format"],
        json!({"type": "json_schema", "json_schema": {"name": "out", "schema": schema, "strict": true}})
    );
    assert_eq!(body["provider"], json!({"order": ["openai"], "require_parameters": true}));
}

#[tokio::test]
async fn streaming_with_keepalives_and_cost() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    let chunk = |delta: Value, finish: Value| {
        json!({"id": "gen-abc", "object": "chat.completion.chunk", "model": "openai/gpt-4o", "provider": "OpenAI",
               "choices": [{"index": 0, "delta": delta, "finish_reason": finish, "native_finish_reason": finish}]})
    };
    let mut usage_chunk = chunk(json!({"content": "", "role": "assistant"}), json!("stop"));
    usage_chunk["usage"] = json!({"prompt_tokens": 10, "completion_tokens": 4, "total_tokens": 14, "cost": 0.00014});
    let frames = data_frames(&[
        chunk(json!({"role": "assistant", "content": "Hi"}), Value::Null),
        chunk(json!({"content": " there"}), Value::Null),
        chunk(json!({"content": "", "role": "assistant"}), json!("stop")),
        usage_chunk,
    ]);
    let body = format!(": OPENROUTER PROCESSING\n\n{frames}: OPENROUTER PROCESSING\n\ndata: [DONE]\n\n");
    mock.respond(Canned::sse(&[": OPENROUTER PROCESSING\n\n", &body]));
    let (sink, seen) = collector();
    let resp = a.chat(req("openai/gpt-4o"), &cx(), Some(sink)).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec!["Hi", " there"]);
    assert_eq!(resp.message, Message::assistant("Hi there"));
    assert_eq!(resp.finish, Finish::Stop);
    assert_eq!(resp.usage, Some(Usage { input_tokens: 10, output_tokens: 4, cost_usd: Some(0.00014) }));
    let body = mock.last().body;
    assert_eq!(body["stream"], json!(true));
    assert!(body.get("stream_options").is_none() && body.get("usage").is_none());
}

#[tokio::test]
async fn streaming_tool_call_deltas() {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    let chunk = |delta: Value, finish: Value| json!({"model": "anthropic/claude-sonnet-5-5", "choices": [{"index": 0, "delta": delta, "finish_reason": finish}]});
    let body = data_frames(&[
        chunk(
            json!({"tool_calls": [{"index": 0, "id": "toolu_1", "type": "function", "function": {"name": "lookup_order", "arguments": ""}}]}),
            Value::Null,
        ),
        chunk(json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"id\": \"A"}}]}), Value::Null),
        chunk(json!({"tool_calls": [{"index": 0, "function": {"arguments": "1\"}"}}]}), Value::Null),
        chunk(json!({}), json!("tool_calls")),
    ]) + ": OPENROUTER PROCESSING\n\ndata: [DONE]\n\n";
    mock.respond(Canned::sse(&[&body]));
    let (sink, seen) = collector();
    let r = ChatRequest { tools: tools(), ..req("anthropic/claude-sonnet-5-5") };
    let resp = a.chat(r, &cx(), Some(sink)).await.unwrap();
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(resp.finish, Finish::ToolCalls);
    assert_eq!(
        resp.message.parts,
        vec![Part::ToolCall { id: "toolu_1".into(), name: "lookup_order".into(), arguments: json!({"id": "A1"}) }]
    );
}

/// Errors OpenRouter reports with a 200 status; `stream` sets whether the call streams.
#[rstest]
#[case::provider_error_in_choice(
    Canned::json(
        200,
        json!({"id": "gen-1", "choices": [{"index": 0, "message": {"content": ""}, "finish_reason": "error",
            "error": {"code": 502, "message": "Provider returned error", "metadata": {"error_type": "provider_unavailable"}}}]}),
    ),
    false,
    Expected::Server(502, "Provider returned error")
)]
#[case::mid_stream_error_chunk(
    Canned::sse(&[&data_frames(&[
        json!({"choices": [{"index": 0, "delta": {"content": "par"}, "finish_reason": null}]}),
        json!({"id": "cmpl-abc", "object": "chat.completion.chunk", "error": {"code": 502, "message": "Provider disconnected unexpectedly"},
               "choices": [{"index": 0, "delta": {"content": ""}, "finish_reason": "error"}]}),
    ])]),
    true,
    Expected::Server(502, "disconnected")
)]
#[case::mid_stream_rate_limit(
    Canned::sse(&[&data_frames(&[json!({"error": {"code": 429, "message": "Rate limit exceeded"}, "choices": []})])]),
    true,
    Expected::RateLimited
)]
#[tokio::test]
async fn errors_inside_ok_responses(#[case] response: Canned, #[case] stream: bool, #[case] expected: Expected) {
    let mock = Mock::start().await;
    let a = adapter(&mock);
    mock.respond(response);
    let sink = stream.then(|| collector().0);
    expected.check(a.chat(req("m"), &cx(), sink).await);
}

#[tokio::test]
async fn model_caps_from_models_endpoint() {
    let mock = Mock::start().await;
    let a = OpenRouterAdapter::from_decl(&decl(GatewayKind::Openrouter, config(&mock))).unwrap();
    assert_eq!(a.caps("acme/smart-1"), None);
    mock.respond(Canned::json(
        200,
        json!({"data": [
            {"id": "acme/smart-1", "supported_parameters": ["tools", "structured_outputs", "temperature"],
             "architecture": {"input_modalities": ["text", "image"]}},
            {"id": "acme/basic-1", "supported_parameters": ["temperature", "response_format"],
             "architecture": {"input_modalities": ["text"]}},
            {"id": "anthropic/claude-sonnet-4.5", "supported_parameters": ["tools"], "architecture": {"input_modalities": ["text"]}},
        ], "total_count": 3}),
    ));
    assert_eq!(a.refresh_model_caps(&cx()).await.unwrap(), 3);
    let rec = mock.last();
    assert_eq!((rec.method.as_str(), rec.path.as_str()), ("GET", "/api/v1/models"));
    assert_eq!(a.caps("acme/smart-1"), Some(Caps::ALL));
    assert_eq!(a.caps("acme/basic-1"), Some(Caps { tools: false, json_schema: false, vision: false, streaming: true }));
    // Live metadata wins over the static table.
    assert_eq!(
        a.caps("anthropic/claude-sonnet-4.5"),
        Some(Caps { tools: true, json_schema: false, vision: false, streaming: true })
    );
    // Unlisted models still fall back to the table.
    assert_eq!(a.caps("openai/gpt-4.1"), Some(Caps::ALL));

    mock.respond(Canned::json(500, json!({"error": {"code": 500, "message": "down"}})));
    assert!(matches!(a.refresh_model_caps(&cx()).await, Err(GatewayError::Server { .. })));
    assert_eq!(a.caps("acme/smart-1"), Some(Caps::ALL));
}

#[tokio::test]
async fn api_key_is_required() {
    let e = build_adapter(&decl(GatewayKind::Openrouter, json!({"app_title": "x"}))).err().unwrap();
    assert!(e.to_string().contains("api_key") && e.to_string().contains("OPENROUTER_API_KEY"), "{e}");
}

fn openrouter_error(_kind: &str, message: &str, status: u16) -> Value {
    json!({"error": {"code": status, "message": message, "metadata": {"provider_name": "Anthropic"}}})
}

error_battery_tests!(errors_cancellation_and_deadlines, |mock: &Mock| {
    let first = format!(": OPENROUTER PROCESSING\n\n{}", openai_partial());
    (adapter(mock), "anthropic/claude-sonnet-5-5", openrouter_error, first)
});
