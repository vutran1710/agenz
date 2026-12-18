//! The native REST API: request bodies, agent descriptions and the OpenAPI document.
//! Run results are `RunResult` as the facade serializes it; SSE messages carry `id` =
//! per-run sequence number, `event` = event type, `data` = the event JSON.

use std::time::Duration;

use agenz::model::Dur;
use agenz::model::schema::{SchemaMode, schema_for};
use agenz::{EventEnvelope, Program, RunId};
use serde_json::{Map, Value, json};

/// `GET /v1/agents` entry: name, version, digest, description.
pub fn agent_summary(p: &Program) -> Value {
    let mut v = json!({ "name": p.name, "version": p.version, "digest": p.digest });
    if let Some(d) = &p.description {
        v["description"] = json!(d);
    }
    v
}

/// `GET /v1/agents/{agent}`: the summary, plus what a client needs to drive the agent.
///
/// * `input_schema`: a run's input is always text (`$run.input`); facts the app knows go in
///   the run request's `context` (`$context`). The output is the last step's result,
///   any JSON, so there is no output schema.
/// * `can_pause`, and `asks`: every ask by id (the step name; `<step>.<path>` for an
///   inline ask; `confirm:<tool>` for a tool's confirmation), with who is asked and
///   the JSON Schema of one answer. `resume` answers by the pending request's `key`.
/// * `people`: who the agent may ask and over which channel kind; never the channel
///   config (it may hold secrets).
/// * `requires`: what the server's `provide:` block supplies for this agent.
pub fn agent_description(p: &Program) -> Value {
    let mut v = agent_summary(p);
    v["input_schema"] = json!({"type": "string", "description": "The run's input text ($run.input)."});
    v["can_pause"] = json!(p.can_pause());
    let mut asks = Map::new();
    for (id, d) in &p.asks {
        let mut a = match serde_json::to_value(&d.site) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        };
        a.insert("people".into(), json!(d.people));
        a.insert("need".into(), json!(d.need));
        a.insert("pick".into(), json!(d.pick));
        a.insert("allow_other".into(), json!(d.allow_other));
        if let Some(t) = &d.timeout {
            a.insert("timeout".into(), json!(t));
        }
        a.insert("answer_schema".into(), schema_for(&p.types, &d.answer_ty, SchemaMode::Standard));
        asks.insert(id.to_string(), Value::Object(a));
    }
    v["asks"] = Value::Object(asks);
    v["people"] =
        json!(p.people.values().map(|h| json!({ "name": h.name, "channel": h.channel.kind })).collect::<Vec<_>>());
    v["requires"] = json!({
        "tools": p.requirements.tools,
        "handlers": p.requirements.handlers,
        "people": p.requirements.people,
    });
    v
}

/// The `202 Accepted` body of an async run or resume.
pub fn accepted(run_id: RunId) -> Value {
    json!({
        "run_id": run_id,
        "status": "running",
        "links": {
            "self": format!("/v1/runs/{run_id}"),
            "events": format!("/v1/runs/{run_id}/events"),
            "resume": format!("/v1/runs/{run_id}/resume"),
            "cancel": format!("/v1/runs/{run_id}/cancel"),
        }
    })
}

fn object(body: Value, what: &str) -> Result<Map<String, Value>, String> {
    match body {
        Value::Object(m) => Ok(m),
        Value::Null => Ok(Map::new()),
        other => Err(format!("the {what} body must be a JSON object, found {}", kind(&other))),
    }
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// Why a run body was refused.
#[derive(Clone, Debug, PartialEq)]
pub enum BodyError {
    /// Not the shape of a run body (`bad-request`).
    Malformed(String),
    /// `input` is not text, or `context` not an object (`invalid-input`).
    InvalidInput(String),
}

/// `POST /v1/agents/{agent}/runs` body: `{ "input": "<text>", "context": { ... } }`.
/// Both are optional: no input is the empty text, no context an empty one.
pub fn parse_start(body: Value) -> Result<(String, Map<String, Value>), BodyError> {
    let mut m = object(body, "run").map_err(BodyError::Malformed)?;
    if let Some(k) = m.keys().find(|k| !matches!(k.as_str(), "input" | "context")) {
        return Err(BodyError::Malformed(format!(
            "unknown field `{k}` in the run body; send `{{\"input\": \"<text>\", \"context\": {{...}}}}`"
        )));
    }
    let input = match m.remove("input") {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s,
        Some(other) => {
            return Err(BodyError::InvalidInput(format!(
                "`input` is the run's text and must be a JSON string, found {}; put structured facts in `context`",
                kind(&other)
            )));
        }
    };
    let context = match m.remove("context") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(c)) => c,
        Some(other) => {
            return Err(BodyError::InvalidInput(format!("`context` must be a JSON object, found {}", kind(&other))));
        }
    };
    Ok((input, context))
}

/// `POST /v1/runs/{id}/resume` body: `{ "answers": { "<ask key>": <value> } }`.
pub fn parse_resume(body: Value) -> Result<Map<String, Value>, String> {
    let mut m = object(body, "resume")?;
    if let Some(k) = m.keys().find(|k| k.as_str() != "answers") {
        return Err(format!("unknown field `{k}` in the resume body; send `{{\"answers\": {{...}}}}`"));
    }
    match m.remove("answers") {
        Some(Value::Object(a)) if !a.is_empty() => Ok(a),
        Some(Value::Object(_)) => Err("`answers` is empty".into()),
        Some(other) => Err(format!("`answers` must be an object keyed by ask key, found {}", kind(&other))),
        None => Err("missing `answers`".into()),
    }
}

/// `?wait=30s` (also `?wait=30` seconds), capped at `max`.
pub fn parse_wait(s: &str, max: Duration) -> Result<Duration, String> {
    let s = s.trim();
    let d = match s.parse::<u64>() {
        Ok(secs) => Duration::from_secs(secs),
        Err(_) => Dur::parse(s).map(|d| d.duration()).map_err(|e| format!("wait: {e}"))?,
    };
    Ok(d.min(max))
}

/// A query flag: present and not `false`/`0`.
pub fn flag(v: Option<&str>) -> bool {
    v.is_some_and(|s| !matches!(s.trim().to_ascii_lowercase().as_str(), "false" | "0" | "no" | "off"))
}

/// SSE fields of one buffered event: `(id, event, data)`.
pub fn sse_fields<'a>(env: &EventEnvelope, json: &'a str) -> (String, &'static str, &'a str) {
    (env.seq.to_string(), env.event.type_name(), json)
}

/// The OpenAPI 3.1 document of the native REST API.
pub fn openapi(version: &str, agents: &[String]) -> Value {
    let problem = json!({"$ref": "#/components/responses/Problem"});
    let agent_param =
        json!({"name": "agent", "in": "path", "required": true, "schema": {"type": "string", "enum": agents}});
    let run_param =
        json!({"name": "run_id", "in": "path", "required": true, "schema": {"type": "string", "format": "uuid"}});
    let flag = |name: &str, desc: &str| json!({"name": name, "in": "query", "required": false, "schema": {"type": "boolean"}, "description": desc});
    let run_flags = json!([
        flag("async", "Return 202 with the run id instead of waiting for the result."),
        flag("stream", "Stream the run's events as SSE."),
        flag("detach", "Keep the run going when the client disconnects (sync and stream modes)."),
    ]);
    let sse = json!({"description": "Server-sent events: `id` is the per-run sequence number, `event` the event type, `data` the event JSON.",
        "content": {"text/event-stream": {"schema": {"type": "string"}}}});
    let result = json!({"description": "The run result.", "content": {"application/json": {"schema": {"$ref": "#/components/schemas/RunResult"}}}});
    let accepted = json!({"description": "Accepted; the run continues in the background.",
        "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Accepted"}}}});
    let with_params = |extra: Value, base: Vec<Value>| -> Value {
        let mut v = base;
        if let Value::Array(a) = extra {
            v.extend(a);
        }
        Value::Array(v)
    };
    json!({
        "openapi": "3.1.0",
        "info": {"title": "Agenz server", "version": version,
                 "description": "Native REST API of `agenz serve`. AG-UI is served at `POST /agui/{agent}` and A2A v1.0 (JSON-RPC) at `POST /a2a/{agent}`."},
        "security": [{"bearer": []}, {"apiKey": []}],
        "paths": {
            "/v1/agents": {"get": {"summary": "List served agents", "operationId": "listAgents",
                "responses": {"200": {"description": "Agents.", "content": {"application/json": {"schema": {"type": "object",
                    "properties": {"agents": {"type": "array", "items": {"$ref": "#/components/schemas/AgentSummary"}}}}}}}, "default": problem}}},
            "/v1/agents/{agent}": {"get": {"summary": "Describe an agent: its asks and their answer JSON Schemas, people and requirements", "operationId": "getAgent",
                "parameters": [agent_param],
                "responses": {"200": {"description": "The agent.", "content": {"application/json": {"schema": {"$ref": "#/components/schemas/AgentDescription"}}}}, "default": problem}}},
            "/v1/agents/{agent}/runs": {"post": {"summary": "Start a run", "operationId": "startRun",
                "parameters": with_params(run_flags.clone(), vec![agent_param.clone()]),
                "requestBody": {"required": false, "content": {"application/json": {"schema": {"$ref": "#/components/schemas/StartRun"}}}},
                "responses": {"200": result, "202": accepted, "429": problem, "default": problem}}},
            "/v1/runs/{run_id}": {"get": {"summary": "The latest result of a run", "operationId": "getRun",
                "parameters": [run_param, {"name": "wait", "in": "query", "required": false, "schema": {"type": "string", "examples": ["30s"]},
                    "description": "Long-poll until the run is terminal or this much time passes."}],
                "responses": {"200": result, "default": problem}}},
            "/v1/runs/{run_id}/events": {"get": {"summary": "The run's events as SSE", "operationId": "runEvents",
                "parameters": [run_param, {"name": "Last-Event-ID", "in": "header", "required": false, "schema": {"type": "string"}},
                    {"name": "follow", "in": "query", "required": false, "schema": {"type": "boolean"},
                     "description": "Keep the stream open across pauses until the run is terminal."}],
                "responses": {"200": sse, "default": problem}}},
            "/v1/runs/{run_id}/resume": {"post": {"summary": "Answer pending asks and continue a paused run", "operationId": "resumeRun",
                "parameters": with_params(run_flags, vec![run_param.clone()]),
                "requestBody": {"required": true, "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Resume"}}}},
                "responses": {"200": result, "202": accepted, "429": problem, "default": problem}}},
            "/v1/runs/{run_id}/cancel": {"post": {"summary": "Cancel a running or paused run", "operationId": "cancelRun",
                "parameters": [run_param], "responses": {"200": result, "default": problem}}},
            "/healthz": {"get": {"summary": "Liveness", "security": [], "responses": {"200": {"description": "Alive."}}}},
            "/readyz": {"get": {"summary": "Readiness", "security": [], "responses": {"200": {"description": "Ready."}, "503": {"description": "Draining."}}}},
            "/metrics": {"get": {"summary": "Prometheus metrics", "responses": {"200": {"description": "Metrics.", "content": {"text/plain": {"schema": {"type": "string"}}}}}}}
        },
        "components": {
            "securitySchemes": {
                "bearer": {"type": "http", "scheme": "bearer", "description": "An API key or a JWT."},
                "apiKey": {"type": "apiKey", "in": "header", "name": "X-API-Key"}
            },
            "responses": {"Problem": {"description": "An RFC 9457 problem.", "content": {"application/problem+json": {"schema": {"$ref": "#/components/schemas/Problem"}}}}},
            "schemas": {
                "Problem": {"type": "object", "required": ["type", "title", "status"], "properties": {
                    "type": {"type": "string"}, "title": {"type": "string"}, "status": {"type": "integer"}, "detail": {"type": "string"}}},
                "AgentSummary": {"type": "object", "required": ["name", "digest"], "properties": {
                    "name": {"type": "string"}, "version": {"type": ["string", "null"]}, "digest": {"type": "string"}, "description": {"type": "string"}}},
                "AgentDescription": {"allOf": [{"$ref": "#/components/schemas/AgentSummary"}, {"type": "object", "properties": {
                    "input_schema": {"type": "object", "description": "Always `{\"type\": \"string\"}`: a run's input is text."},
                    "can_pause": {"type": "boolean"},
                    "asks": {"type": "object", "description": "Every ask by id, with who is asked and the JSON Schema of one answer.",
                        "additionalProperties": {"type": "object", "properties": {
                            "site": {"enum": ["step", "inline", "confirm"]}, "tool": {"type": "string"},
                            "people": {"type": "array", "items": {"type": "string"}}, "need": {"enum": ["any", "all"]},
                            "pick": {"enum": ["one", "many"]}, "allow_other": {"type": "boolean"}, "timeout": {"type": "string"},
                            "answer_schema": {"type": "object"}}}},
                    "people": {"type": "array", "items": {"type": "object", "properties": {"name": {"type": "string"}, "channel": {"type": "string"}}}},
                    "requires": {"type": "object", "properties": {
                        "tools": {"type": "array", "items": {"type": "string"}}, "handlers": {"type": "array", "items": {"type": "string"}},
                        "people": {"type": "array", "items": {"type": "string"}}}}}}]},
                "StartRun": {"type": "object", "additionalProperties": false, "properties": {
                    "input": {"type": "string", "description": "The run's input text ($run.input). Default: empty."},
                    "context": {"type": "object", "description": "Facts the caller knows ($context). With `context_from_token`, the caller's JWT claims replace those keys."}}},
                "Resume": {"type": "object", "additionalProperties": false, "required": ["answers"],
                    "properties": {"answers": {"type": "object", "description": "Answers by the pending request's `key`."}}},
                "Accepted": {"type": "object", "required": ["run_id"], "properties": {"run_id": {"type": "string"}, "status": {"type": "string"}, "links": {"type": "object"}}},
                "AskRequest": {"type": "object", "required": ["ask_id", "key", "run_id", "step", "to", "kind", "question", "choices", "pick", "min", "allow_other", "answer_schema"], "properties": {
                    "ask_id": {"type": "string"}, "key": {"type": "string", "description": "What `resume` answers it by."},
                    "run_id": {"type": "string"}, "step": {"type": "string"}, "to": {"type": "string"},
                    "kind": {"type": "object", "description": "`{type: ask}`, or `{type: confirm, tool, input}` before a tool call."},
                    "question": {"type": "string"}, "choices": {"type": "array"},
                    "pick": {"enum": ["one", "many"]}, "min": {"type": "integer"}, "max": {"type": "integer"}, "allow_other": {"type": "boolean"},
                    "answer_schema": {"type": "object"}, "deadline_ms": {"type": "integer"}}},
                "RunResult": {"type": "object", "required": ["run_id", "agent", "status", "meta"], "properties": {
                    "run_id": {"type": "string"}, "agent": {"type": "string"},
                    "status": {"enum": ["running", "paused", "completed", "failed", "stopped"]},
                    "output": {"description": "`completed`: the last step's result (any JSON)."},
                    "partial": {"description": "`stopped`: the current result when a limit stopped the run (any JSON)."},
                    "pending": {"type": "array", "items": {"$ref": "#/components/schemas/AskRequest"}},
                    "error": {"type": "object", "properties": {"kind": {"type": "string"}, "message": {"type": "string"}, "step": {"type": "string"}}},
                    "meta": {"type": "object", "properties": {"steps": {"type": "integer"}, "runs": {"type": "object", "additionalProperties": {"type": "integer"}},
                        "active_time_ms": {"type": "integer"}, "usage": {"type": "object"}, "stopped_by": {"type": ["string", "null"]}}}}}
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    fn ok(input: &str, context: Value) -> Result<(String, Map<String, Value>), BodyError> {
        Ok((input.to_string(), context.as_object().unwrap().clone()))
    }

    fn malformed() -> Result<(String, Map<String, Value>), BodyError> {
        Err(BodyError::Malformed(String::new()))
    }

    fn invalid() -> Result<(String, Map<String, Value>), BodyError> {
        Err(BodyError::InvalidInput(String::new()))
    }

    #[rstest]
    #[case::text_and_context(json!({"input": "hi", "context": {"a": 1}}), ok("hi", json!({"a": 1})))]
    #[case::text_only(json!({"input": "hi"}), ok("hi", json!({})))]
    #[case::context_only(json!({"context": {"a": 1}}), ok("", json!({"a": 1})))]
    #[case::empty_body(Value::Null, ok("", json!({})))]
    #[case::empty_object(json!({}), ok("", json!({})))]
    #[case::null_fields(json!({"input": null, "context": null}), ok("", json!({})))]
    #[case::object_input(json!({"input": {"a": 1}}), invalid())]
    #[case::number_input(json!({"input": 3}), invalid())]
    #[case::list_context(json!({"input": "x", "context": [1]}), invalid())]
    #[case::unknown_field(json!({"a": 1}), malformed())]
    #[case::array(json!([1]), malformed())]
    fn start_bodies(#[case] body: Value, #[case] want: Result<(String, Map<String, Value>), BodyError>) {
        let got = parse_start(body).map_err(|e| match e {
            BodyError::Malformed(_) => BodyError::Malformed(String::new()),
            BodyError::InvalidInput(_) => BodyError::InvalidInput(String::new()),
        });
        assert_eq!(got, want);
    }

    #[test]
    fn describes_an_agent() {
        let src = r#"
name: refund
version: 1.0.0
description: Refunds
types:
  Refund:
    one of:
      - approve
      - reject: { reason: text }
tools:
  issue_refund: { confirm: admin }
ask:
  admin: pause
  lead: { http: { url: "https://x.example/ask" } }
steps:
  decide:
    ask: lead
    question: Refund?
    choices: Refund
    allow_other: true
    next:
      approve: pay
      reject: done
      other: done
  pay:
    tool: issue_refund
  done:
    return: ok
"#;
        let agent = agenz::AgentBuilder::from_source(src, None).skip_registration_check().build().unwrap();
        let d = agent_description(agent.program());
        assert_eq!(d["name"], "refund");
        assert_eq!(d["version"], "1.0.0");
        assert_eq!(d["description"], "Refunds");
        assert_eq!(d["input_schema"]["type"], "string");
        assert_eq!(d["can_pause"], true);
        assert_eq!(d["asks"]["decide"]["site"], "step");
        assert_eq!(d["asks"]["decide"]["people"], json!(["lead"]));
        assert_eq!(d["asks"]["decide"]["allow_other"], true);
        assert!(d["asks"]["decide"]["answer_schema"].is_object(), "{d}");
        let confirm = d["asks"].as_object().unwrap().values().find(|a| a["site"] == "confirm").unwrap();
        assert_eq!(confirm["tool"], "issue_refund");
        assert_eq!(d["people"], json!([{"name": "admin", "channel": "pause"}, {"name": "lead", "channel": "http"}]));
        assert!(!d.to_string().contains("x.example"), "channel configs stay out: {d}");
        assert_eq!(d["requires"]["tools"], json!(["issue_refund"]));
    }

    #[rstest]
    #[case::answers(json!({"answers": {"k": "v"}}), true)]
    #[case::empty_answers(json!({"answers": {}}), false)]
    #[case::missing(json!({}), false)]
    #[case::not_object(json!({"answers": ["v"]}), false)]
    #[case::extra_field(json!({"answers": {"k": 1}, "x": 1}), false)]
    fn resume_bodies(#[case] body: Value, #[case] ok: bool) {
        assert_eq!(parse_resume(body).is_ok(), ok);
    }

    #[rstest]
    #[case::duration("30s", Some(30_000))]
    #[case::bare_seconds("5", Some(5_000))]
    #[case::millis("250ms", Some(250))]
    #[case::capped("2h", Some(60_000))]
    #[case::garbage("soon", None)]
    fn waits(#[case] s: &str, #[case] want_ms: Option<u64>) {
        let got = parse_wait(s, Duration::from_secs(60)).ok().map(|d| d.as_millis() as u64);
        assert_eq!(got, want_ms);
    }

    #[rstest]
    #[case::absent(None, false)]
    #[case::bare(Some(""), true)]
    #[case::true_(Some("true"), true)]
    #[case::one(Some("1"), true)]
    #[case::false_(Some("false"), false)]
    #[case::zero(Some("0"), false)]
    fn flags(#[case] v: Option<&str>, #[case] want: bool) {
        assert_eq!(flag(v), want);
    }
}
