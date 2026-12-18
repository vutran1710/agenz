//! `openai`: the OpenAI Chat Completions wire format, for OpenAI or any compatible server.
//!
//! Config:
//!
//! | key | | |
//! |---|---|---|
//! | `url` | default `https://api.openai.com/v1` | any compatible server, e.g. `http://localhost:8000/v1`; requests go to `{url}/chat/completions` |
//! | `api_key` | optional | sent as `Authorization: Bearer …` |
//! | `organization` | optional | `OpenAI-Organization` header |
//! | `headers` | optional | object of extra headers |
//! | `stream_usage` | optional, default `true` | send `stream_options.include_usage` when streaming |
//!
//! `params` are merged into the body (the adapter's own fields win). `stop_sequences` is
//! renamed `stop`. Against `api.openai.com` only, `max_tokens` is renamed
//! `max_completion_tokens` (newer models reject `max_tokens`) and the Anthropic-only
//! `top_k`, `thinking` and `output_config` are dropped.
//!
//! The same mapping serves `openrouter` and `cloudflare` (OpenAI-compatible
//! providers), so it also understands OpenRouter's extras: `usage.cost`, errors inside
//! 200 bodies and stream chunks, and a usage chunk that repeats `finish_reason`.

use std::collections::BTreeMap;
use std::pin::pin;

use agenz_model::{
    Caps, ChatRequest, ChatResponse, Finish, GatewayDecl, GatewayError, GatewayKind, Map, Message, Part, Role,
    ToolSpec, Usage, Value, json,
};
use agenz_ports::{Cx, LlmAdapter, TokenSink};
use async_trait::async_trait;
use futures::StreamExt;
use reqwest::header::{AUTHORIZATION, HeaderMap};

use crate::config::Conf;
use crate::http::{self, Http};

/// Wire options of one OpenAI-compatible endpoint.
#[derive(Clone, Debug, Default)]
pub(crate) struct OpenAiOptions {
    /// Send `stream_options: {include_usage: true}` when streaming.
    pub stream_usage: bool,
    /// The endpoint is OpenAI's own (`max_completion_tokens`, no Anthropic-only params).
    pub native_openai: bool,
    /// OpenRouter: set `provider.require_parameters` when the request uses tools or a
    /// response format, so it is routed only to endpoints that honor them.
    pub require_parameters: bool,
}

/// An adapter speaking OpenAI Chat Completions.
pub struct OpenAiCompatAdapter {
    kind: GatewayKind,
    caps_kind: Option<GatewayKind>,
    http: Http,
    url: String,
    opts: OpenAiOptions,
}

const KEYS: &[&str] = &["url", "api_key", "organization", "headers", "stream_usage"];

/// Where an `openai` gateway without `url` sends requests.
pub const DEFAULT_URL: &str = "https://api.openai.com/v1";

impl OpenAiCompatAdapter {
    /// Build from an `openai` gateway declaration.
    pub fn from_decl(decl: &GatewayDecl) -> Result<Self, GatewayError> {
        let conf = Conf::new(decl);
        conf.warn_unknown(KEYS);
        let base = conf.base_url("url", Some(DEFAULT_URL))?;
        let mut headers = HeaderMap::new();
        conf.headers("headers", &mut headers)?;
        if let Some(org) = conf.str("organization")? {
            conf.set_header(&mut headers, "openai-organization", &org, false)?;
        }
        if let Some(key) = conf.str("api_key")? {
            conf.bearer(&mut headers, AUTHORIZATION.as_str(), &key)?;
        }
        let opts = OpenAiOptions {
            stream_usage: conf.bool("stream_usage")?.unwrap_or(true),
            native_openai: is_openai_host(&base),
            require_parameters: false,
        };
        Self::new(GatewayKind::Openai, Some(GatewayKind::Openai), headers, format!("{base}/chat/completions"), opts)
    }

    /// An adapter posting to `url` (the full chat-completions URL) with `headers`.
    pub(crate) fn new(
        kind: GatewayKind,
        caps_kind: Option<GatewayKind>,
        headers: HeaderMap,
        url: String,
        opts: OpenAiOptions,
    ) -> Result<Self, GatewayError> {
        Ok(OpenAiCompatAdapter { kind, caps_kind, http: Http::new(headers)?, url, opts })
    }

    pub(crate) fn http(&self) -> &Http {
        &self.http
    }

    async fn run(&self, req: ChatRequest, cx: &Cx, tokens: Option<TokenSink>) -> Result<ChatResponse, GatewayError> {
        let body = build_body(&req, &self.opts, tokens.is_some());
        let resp = self.http.post_json(&self.url, &body, cx, tokens.is_some()).await?;
        let Some(sink) = tokens else {
            return parse_response(&http::read_json(resp).await?);
        };
        if !http::is_event_stream(&resp) {
            // The server ignored `stream`: deliver the whole text as one delta.
            let r = parse_response(&http::read_json(resp).await?)?;
            let text = r.message.joined_text();
            if !text.is_empty() {
                sink(&text);
            }
            return Ok(r);
        }
        let mut events = pin!(http::sse(resp));
        let mut acc = StreamAcc::default();
        while let Some(ev) = events.next().await {
            let ev = ev?;
            let data = ev.data.trim();
            if data.is_empty() {
                continue;
            }
            if data == "[DONE]" {
                acc.done = true;
                break;
            }
            let chunk = http::event_json(data)?;
            if ev.event == "error" {
                return Err(body_error(&chunk).unwrap_or_else(|| error_from_json(&chunk)));
            }
            acc.push(&chunk, &sink)?;
        }
        acc.finish()
    }
}

#[async_trait]
impl LlmAdapter for OpenAiCompatAdapter {
    fn kind(&self) -> &str {
        self.kind.as_str()
    }

    fn caps(&self, model: &str) -> Option<Caps> {
        self.caps_kind.and_then(|k| crate::known_caps(k, model))
    }

    async fn chat(&self, req: ChatRequest, cx: &Cx, tokens: Option<TokenSink>) -> Result<ChatResponse, GatewayError> {
        http::guarded(cx, self.run(req, cx, tokens)).await
    }
}

pub(crate) fn is_openai_host(base_url: &str) -> bool {
    let rest = base_url.split_once("://").map_or(base_url, |(_, r)| r);
    let host = rest.split(['/', ':']).next().unwrap_or("");
    host.eq_ignore_ascii_case("api.openai.com")
}

// ---------------------------------------------------------------------------------------
// Request

/// The Chat Completions request body.
pub(crate) fn build_body(req: &ChatRequest, opts: &OpenAiOptions, stream: bool) -> Value {
    let mut body = req.params.clone();
    translate_params(&mut body, opts);
    body.insert("model".into(), Value::String(req.model.clone()));
    body.insert("messages".into(), Value::Array(wire_messages(&req.messages)));
    if !req.tools.is_empty() {
        body.insert("tools".into(), Value::Array(req.tools.iter().map(wire_tool).collect()));
    }
    if let Some(rf) = &req.response_format {
        body.insert(
            "response_format".into(),
            json!({"type": "json_schema", "json_schema": {"name": schema_name(&rf.name), "schema": rf.schema, "strict": true}}),
        );
    }
    if stream {
        body.insert("stream".into(), Value::Bool(true));
        if opts.stream_usage {
            let so = object_entry(&mut body, "stream_options");
            so.insert("include_usage".into(), Value::Bool(true));
        }
    } else {
        body.remove("stream");
        body.remove("stream_options");
    }
    if opts.require_parameters && (!req.tools.is_empty() || req.response_format.is_some()) {
        let provider = object_entry(&mut body, "provider");
        provider.entry("require_parameters").or_insert(Value::Bool(true));
    }
    Value::Object(body)
}

fn translate_params(body: &mut Map<String, Value>, opts: &OpenAiOptions) {
    if let Some(stop) = body.remove("stop_sequences") {
        body.entry("stop").or_insert(stop);
    }
    if opts.native_openai {
        if let Some(mt) = body.remove("max_tokens") {
            body.entry("max_completion_tokens").or_insert(mt);
        }
        for k in ["top_k", "thinking", "output_config"] {
            if body.remove(k).is_some() {
                tracing::debug!(param = k, "dropping a parameter OpenAI does not accept");
            }
        }
    }
}

/// The object at `body[key]`, created (or replacing a non-object) if needed.
pub(crate) fn object_entry<'a>(body: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let v = body.entry(key).or_insert_with(|| Value::Object(Map::new()));
    if !v.is_object() {
        *v = Value::Object(Map::new());
    }
    match v {
        Value::Object(m) => m,
        _ => unreachable!("just made an object"),
    }
}

/// `response_format.json_schema.name` must match `^[a-zA-Z0-9_-]{1,64}$`.
fn schema_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .take(64)
        .collect();
    if s.is_empty() { "response".into() } else { s }
}

/// A tool's JSON Schema, defaulting to an empty object schema.
pub(crate) fn tool_schema(t: &ToolSpec) -> Value {
    match &t.input_schema {
        Value::Object(m) if !m.is_empty() => t.input_schema.clone(),
        _ => json!({"type": "object", "properties": {}}),
    }
}

fn wire_tool(t: &ToolSpec) -> Value {
    let mut f = Map::new();
    f.insert("name".into(), Value::String(t.name.clone()));
    if let Some(d) = &t.description {
        f.insert("description".into(), Value::String(d.clone()));
    }
    f.insert("parameters".into(), tool_schema(t));
    json!({"type": "function", "function": f})
}

/// Tool-result content as text (JSON values are serialized).
pub(crate) fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}

fn wire_messages(msgs: &[Message]) -> Vec<Value> {
    let mut out = Vec::with_capacity(msgs.len());
    for m in msgs {
        // Tool results first: they must follow the assistant turn that called them.
        for p in &m.parts {
            if let Part::ToolResult { call_id, content, is_error } = p {
                let mut text = result_text(content);
                if *is_error {
                    text = format!("Error: {text}");
                }
                out.push(json!({"role": "tool", "tool_call_id": call_id, "content": text}));
            }
        }
        let text = m.joined_text();
        match m.role {
            Role::System => out.push(json!({"role": "system", "content": text})),
            Role::User => {
                if !text.is_empty() || !has_results(m) {
                    out.push(json!({"role": "user", "content": text}));
                }
            }
            Role::Tool => {
                if !text.is_empty() {
                    out.push(json!({"role": "user", "content": text}));
                }
            }
            Role::Assistant => {
                let calls: Vec<Value> = m
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::ToolCall { id, name, arguments } => Some(json!({
                            "id": id,
                            "type": "function",
                            "function": {"name": name, "arguments": arguments_text(arguments)},
                        })),
                        _ => None,
                    })
                    .collect();
                let mut msg = Map::new();
                msg.insert("role".into(), "assistant".into());
                msg.insert(
                    "content".into(),
                    if text.is_empty() && !calls.is_empty() { Value::Null } else { Value::String(text) },
                );
                if !calls.is_empty() {
                    msg.insert("tool_calls".into(), Value::Array(calls));
                }
                out.push(Value::Object(msg));
            }
        }
    }
    out
}

fn has_results(m: &Message) -> bool {
    m.parts.iter().any(|p| matches!(p, Part::ToolResult { .. }))
}

fn arguments_text(arguments: &Value) -> String {
    match arguments {
        // Arguments the model sent as invalid JSON are kept as the raw string.
        Value::String(s) => s.clone(),
        Value::Null => "{}".into(),
        v => v.to_string(),
    }
}

// ---------------------------------------------------------------------------------------
// Response

/// Parse a tool call's `arguments` string. Invalid JSON is kept as the raw string, so the
/// engine's contract check reports it (and can show it to the model).
pub(crate) fn parse_arguments(raw: &str) -> Value {
    if raw.trim().is_empty() {
        return Value::Object(Map::new());
    }
    serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.to_string()))
}

fn finish_reason(reason: Option<&str>, has_calls: bool) -> Finish {
    match reason {
        Some("tool_calls" | "function_call") => Finish::ToolCalls,
        // Some servers report `stop` with tool calls.
        Some("stop") | None if has_calls => Finish::ToolCalls,
        Some("stop") | None => Finish::Stop,
        Some("length") => Finish::Length,
        Some("content_filter") => Finish::ContentFilter,
        Some(other) => Finish::Other(other.to_string()),
    }
}

pub(crate) fn parse_usage(u: &Value) -> Option<Usage> {
    if !u.is_object() {
        return None;
    }
    let n = |k: &str| u.get(k).and_then(Value::as_u64);
    let mut cost = u.get("cost").and_then(Value::as_f64);
    if u.get("is_byok").and_then(Value::as_bool) == Some(true) {
        // With your own provider key, `cost` is OpenRouter's fee; the provider bills the rest.
        if let Some(up) = u.pointer("/cost_details/upstream_inference_cost").and_then(Value::as_f64) {
            cost = Some(cost.unwrap_or(0.0) + up);
        }
    }
    Some(Usage {
        input_tokens: n("prompt_tokens").or_else(|| n("input_tokens")).unwrap_or(0),
        output_tokens: n("completion_tokens").or_else(|| n("output_tokens")).unwrap_or(0),
        cost_usd: cost,
    })
}

/// An error object (`{code, message}`) inside a 2xx body or a stream chunk.
fn error_from_json(e: &Value) -> GatewayError {
    let status = e
        .get("code")
        .and_then(|c| c.as_u64().or_else(|| c.as_str().and_then(|s| s.parse().ok())))
        .filter(|c| (400..=599).contains(c))
        .unwrap_or(502) as u16;
    let message = http::json_error_message(&json!({ "error": e })).unwrap_or_else(|| e.to_string());
    GatewayError::from_status(status, None, message)
}

/// OpenRouter reports provider failures in 200 bodies: a top-level `error` or `choices[0].error`.
fn body_error(v: &Value) -> Option<GatewayError> {
    if let Some(e) = v.get("error").filter(|e| !e.is_null()) {
        return Some(error_from_json(e));
    }
    v.pointer("/choices/0/error").filter(|e| !e.is_null()).map(error_from_json)
}

/// Text of a `content` that is a string or an array of `{type: "text", text}` parts.
fn content_text(c: &Value) -> String {
    match c {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts.iter().filter_map(|p| p.get("text").and_then(Value::as_str)).collect(),
        _ => String::new(),
    }
}

/// Parse a non-streaming Chat Completions response.
pub(crate) fn parse_response(v: &Value) -> Result<ChatResponse, GatewayError> {
    if let Some(e) = body_error(v) {
        return Err(e);
    }
    let choice = v
        .get("choices")
        .and_then(|c| c.get(0))
        .ok_or_else(|| GatewayError::Decode("the response has no choices".into()))?;
    let msg = choice.get("message").unwrap_or(&Value::Null);
    let mut parts = Vec::new();
    let mut text = content_text(msg.get("content").unwrap_or(&Value::Null));
    if text.is_empty() {
        text = msg.get("refusal").and_then(Value::as_str).unwrap_or_default().to_string();
    }
    if !text.is_empty() {
        parts.push(Part::Text { text });
    }
    for (i, tc) in msg.get("tool_calls").and_then(Value::as_array).into_iter().flatten().enumerate() {
        let f = tc.get("function").unwrap_or(&Value::Null);
        let arguments = match f.get("arguments") {
            Some(Value::String(s)) => parse_arguments(s),
            Some(Value::Null) | None => Value::Object(Map::new()),
            Some(v) => v.clone(),
        };
        parts.push(Part::ToolCall {
            id: tc.get("id").and_then(Value::as_str).map_or_else(|| format!("call_{i}"), str::to_string),
            name: f.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
            arguments,
        });
    }
    let has_calls = parts.iter().any(|p| matches!(p, Part::ToolCall { .. }));
    Ok(ChatResponse {
        finish: finish_reason(choice.get("finish_reason").and_then(Value::as_str), has_calls),
        message: Message { role: Role::Assistant, parts },
        usage: v.get("usage").and_then(parse_usage),
        model: v.get("model").and_then(Value::as_str).map(str::to_string),
    })
}

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    args: String,
}

/// Reassembles a streamed response from `chat.completion.chunk`s.
#[derive(Default)]
pub(crate) struct StreamAcc {
    text: String,
    calls: BTreeMap<u64, PartialCall>,
    last_call: Option<u64>,
    finish: Option<String>,
    usage: Option<Usage>,
    model: Option<String>,
    /// `data: [DONE]` was seen.
    pub done: bool,
}

impl StreamAcc {
    pub(crate) fn push(&mut self, chunk: &Value, sink: &TokenSink) -> Result<(), GatewayError> {
        if let Some(e) = body_error(chunk) {
            return Err(e);
        }
        if self.model.is_none() {
            self.model = chunk.get("model").and_then(Value::as_str).map(str::to_string);
        }
        if let Some(u) = chunk.get("usage").and_then(parse_usage) {
            self.usage = Some(u);
        }
        let choices = chunk.get("choices").and_then(Value::as_array);
        let Some(choice) =
            choices.and_then(|cs| cs.iter().find(|c| c.get("index").and_then(Value::as_u64).unwrap_or(0) == 0))
        else {
            return Ok(());
        };
        let delta = choice.get("delta").unwrap_or(&Value::Null);
        for key in ["content", "refusal"] {
            if let Some(t) = delta.get(key).and_then(Value::as_str).filter(|t| !t.is_empty()) {
                sink(t);
                self.text.push_str(t);
            }
        }
        for tc in delta.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
            let id = tc.get("id").and_then(Value::as_str).filter(|s| !s.is_empty());
            let idx = match tc.get("index").and_then(Value::as_u64) {
                Some(i) => i,
                // No index: a new call when it carries an id, else the current one.
                None => match (id, self.last_call) {
                    (None, Some(last)) => last,
                    _ => self.calls.len() as u64,
                },
            };
            self.last_call = Some(idx);
            let call = self.calls.entry(idx).or_default();
            if let Some(id) = id {
                call.id = id.to_string();
            }
            let f = tc.get("function").unwrap_or(&Value::Null);
            if let Some(name) = f.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                if call.name.is_empty() {
                    call.name = name.to_string();
                }
            }
            if let Some(a) = f.get("arguments").and_then(Value::as_str) {
                call.args.push_str(a);
            }
        }
        if let Some(f) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish = Some(f.to_string());
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<ChatResponse, GatewayError> {
        if !self.done && self.finish.is_none() {
            return Err(http::truncated_stream());
        }
        let mut parts = Vec::new();
        if !self.text.is_empty() {
            parts.push(Part::Text { text: self.text });
        }
        let has_calls = !self.calls.is_empty();
        for (i, c) in self.calls {
            parts.push(Part::ToolCall {
                id: if c.id.is_empty() { format!("call_{i}") } else { c.id },
                name: c.name,
                arguments: parse_arguments(&c.args),
            });
        }
        Ok(ChatResponse {
            message: Message { role: Role::Assistant, parts },
            usage: self.usage,
            finish: finish_reason(self.finish.as_deref(), has_calls),
            model: self.model,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenz_model::ResponseFormat;
    use rstest::rstest;

    #[test]
    fn body_maps_messages_tools_and_format() {
        let req = ChatRequest {
            model: "gpt-x".into(),
            messages: vec![
                Message::system("be brief"),
                Message::user("weather?"),
                Message {
                    role: Role::Assistant,
                    parts: vec![Part::ToolCall {
                        id: "c1".into(),
                        name: "wx".into(),
                        arguments: json!({"city": "SF"}),
                    }],
                },
                Message {
                    role: Role::Tool,
                    parts: vec![Part::ToolResult {
                        call_id: "c1".into(),
                        content: json!({"temp": 15}),
                        is_error: false,
                    }],
                },
            ],
            tools: vec![ToolSpec { name: "wx".into(), description: Some("weather".into()), input_schema: Value::Null }],
            response_format: Some(ResponseFormat { name: "my answer".into(), schema: json!({"type": "object"}) }),
            params: [("temperature".to_string(), json!(0.2)), ("stop_sequences".to_string(), json!(["X"]))]
                .into_iter()
                .collect(),
            stream: false,
        };
        let b = build_body(&req, &OpenAiOptions::default(), false);
        assert_eq!(b["temperature"], json!(0.2));
        assert_eq!(b["stop"], json!(["X"]));
        assert_eq!(b["messages"][0], json!({"role": "system", "content": "be brief"}));
        assert_eq!(b["messages"][2]["content"], Value::Null);
        assert_eq!(b["messages"][2]["tool_calls"][0]["function"]["arguments"], json!(r#"{"city":"SF"}"#));
        assert_eq!(b["messages"][3], json!({"role": "tool", "tool_call_id": "c1", "content": r#"{"temp":15}"#}));
        assert_eq!(b["tools"][0]["function"]["parameters"], json!({"type": "object", "properties": {}}));
        assert_eq!(b["response_format"]["json_schema"]["name"], json!("my_answer"));
        assert_eq!(b["response_format"]["json_schema"]["strict"], json!(true));
        assert!(b.get("stream").is_none());
    }

    #[test]
    fn native_openai_renames_max_tokens() {
        let req = ChatRequest {
            model: "gpt-5".into(),
            messages: vec![Message::user("hi")],
            params: [("max_tokens".to_string(), json!(100)), ("top_k".to_string(), json!(3))].into_iter().collect(),
            ..Default::default()
        };
        let opts = OpenAiOptions { native_openai: true, stream_usage: true, ..Default::default() };
        let b = build_body(&req, &opts, true);
        assert_eq!(b["max_completion_tokens"], json!(100));
        assert!(b.get("max_tokens").is_none() && b.get("top_k").is_none());
        assert_eq!(b["stream_options"], json!({"include_usage": true}));
    }

    #[rstest]
    #[case::openai("https://api.openai.com/v1", true)]
    #[case::local_server("http://localhost:8000/v1", false)]
    fn openai_host_detection(#[case] base_url: &str, #[case] expected: bool) {
        assert_eq!(is_openai_host(base_url), expected);
    }

    #[rstest]
    #[case::empty_is_no_arguments("", json!({}))]
    #[case::valid_json(r#"{"a":1}"#, json!({"a": 1}))]
    #[case::invalid_json_kept_raw("{oops", json!("{oops"))]
    fn arguments_are_parsed(#[case] raw: &str, #[case] expected: Value) {
        assert_eq!(parse_arguments(raw), expected);
    }
}
