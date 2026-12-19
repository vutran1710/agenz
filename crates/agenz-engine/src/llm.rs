//! Model calls: retries and fallback, tool specs, structured output, classification.

use std::time::Duration;

use agenz_model::schema::{SchemaMode, schema_for};
use agenz_model::{
    ChatRequest, ChatResponse, ErrorKind, GatewayError, GatewayKind, PersonTool, Program, PromptAction, ResponseFormat,
    RunError, ToolSpec, Ty,
};
use agenz_ports::{Cx, Registry, TokenSink};
use serde_json::{Value, json};

use crate::shared::Shared;

/// Call the named model (`Program::models`), with its retries and per-attempt
/// timeout, then each of its `fallback` models in order. `left` is the step's time
/// left: no attempt (and no backoff) outlasts it.
pub(crate) async fn call_model(
    sh: &Shared,
    model: &str,
    req: ChatRequest,
    cx: &Cx,
    tokens: Option<TokenSink>,
    left: &(dyn Fn() -> Duration + Send + Sync),
) -> Result<ChatResponse, RunError> {
    let p = &sh.inner.program;
    let Some(primary) = p.models.get(model) else {
        return Err(RunError::new(ErrorKind::Internal, format!("unknown model `{model}`")));
    };
    let mut targets = vec![primary];
    targets.extend(primary.fallback.iter().filter_map(|f| p.models.get(f)));
    let mut last_err: Option<GatewayError> = None;
    for decl in targets {
        let custom = p.gateways.get(&decl.gateway).is_some_and(|g| g.kind == GatewayKind::Custom);
        let attempts = decl.retries + 1;
        for attempt in 0..attempts {
            if cx.is_cancelled() {
                return Err(RunError::new(ErrorKind::Cancelled, "cancelled"));
            }
            let remaining = left();
            if remaining.is_zero() {
                return Err(RunError::new(ErrorKind::Timeout, "the step timed out during model calls"));
            }
            let per = decl.timeout.duration().min(remaining);
            let mut acx = cx.clone();
            acx.attempt = attempt + 1;
            acx.deadline = Some(std::time::Instant::now() + per);
            let mut r = req.clone();
            r.model = decl.model.clone();
            let mut params = decl.params.clone();
            params.extend(req.params.clone());
            r.params = params;
            r.stream = tokens.is_some();
            let span = tracing::info_span!(
                "agenz.model",
                agenz.step = %cx.step,
                gateway = %decl.gateway,
                model = %decl.model,
                attempt = attempt + 1
            );
            let call = async {
                if custom {
                    sh.inner.host.custom_llm(&decl.gateway, r, &acx).await
                } else {
                    match sh.inner.adapters.get(&decl.gateway) {
                        Some(a) => a.chat(r, &acx, tokens.clone()).await,
                        None => Err(GatewayError::Config(format!("gateway `{}` has no adapter", decl.gateway))),
                    }
                }
            };
            let res = {
                use tracing::Instrument;
                match tokio::time::timeout(per, call.instrument(span)).await {
                    Ok(r) => r,
                    Err(_) => Err(GatewayError::Timeout),
                }
            };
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
                    let fatal = !e.retryable();
                    if retry {
                        let wait = e.retry_after().unwrap_or_else(|| backoff(attempt)).min(left());
                        tokio::select! {
                            _ = tokio::time::sleep(wait) => {}
                            _ = cx.cancel.cancelled() => return Err(RunError::new(ErrorKind::Cancelled, "cancelled")),
                        }
                    }
                    last_err = Some(e);
                    if fatal {
                        break;
                    }
                }
            }
        }
    }
    let e = last_err.unwrap_or_else(|| GatewayError::Config("no model to call".into()));
    let kind = if matches!(e, GatewayError::Timeout) { ErrorKind::Timeout } else { ErrorKind::Gateway };
    Err(RunError::new(kind, e.to_string()))
}

/// `250ms · 2^n` plus up to 25% jitter.
pub(crate) fn backoff(attempt: u32) -> Duration {
    let base = 250u64.saturating_mul(1 << attempt.min(8));
    let jitter = rand::random_range(0..=base / 4);
    Duration::from_millis(base + jitter)
}

/// What the model sees of the tools it may call. The agent file's `description` and
/// `input` come first; what the app said when registering the tool fills in the rest.
pub(crate) fn tool_specs(p: &Program, tools: &[String], registry: &Registry) -> Vec<ToolSpec> {
    tools
        .iter()
        .filter_map(|t| p.tools.get(t))
        .map(|t| {
            let app = registry.tool(&t.name);
            ToolSpec {
                name: t.name.clone(),
                description: t.description.clone().or_else(|| app.and_then(|a| a.description.clone())),
                input_schema: match (&t.input, app.and_then(|a| a.input_schema.clone())) {
                    (Some(ty), _) => schema_for(&p.types, ty, SchemaMode::Standard),
                    (None, Some(schema)) => schema,
                    (None, None) => json!({"type": "object"}),
                },
            }
        })
        .collect()
}

/// The ask and say tools of a prompt step (`ask_customer`, `ask`, `say_customer`, `say`).
pub(crate) fn people_tool_specs(p: &Program, pa: &PromptAction) -> Vec<ToolSpec> {
    let people: Vec<&String> = p.people.keys().collect();
    let who = |props: &mut serde_json::Map<String, Value>, required: &mut Vec<&str>, t: &PersonTool| {
        if t.who.is_none() {
            props.insert("who".into(), json!({ "type": "string", "enum": people, "description": "Who to address." }));
            required.insert(0, "who");
        }
    };
    let mut out = vec![];
    for t in &pa.asks {
        let mut props = serde_json::Map::new();
        let mut required = vec!["question"];
        who(&mut props, &mut required, t);
        props.insert("question".into(), json!({ "type": "string", "description": "The question, in plain words." }));
        props.insert(
            "choices".into(),
            json!({ "type": "array", "items": { "type": "string" }, "description": "Answers to pick from. Leave out to take a free-text answer." }),
        );
        props.insert(
            "pick".into(),
            json!({ "type": "string", "enum": ["one", "many"], "description": "How many choices may be picked (default one)." }),
        );
        props.insert(
            "allow_other".into(),
            json!({ "type": "boolean", "description": "Whether the person may answer in their own words besides the choices (default no)." }),
        );
        let whom = t.who.as_deref().unwrap_or("a person");
        out.push(ToolSpec {
            name: t.name("ask"),
            description: Some(format!("Ask {whom} a question and wait for the answer, which is this tool's result.")),
            input_schema: json!({ "type": "object", "properties": props, "required": required }),
        });
    }
    for t in &pa.says {
        let mut props = serde_json::Map::new();
        let mut required = vec!["message"];
        who(&mut props, &mut required, t);
        props.insert("message".into(), json!({ "type": "string", "description": "What to tell them." }));
        props
            .insert("metadata".into(), json!({ "type": "object", "description": "Data sent along with the message." }));
        let whom = t.who.as_deref().unwrap_or("a person");
        out.push(ToolSpec {
            name: t.name("say"),
            description: Some(format!("Tell {whom} something. It does not wait for a reply.")),
            input_schema: json!({ "type": "object", "properties": props, "required": required }),
        });
    }
    out
}

/// The structured-output format for `returns:`, with the model's rating beside the
/// answer.
pub(crate) fn response_format(p: &Program, ty: &Ty) -> ResponseFormat {
    rated(ResponseFormat { name: "response".into(), schema: schema_for(&p.types, ty, SchemaMode::Strict) })
}

/// A format wrapped as `{answer, confidence}`, under the same name.
pub(crate) fn rated(f: ResponseFormat) -> ResponseFormat {
    ResponseFormat { name: f.name, schema: agenz_model::ready::rated_schema(f.schema) }
}

/// Parse a model's text as JSON, leniently: code fences are stripped, then the
/// outermost `{...}` or `[...]` is tried.
pub(crate) fn parse_json(text: &str) -> Result<Value, String> {
    let t = text.trim();
    let t = t
        .strip_prefix("```json")
        .or_else(|| t.strip_prefix("```"))
        .map(|r| r.trim_end().strip_suffix("```").unwrap_or(r))
        .unwrap_or(t)
        .trim();
    serde_json::from_str(t).or_else(|e| {
        let start = t.find(['{', '[']);
        let end = t.rfind(['}', ']']);
        match (start, end) {
            (Some(s), Some(e2)) if e2 > s => serde_json::from_str(&t[s..=e2]).map_err(|_| e.to_string()),
            _ => Err(e.to_string()),
        }
    })
}

/// How many times a model is asked to fix a reply that does not fit its type, after its
/// first reply. Internal: there is no setting.
pub(crate) const REPAIRS: u32 = 2;

/// What the model is told when its reply does not fit.
pub(crate) fn repair_prompt(problem: &str) -> String {
    format!("Your answer does not match the required format: {problem}. Reply again with only the corrected answer.")
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use serde_json::{Value, json};

    use super::parse_json;

    #[rstest]
    #[case::plain_object(r#"{"a": 1}"#, Some(json!({"a": 1})))]
    #[case::json_fence("```json\n{\"a\": 1}\n```", Some(json!({"a": 1})))]
    #[case::bare_fence("```\n[1, 2]\n```", Some(json!([1, 2])))]
    #[case::embedded_in_prose("Here you go: {\"pass\": true} — done", Some(json!({"pass": true})))]
    #[case::no_json("no json here", None)]
    fn parses_lenient_json(#[case] src: &str, #[case] expected: Option<Value>) {
        assert_eq!(parse_json(src).ok(), expected);
    }
}
