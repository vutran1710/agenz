//! `anthropic`: the Anthropic Messages API (`POST {url}/v1/messages`).
//!
//! Config:
//!
//! | key | | |
//! |---|---|---|
//! | `api_key` | required | sent as `x-api-key` (also what Cloudflare's Anthropic endpoint reads) |
//! | `url` | default `https://api.anthropic.com` | the API base, without `/v1` |
//! | `anthropic_version` | default `2026-10-21` | the `anthropic-version` header |
//! | `max_tokens` | default `4096` | used when `params` has no `max_tokens` (the API requires it) |
//! | `beta` | optional | string or list, sent as `anthropic-beta` |
//! | `headers` | optional | object of extra headers |
//!
//! **API version and sampling parameters.** The default is the current version,
//! `2026-10-21`, which rejects `temperature`, `top_p` and `top_k` with a 400 on every
//! model. Agent files commonly set `params: { temperature: 0.2 }` (and share params with
//! fallbacks on other providers), so on `2026-10-21` and later this adapter drops those
//! three parameters and logs a warning once per adapter. Pinning an older version
//! (`anthropic_version: "2023-06-01"`) sends them through unchanged; note that Claude
//! 4.7 and later models accept only the default sampling values on any version.
//!
//! **Other params** are merged into the body (the adapter's own fields win), translated
//! from OpenAI spellings where there is an equivalent: `stop` → `stop_sequences`,
//! `max_completion_tokens` → `max_tokens`, `reasoning_effort` → `output_config.effort`,
//! `parallel_tool_calls: false` → `tool_choice.disable_parallel_tool_use`. OpenAI- and
//! OpenRouter-only parameters (`frequency_penalty`, `seed`, `provider`, …) are dropped,
//! since the Messages API rejects unknown fields.
//!
//! **Mapping.** System messages become the top-level `system`. Tool results go in a
//! `user` message, before any text; consecutive messages of one role are merged.
//! Structured output uses `output_config.format` (`json_schema`, GA). `tool_choice` is
//! never forced (the newest models reject `any`/`tool`). Input token counts include
//! cache reads and writes.

use std::collections::BTreeMap;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, Ordering};

use agenz_model::{
    Caps, ChatRequest, ChatResponse, Finish, GatewayDecl, GatewayError, GatewayKind, Map, Message, Part, Role, Usage,
    Value, json,
};
use agenz_ports::{Cx, LlmAdapter, TokenSink};
use async_trait::async_trait;
use futures::StreamExt;
use reqwest::header::HeaderMap;

use crate::config::Conf;
use crate::http::{self, Http};
use crate::openai_compatible::{object_entry, parse_arguments, result_text, tool_schema};

/// The default `anthropic-version`.
pub const DEFAULT_VERSION: &str = "2026-10-21";
/// The first version that rejects `temperature`, `top_p` and `top_k`.
const SAMPLING_REMOVED_IN: &str = "2026-10-21";
/// `max_tokens` when neither params nor config give one.
pub const DEFAULT_MAX_TOKENS: u64 = 4096;
const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";

const SAMPLING: &[&str] = &["temperature", "top_p", "top_k"];
/// Parameters of OpenAI / OpenRouter with no Messages API equivalent.
const NOT_ANTHROPIC: &[&str] = &[
    "frequency_penalty",
    "presence_penalty",
    "repetition_penalty",
    "min_p",
    "top_a",
    "seed",
    "n",
    "logit_bias",
    "logprobs",
    "top_logprobs",
    "response_format",
    "stream_options",
    "user",
    "verbosity",
    "prediction",
    "modalities",
    "store",
    "provider",
    "models",
    "route",
    "plugins",
    "transforms",
    "usage",
    "reasoning",
    "include_reasoning",
];

/// Wire options of one Messages endpoint.
#[derive(Clone, Debug)]
pub(crate) struct AnthropicOptions {
    pub default_max_tokens: u64,
    /// Drop `temperature`, `top_p`, `top_k` (API version `2026-10-21` and later).
    pub strip_sampling: bool,
}

/// Keys [`anthropic_headers`] reads.
pub(crate) const WIRE_KEYS: &[&str] = &["api_key", "anthropic_version", "max_tokens", "beta"];

/// Auth and version headers plus options from config. `api_key` is optional here
/// (Cloudflare can supply a stored key); [`AnthropicAdapter::from_decl`] requires it.
pub(crate) fn anthropic_headers(conf: &Conf<'_>, headers: &mut HeaderMap) -> Result<AnthropicOptions, GatewayError> {
    let version = conf.str("anthropic_version")?.unwrap_or_else(|| DEFAULT_VERSION.to_string());
    conf.set_header(headers, "anthropic-version", &version, false)?;
    if let Some(beta) = conf.str_list("beta")? {
        conf.set_header(headers, "anthropic-beta", &beta, false)?;
    }
    if let Some(key) = conf.str("api_key")? {
        conf.set_header(headers, "x-api-key", &key, true)?;
    }
    Ok(AnthropicOptions {
        default_max_tokens: conf.u64("max_tokens")?.unwrap_or(DEFAULT_MAX_TOKENS),
        strip_sampling: version.as_str() >= SAMPLING_REMOVED_IN,
    })
}

/// An adapter speaking the Anthropic Messages API.
pub struct AnthropicAdapter {
    kind: GatewayKind,
    caps_kind: Option<GatewayKind>,
    http: Http,
    url: String,
    opts: AnthropicOptions,
    warned_sampling: AtomicBool,
}

impl AnthropicAdapter {
    /// Build from an `anthropic` gateway declaration.
    pub fn from_decl(decl: &GatewayDecl) -> Result<Self, GatewayError> {
        let conf = Conf::new(decl);
        let mut known = WIRE_KEYS.to_vec();
        known.extend(["url", "headers"]);
        conf.warn_unknown(&known);
        conf.req_str_or("api_key", Some("ANTHROPIC_API_KEY"))?;
        let base = conf.base_url("url", Some(DEFAULT_BASE_URL))?;
        let mut headers = HeaderMap::new();
        conf.headers("headers", &mut headers)?;
        let opts = anthropic_headers(&conf, &mut headers)?;
        Self::new(GatewayKind::Anthropic, Some(GatewayKind::Anthropic), headers, format!("{base}/v1/messages"), opts)
    }

    pub(crate) fn new(
        kind: GatewayKind,
        caps_kind: Option<GatewayKind>,
        headers: HeaderMap,
        url: String,
        opts: AnthropicOptions,
    ) -> Result<Self, GatewayError> {
        Ok(AnthropicAdapter {
            kind,
            caps_kind,
            http: Http::new(headers)?,
            url,
            opts,
            warned_sampling: AtomicBool::new(false),
        })
    }

    async fn run(&self, req: ChatRequest, cx: &Cx, tokens: Option<TokenSink>) -> Result<ChatResponse, GatewayError> {
        let (body, stripped) = build_body(&req, &self.opts, tokens.is_some());
        if !stripped.is_empty() && !self.warned_sampling.swap(true, Ordering::Relaxed) {
            tracing::warn!(
                params = ?stripped,
                "anthropic-version {SAMPLING_REMOVED_IN} and later reject temperature/top_p/top_k; dropping them \
                 (set the gateway's `anthropic_version: \"2023-06-01\"` to send them)"
            );
        }
        let resp = self.http.post_json(&self.url, &body, cx, tokens.is_some()).await?;
        let Some(sink) = tokens else {
            return parse_response(&http::read_json(resp).await?);
        };
        if !http::is_event_stream(&resp) {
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
            if ev.data.trim().is_empty() {
                continue;
            }
            acc.push(&http::event_json(&ev.data)?, &sink)?;
            if acc.done {
                break;
            }
        }
        acc.finish()
    }
}

#[async_trait]
impl LlmAdapter for AnthropicAdapter {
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

// ---------------------------------------------------------------------------------------
// Request

/// The Messages request body, and the sampling parameters that were dropped.
pub(crate) fn build_body(req: &ChatRequest, opts: &AnthropicOptions, stream: bool) -> (Value, Vec<String>) {
    let mut body = Map::new();
    let mut stripped = Vec::new();
    let mut effort = None;
    let mut no_parallel = false;
    for (k, v) in &req.params {
        match k.as_str() {
            s if SAMPLING.contains(&s) && opts.strip_sampling => stripped.push(k.clone()),
            "stop" => {
                let seqs = match v {
                    Value::String(s) => json!([s]),
                    other => other.clone(),
                };
                body.insert("stop_sequences".into(), seqs);
            }
            "max_completion_tokens" => {
                if !req.params.contains_key("max_tokens") {
                    body.insert("max_tokens".into(), v.clone());
                }
            }
            "reasoning_effort" => {
                effort = v.as_str().map(|e| if e == "minimal" { "low".to_string() } else { e.to_string() });
            }
            "parallel_tool_calls" => no_parallel = v == &Value::Bool(false),
            s if NOT_ANTHROPIC.contains(&s) => {
                tracing::debug!(param = s, "dropping a parameter the Messages API does not accept")
            }
            _ => {
                body.insert(k.clone(), v.clone());
            }
        }
    }
    body.entry("max_tokens").or_insert(json!(opts.default_max_tokens));
    body.insert("model".into(), Value::String(req.model.clone()));

    let system: Vec<String> = req
        .messages
        .iter()
        .filter(|m| m.role == Role::System)
        .map(Message::joined_text)
        .filter(|s| !s.is_empty())
        .collect();
    if !system.is_empty() {
        body.insert("system".into(), Value::String(system.join("\n\n")));
    }
    body.insert("messages".into(), Value::Array(wire_messages(&req.messages)));

    if !req.tools.is_empty() {
        let tools = req
            .tools
            .iter()
            .map(|t| {
                let mut m = Map::new();
                m.insert("name".into(), Value::String(t.name.clone()));
                if let Some(d) = &t.description {
                    m.insert("description".into(), Value::String(d.clone()));
                }
                m.insert("input_schema".into(), tool_schema(t));
                Value::Object(m)
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
        if no_parallel {
            let tc = object_entry(&mut body, "tool_choice");
            tc.entry("type").or_insert(json!("auto"));
            tc.insert("disable_parallel_tool_use".into(), Value::Bool(true));
        }
    }
    if let Some(e) = effort {
        object_entry(&mut body, "output_config").entry("effort").or_insert(Value::String(e));
    }
    if let Some(rf) = &req.response_format {
        object_entry(&mut body, "output_config")
            .insert("format".into(), json!({"type": "json_schema", "schema": rf.schema}));
    }
    if stream {
        body.insert("stream".into(), Value::Bool(true));
    } else {
        body.remove("stream");
    }
    (Value::Object(body), stripped)
}

fn tool_input(arguments: &Value) -> Value {
    match arguments {
        Value::Object(_) => arguments.clone(),
        Value::String(s) => match serde_json::from_str::<Value>(s) {
            Ok(v @ Value::Object(_)) => v,
            _ => json!({}),
        },
        _ => json!({}),
    }
}

fn wire_messages(msgs: &[Message]) -> Vec<Value> {
    let mut turns: Vec<(&'static str, Vec<Value>)> = Vec::new();
    for m in msgs {
        let role = match m.role {
            Role::System => continue,
            Role::User | Role::Tool => "user",
            Role::Assistant => "assistant",
        };
        let mut blocks = Vec::new();
        for p in &m.parts {
            match p {
                Part::Text { text } if text.is_empty() => {}
                Part::Text { text } => blocks.push(json!({"type": "text", "text": text})),
                Part::ToolCall { id, name, arguments } => {
                    blocks.push(json!({"type": "tool_use", "id": id, "name": name, "input": tool_input(arguments)}))
                }
                Part::ToolResult { call_id, content, is_error } => {
                    let mut b = json!({"type": "tool_result", "tool_use_id": call_id});
                    let text = result_text(content);
                    if !text.is_empty() {
                        b["content"] = Value::String(text);
                    }
                    if *is_error {
                        b["is_error"] = Value::Bool(true);
                    }
                    blocks.push(b);
                }
            }
        }
        if blocks.is_empty() {
            continue;
        }
        match turns.last_mut() {
            Some((r, b)) if *r == role => b.extend(blocks),
            _ => turns.push((role, blocks)),
        }
    }
    turns
        .into_iter()
        .map(|(role, blocks)| {
            // `tool_result` blocks must come first in a user message.
            let (mut first, rest): (Vec<Value>, Vec<Value>) =
                blocks.into_iter().partition(|b| b["type"] == "tool_result");
            first.extend(rest);
            json!({"role": role, "content": first})
        })
        .collect()
}

// ---------------------------------------------------------------------------------------
// Response

fn stop_reason(r: Option<&str>) -> Finish {
    match r {
        Some("end_turn" | "stop_sequence") | None => Finish::Stop,
        Some("tool_use") => Finish::ToolCalls,
        Some("max_tokens" | "model_context_window_exceeded") => Finish::Length,
        Some("refusal") => Finish::ContentFilter,
        Some(other) => Finish::Other(other.to_string()),
    }
}

fn status_of(error_type: &str) -> u16 {
    match error_type {
        "invalid_request_error" => 400,
        "authentication_error" => 401,
        "billing_error" => 402,
        "permission_error" => 403,
        "not_found_error" => 404,
        "conflict_error" => 409,
        "request_too_large" => 413,
        "rate_limit_error" => 429,
        "timeout_error" => 504,
        "overloaded_error" => 529,
        _ => 500,
    }
}

/// An `{"type": "...", "message": "..."}` error (mid-stream, or in a 200 body).
fn error_from_json(e: &Value) -> GatewayError {
    let t = e.get("type").and_then(Value::as_str).unwrap_or("api_error");
    let message = http::json_error_message(&json!({ "error": e })).unwrap_or_else(|| e.to_string());
    GatewayError::from_status(status_of(t), None, message)
}

#[derive(Default, Clone, Copy)]
struct Tokens {
    input: u64,
    cache_write: u64,
    cache_read: u64,
    output: u64,
}

impl Tokens {
    /// Update from a `usage` object (fields present replace; message_delta usage is cumulative).
    fn update(&mut self, u: &Value) {
        let n = |k: &str| u.get(k).and_then(Value::as_u64);
        if let Some(v) = n("input_tokens") {
            self.input = v;
        }
        if let Some(v) = n("cache_creation_input_tokens") {
            self.cache_write = v;
        }
        if let Some(v) = n("cache_read_input_tokens") {
            self.cache_read = v;
        }
        if let Some(v) = n("output_tokens") {
            self.output = v;
        }
    }

    fn usage(self) -> Usage {
        Usage {
            input_tokens: self.input + self.cache_write + self.cache_read,
            output_tokens: self.output,
            cost_usd: None,
        }
    }
}

fn push_text(parts: &mut Vec<Part>, t: &str) {
    if t.is_empty() {
        return;
    }
    if let Some(Part::Text { text }) = parts.last_mut() {
        text.push_str(t);
    } else {
        parts.push(Part::Text { text: t.to_string() });
    }
}

/// Parse a non-streaming Messages response.
pub(crate) fn parse_response(v: &Value) -> Result<ChatResponse, GatewayError> {
    if v.get("type").and_then(Value::as_str) == Some("error") {
        return Err(error_from_json(v.get("error").unwrap_or(&Value::Null)));
    }
    let content = v
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| GatewayError::Decode("the response has no content".into()))?;
    let mut parts = Vec::new();
    for b in content {
        match b.get("type").and_then(Value::as_str) {
            Some("text") => push_text(&mut parts, b.get("text").and_then(Value::as_str).unwrap_or_default()),
            Some("tool_use") => parts.push(Part::ToolCall {
                id: b.get("id").and_then(Value::as_str).unwrap_or_default().to_string(),
                name: b.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
                arguments: b.get("input").cloned().unwrap_or_else(|| json!({})),
            }),
            // thinking, redacted_thinking, server tool blocks: not part of the normalized message.
            _ => {}
        }
    }
    let usage = v.get("usage").filter(|u| u.is_object()).map(|u| {
        let mut t = Tokens::default();
        t.update(u);
        t.usage()
    });
    Ok(ChatResponse {
        message: Message { role: Role::Assistant, parts },
        usage,
        finish: stop_reason(v.get("stop_reason").and_then(Value::as_str)),
        model: v.get("model").and_then(Value::as_str).map(str::to_string),
    })
}

enum Block {
    Text(String),
    Tool { id: String, name: String, json: String, initial: Value },
    Other,
}

/// Reassembles a streamed Messages response.
#[derive(Default)]
pub(crate) struct StreamAcc {
    blocks: BTreeMap<u64, Block>,
    tokens: Tokens,
    saw_usage: bool,
    stop: Option<String>,
    model: Option<String>,
    /// `message_stop` was seen.
    pub done: bool,
}

impl StreamAcc {
    pub(crate) fn push(&mut self, ev: &Value, sink: &TokenSink) -> Result<(), GatewayError> {
        let index = ev.get("index").and_then(Value::as_u64).unwrap_or(0);
        match ev.get("type").and_then(Value::as_str).unwrap_or_default() {
            "message_start" => {
                let m = ev.get("message").unwrap_or(&Value::Null);
                self.model = m.get("model").and_then(Value::as_str).map(str::to_string);
                if let Some(u) = m.get("usage").filter(|u| u.is_object()) {
                    self.tokens.update(u);
                    self.saw_usage = true;
                }
            }
            "content_block_start" => {
                let cb = ev.get("content_block").unwrap_or(&Value::Null);
                let block = match cb.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let t = cb.get("text").and_then(Value::as_str).unwrap_or_default();
                        if !t.is_empty() {
                            sink(t);
                        }
                        Block::Text(t.to_string())
                    }
                    Some("tool_use") => Block::Tool {
                        id: cb.get("id").and_then(Value::as_str).unwrap_or_default().to_string(),
                        name: cb.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
                        json: String::new(),
                        initial: cb.get("input").cloned().unwrap_or(Value::Null),
                    },
                    _ => Block::Other,
                };
                self.blocks.insert(index, block);
            }
            "content_block_delta" => {
                let d = ev.get("delta").unwrap_or(&Value::Null);
                match (self.blocks.get_mut(&index), d.get("type").and_then(Value::as_str)) {
                    (Some(Block::Text(text)), Some("text_delta")) => {
                        let t = d.get("text").and_then(Value::as_str).unwrap_or_default();
                        if !t.is_empty() {
                            sink(t);
                            text.push_str(t);
                        }
                    }
                    (Some(Block::Tool { json, .. }), Some("input_json_delta")) => {
                        json.push_str(d.get("partial_json").and_then(Value::as_str).unwrap_or_default());
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                if let Some(r) = ev.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    self.stop = Some(r.to_string());
                }
                if let Some(u) = ev.get("usage").filter(|u| u.is_object()) {
                    self.tokens.update(u);
                    self.saw_usage = true;
                }
            }
            "message_stop" => self.done = true,
            "error" => return Err(error_from_json(ev.get("error").unwrap_or(&Value::Null))),
            // ping, content_block_stop, and event types added later.
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<ChatResponse, GatewayError> {
        if !self.done {
            return Err(http::truncated_stream());
        }
        let mut parts = Vec::new();
        for block in self.blocks.into_values() {
            match block {
                Block::Text(t) => push_text(&mut parts, &t),
                Block::Tool { id, name, json, initial } => {
                    let arguments = if json.trim().is_empty() {
                        if initial.is_object() { initial } else { Value::Object(Map::new()) }
                    } else {
                        parse_arguments(&json)
                    };
                    parts.push(Part::ToolCall { id, name, arguments });
                }
                Block::Other => {}
            }
        }
        Ok(ChatResponse {
            message: Message { role: Role::Assistant, parts },
            usage: self.saw_usage.then(|| self.tokens.usage()),
            finish: stop_reason(self.stop.as_deref()),
            model: self.model,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenz_model::{ResponseFormat, ToolSpec};

    fn opts(strip: bool) -> AnthropicOptions {
        AnthropicOptions { default_max_tokens: 4096, strip_sampling: strip }
    }

    #[test]
    fn params_are_translated() {
        let req = ChatRequest {
            model: "claude-x".into(),
            messages: vec![Message::user("hi")],
            tools: vec![ToolSpec { name: "t".into(), description: None, input_schema: json!({"type": "object"}) }],
            response_format: Some(ResponseFormat { name: "r".into(), schema: json!({"type": "object"}) }),
            params: [
                ("temperature", json!(0.2)),
                ("stop", json!("END")),
                ("max_completion_tokens", json!(50)),
                ("seed", json!(1)),
                ("reasoning_effort", json!("minimal")),
                ("parallel_tool_calls", json!(false)),
                ("metadata", json!({"user_id": "u"})),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect(),
            stream: false,
        };
        let (b, stripped) = build_body(&req, &opts(true), false);
        assert_eq!(stripped, vec!["temperature".to_string()]);
        assert!(b.get("temperature").is_none() && b.get("seed").is_none());
        assert_eq!(b["stop_sequences"], json!(["END"]));
        assert_eq!(b["max_tokens"], json!(50));
        assert_eq!(b["metadata"], json!({"user_id": "u"}));
        assert_eq!(
            b["output_config"],
            json!({"effort": "low", "format": {"type": "json_schema", "schema": {"type": "object"}}})
        );
        assert_eq!(b["tool_choice"], json!({"type": "auto", "disable_parallel_tool_use": true}));

        let (b, stripped) = build_body(&req, &opts(false), true);
        assert!(stripped.is_empty());
        assert_eq!(b["temperature"], json!(0.2));
        assert_eq!(b["stream"], json!(true));
    }

    #[test]
    fn tool_results_lead_user_turns() {
        let req = ChatRequest {
            model: "claude-x".into(),
            messages: vec![
                Message::system("sys"),
                Message::user("q"),
                Message {
                    role: Role::Assistant,
                    parts: vec![
                        Part::Text { text: "checking".into() },
                        Part::ToolCall { id: "t1".into(), name: "a".into(), arguments: json!({"x": 1}) },
                        Part::ToolCall { id: "t2".into(), name: "b".into(), arguments: json!("{\"y\":2}") },
                    ],
                },
                Message {
                    role: Role::Tool,
                    parts: vec![Part::ToolResult { call_id: "t1".into(), content: json!("ok"), is_error: false }],
                },
                Message {
                    role: Role::Tool,
                    parts: vec![Part::ToolResult { call_id: "t2".into(), content: json!({"e": 1}), is_error: true }],
                },
                Message::user("and?"),
            ],
            ..Default::default()
        };
        let (b, _) = build_body(&req, &opts(true), false);
        assert_eq!(b["system"], json!("sys"));
        assert_eq!(b["max_tokens"], json!(4096));
        let msgs = b["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[1]["content"][2]["input"], json!({"y": 2}));
        assert_eq!(
            msgs[2]["content"],
            json!([
                {"type": "tool_result", "tool_use_id": "t1", "content": "ok"},
                {"type": "tool_result", "tool_use_id": "t2", "content": "{\"e\":1}", "is_error": true},
                {"type": "text", "text": "and?"},
            ])
        );
    }
}
