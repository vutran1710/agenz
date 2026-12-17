//! Model calls: retry and fallback, the tool-use loop, structured output.

use std::sync::Arc;
use std::time::Duration;

use agenz_model::schema::{SchemaMode, schema_for};
use agenz_model::{
    AdapterKind, Backoff, ChatRequest, ChatResponse, ErrorKind, Event, GatewayError, Message, ModelDecl, Part,
    ResponseFormat, Role, RunError, ToolSpec, Ty,
};
use agenz_ports::{Cx, TokenSink};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::run::Shared;

/// Call a model alias with retries and fallbacks, all before `deadline`.
pub(crate) async fn call_model(
    sh: &Arc<Shared>,
    model: &ModelDecl,
    mut req: ChatRequest,
    cx: &Cx,
    tokens: Option<TokenSink>,
    deadline: Option<Instant>,
) -> Result<ChatResponse, RunError> {
    let inner = &sh.inner;
    let mut last_err: Option<GatewayError> = None;
    for target in model.targets() {
        let Some(gw) = inner.program.gateways.get(&target.gateway) else {
            last_err = Some(GatewayError::Config(format!("unknown gateway `{}`", target.gateway)));
            continue;
        };
        req.model = target.model.clone();
        let mut params = model.params.clone();
        for (k, v) in &req.params {
            params.insert(k.clone(), v.clone());
        }
        let attempts = model.retry.attempts + 1;
        for attempt in 0..attempts {
            if cx.is_cancelled() {
                return Err(RunError::new(ErrorKind::Cancelled, "cancelled"));
            }
            let remaining = deadline.map(|d| d.saturating_duration_since(Instant::now()));
            if remaining.is_some_and(|r| r.is_zero()) {
                return Err(RunError::new(ErrorKind::Timeout, "step timed out during model calls"));
            }
            let per = match (model.timeout.map(|t| t.duration()), remaining) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let mut acx = cx.clone();
            acx.attempt = attempt + 1;
            if let Some(p) = per {
                acx.deadline = Some(std::time::Instant::now() + p);
            }
            let mut r = req.clone();
            r.params = params.clone();
            r.stream = tokens.is_some();
            let span = tracing::info_span!(
                "agenz.model",
                agenz.step = %cx.step,
                gateway = %target.gateway,
                model = %target.model,
                attempt = attempt + 1,
                input_tokens = tracing::field::Empty,
                output_tokens = tracing::field::Empty,
                error = tracing::field::Empty
            );
            let span2 = span.clone();
            let call = async {
                if gw.adapter == AdapterKind::Custom {
                    let h = gw.handler.clone().unwrap_or_default();
                    inner.host.custom_llm(&h, r, &acx).await
                } else {
                    match inner.adapters.get(&target.gateway) {
                        Some(a) => a.chat(r, &acx, tokens.clone()).await,
                        None => Err(GatewayError::Config(format!("gateway `{}` has no adapter", target.gateway))),
                    }
                }
            };
            let res = {
                use tracing::Instrument;
                match per {
                    Some(p) => match tokio::time::timeout(p, call.instrument(span)).await {
                        Ok(r) => r,
                        Err(_) => Err(GatewayError::Timeout),
                    },
                    None => call.instrument(span).await,
                }
            };
            match &res {
                Ok(resp) => {
                    if let Some(u) = &resp.usage {
                        span2.record("input_tokens", u.input_tokens);
                        span2.record("output_tokens", u.output_tokens);
                    }
                }
                Err(e) => {
                    span2.record("error", tracing::field::display(e));
                }
            }
            match res {
                Ok(resp) => {
                    if let Some(u) = &resp.usage {
                        sh.add_usage(u);
                    }
                    return Ok(resp);
                }
                Err(GatewayError::Cancelled) => return Err(RunError::new(ErrorKind::Cancelled, "cancelled")),
                Err(e) => {
                    let retry = e.retryable() && attempt + 1 < attempts;
                    tracing::debug!(error = %e, retry, "model attempt failed");
                    if retry {
                        let wait = e.retry_after().unwrap_or_else(|| backoff(model.retry.backoff, attempt));
                        let wait = match deadline {
                            Some(d) => wait.min(d.saturating_duration_since(Instant::now())),
                            None => wait,
                        };
                        tokio::select! {
                            _ = tokio::time::sleep(wait) => {}
                            _ = cx.cancel.cancelled() => return Err(RunError::new(ErrorKind::Cancelled, "cancelled")),
                        }
                    }
                    let fatal = !e.retryable();
                    last_err = Some(e);
                    if fatal {
                        break;
                    }
                }
            }
        }
    }
    let e = last_err.unwrap_or_else(|| GatewayError::Config("no model targets".into()));
    let kind = if matches!(e, GatewayError::Timeout) { ErrorKind::Timeout } else { ErrorKind::Gateway };
    Err(RunError::new(kind, e.to_string()))
}

fn backoff(b: Backoff, attempt: u32) -> Duration {
    match b {
        Backoff::Fixed => Duration::from_millis(500),
        Backoff::Exponential => {
            let base = 250u64.saturating_mul(1 << attempt.min(8));
            let jitter = rand::random_range(0..=base / 4);
            Duration::from_millis(base + jitter)
        }
    }
}

/// Tool specs for the tools an `llm` step may call.
pub(crate) fn tool_specs(sh: &Shared, tools: &[String]) -> Vec<ToolSpec> {
    let p = &sh.inner.program;
    tools
        .iter()
        .filter_map(|t| p.tools.get(t))
        .map(|c| ToolSpec {
            name: c.name.clone(),
            description: c.description.clone(),
            input_schema: schema_for(&p.types, &c.input, SchemaMode::Standard),
        })
        .collect()
}

/// The structured-output format for a response type.
pub(crate) fn response_format(sh: &Shared, ty: &Ty) -> ResponseFormat {
    ResponseFormat { name: "response".into(), schema: schema_for(&sh.inner.program.types, ty, SchemaMode::Strict) }
}

/// Parse a model's text as JSON (tolerating code fences).
pub(crate) fn parse_json(text: &str) -> Result<Value, String> {
    let t = text.trim();
    let t = t
        .strip_prefix("```json")
        .or_else(|| t.strip_prefix("```"))
        .map(|r| r.trim_end().strip_suffix("```").unwrap_or(r))
        .unwrap_or(t)
        .trim();
    serde_json::from_str(t).or_else(|e| {
        // Fall back to the outermost {...} or [...] in the text.
        let start = t.find(['{', '[']);
        let end = t.rfind(['}', ']']);
        match (start, end) {
            (Some(s), Some(e2)) if e2 > s => serde_json::from_str(&t[s..=e2]).map_err(|_| e.to_string()),
            _ => Err(e.to_string()),
        }
    })
}

/// Run the tool-use loop of an `llm` step: call the model, execute requested tools
/// through the host, feed results back, until the model answers without tool calls.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn chat_with_tools(
    sh: &Arc<Shared>,
    model: &ModelDecl,
    mut messages: Vec<Message>,
    tools: &[String],
    max_rounds: u32,
    response: Option<&Ty>,
    cx: &Cx,
    deadline: Option<Instant>,
) -> Result<String, RunError> {
    let specs = tool_specs(sh, tools);
    let mut rounds = 0u32;
    loop {
        let req = ChatRequest {
            model: String::new(),
            messages: messages.clone(),
            tools: specs.clone(),
            response_format: response.map(|t| response_format(sh, t)),
            params: Default::default(),
            stream: false,
        };
        let sink: Option<TokenSink> = if sh.emitter.wants_tokens() {
            let sh2 = sh.clone();
            let step = cx.step.clone();
            let branch = cx.branch;
            Some(Arc::new(move |t: &str| {
                sh2.emitter.emit(Event::Token { step: step.clone(), branch, text: t.to_string() });
            }))
        } else {
            None
        };
        let resp = call_model(sh, model, req, cx, sink, deadline).await?;
        let calls: Vec<(String, String, Value)> =
            resp.message.tool_calls().into_iter().map(|(i, n, a)| (i.to_string(), n.to_string(), a.clone())).collect();
        if calls.is_empty() || tools.is_empty() {
            return Ok(resp.message.joined_text());
        }
        rounds += 1;
        if rounds > max_rounds {
            return Err(RunError::new(
                ErrorKind::Limit,
                format!("the model kept calling tools after {max_rounds} rounds (max_tool_rounds)"),
            ));
        }
        messages.push(resp.message.clone());
        let mut results = vec![];
        for (id, name, args) in calls {
            let (content, is_error) = call_tool_for_model(sh, tools, &name, &id, args, cx).await;
            results.push(Part::ToolResult { call_id: id, content, is_error });
        }
        messages.push(Message { role: Role::Tool, parts: results });
    }
}

async fn call_tool_for_model(
    sh: &Arc<Shared>,
    allowed: &[String],
    name: &str,
    id: &str,
    args: Value,
    cx: &Cx,
) -> (Value, bool) {
    let p = &sh.inner.program;
    if !allowed.iter().any(|t| t == name) {
        return (json!({"error": format!("unknown tool `{name}`")}), true);
    }
    let Some(contract) = p.tools.get(name) else {
        return (json!({"error": format!("unknown tool `{name}`")}), true);
    };
    let input = match p.types.conform(&contract.input, args.clone()) {
        Ok(v) => v,
        Err(e) => {
            sh.emitter.emit(Event::ToolCalled {
                step: cx.step.clone(),
                branch: cx.branch,
                tool: name.to_string(),
                call_id: id.to_string(),
                input: args,
                output: None,
                error: Some(format!("invalid arguments: {e}")),
            });
            return (json!({"error": format!("invalid arguments: {e}")}), true);
        }
    };
    let res = crate::exec::host_tool(sh, name, input.clone(), cx).await;
    match res {
        Ok(out) => {
            sh.emitter.emit(Event::ToolCalled {
                step: cx.step.clone(),
                branch: cx.branch,
                tool: name.to_string(),
                call_id: id.to_string(),
                input,
                output: Some(out.clone()),
                error: None,
            });
            (out, false)
        }
        Err(e) => {
            sh.emitter.emit(Event::ToolCalled {
                step: cx.step.clone(),
                branch: cx.branch,
                tool: name.to_string(),
                call_id: id.to_string(),
                input,
                output: None,
                error: Some(e.message.clone()),
            });
            (json!({"error": e.message}), true)
        }
    }
}

/// System prompt for `classify`.
pub(crate) fn classify_system(classes: &str, descriptions: &indexmap::IndexMap<String, String>) -> String {
    let mut s = format!(
        "Classify the user's input into exactly one class of `{classes}`. Reply with JSON {{\"class\": <class>, \"confidence\": <0..1>}}.\nClasses:\n"
    );
    for (k, d) in descriptions {
        s.push_str(&format!("- {k}: {d}\n"));
    }
    s
}

/// Response schema for `classify`.
pub(crate) fn classify_format(variants: &[String]) -> ResponseFormat {
    ResponseFormat {
        name: "classification".into(),
        schema: json!({
            "type": "object",
            "properties": {
                "class": { "type": "string", "enum": variants },
                "confidence": { "type": "number" }
            },
            "required": ["class", "confidence"],
            "additionalProperties": false
        }),
    }
}
