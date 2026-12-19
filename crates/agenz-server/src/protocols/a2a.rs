//! A2A: an Agent Card per agent and the JSON-RPC binding at `POST /a2a/{agent}`.
//!
//! **Pinned version:** A2A specification **v1.0.1** (git tag `v1.0.1` of
//! a2aproject/A2A, `specification/a2a.proto`, package `lf.a2a.v1`); protocol version
//! `1.0` in `A2A-Version` and `AgentInterface.protocolVersion`. See
//! `docs/design/protocol-research.md` §1. JSON uses the ProtoJSON names: PascalCase
//! methods, camelCase fields, `TASK_STATE_*` / `ROLE_*` enum values, oneof parts
//! without a `kind` discriminator.
//!
//! Mapping: run = task, run id = task id. Status: running → `TASK_STATE_WORKING`
//! (`TASK_STATE_SUBMITTED` while queued), paused → `TASK_STATE_INPUT_REQUIRED` with a
//! status message holding, per pending ask, a text part (the question) and a data part
//! (the `AskRequest`), completed → `TASK_STATE_COMPLETED` with the output as artifact
//! `output`, failed → `TASK_STATE_FAILED` with the error, stopped by a cancel →
//! `TASK_STATE_CANCELED`, stopped by a limit → `TASK_STATE_COMPLETED` with the partial
//! result as artifact `partial`. An output that is a string is a text part; any other
//! JSON is a data part.
//!
//! Input: a new task's `$input` is the text of its message's text parts, joined by
//! newlines (empty when it has none); the message's first data part that is an object
//! is `$context` (the server then merges in the caller's token claims). Answers: a
//! message with `taskId` carries a data part keyed by ask key (optionally wrapped in
//! `{"answers": {...}}`); a data part that is not keyed by pending asks, or plain text,
//! answers the only pending ask.

use agenz::{AskRequest, EventEnvelope, Program, RunId, RunResult, RunStatus};
use serde_json::{Map, Value, json};

use super::iso8601;

/// Protocol version this server speaks (`A2A-Version`, `AgentInterface.protocolVersion`).
pub const PROTOCOL_VERSION: &str = "1.0";
/// The specification release the mapping follows.
pub const SPEC_RELEASE: &str = "1.0.1";

pub const WORKING: &str = "TASK_STATE_WORKING";
pub const SUBMITTED: &str = "TASK_STATE_SUBMITTED";
pub const INPUT_REQUIRED: &str = "TASK_STATE_INPUT_REQUIRED";
pub const COMPLETED: &str = "TASK_STATE_COMPLETED";
pub const FAILED: &str = "TASK_STATE_FAILED";
pub const CANCELED: &str = "TASK_STATE_CANCELED";

/// A JSON-RPC / A2A error.
#[derive(Clone, Debug, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    /// `google.rpc.ErrorInfo.reason`.
    pub reason: &'static str,
    pub metadata: Map<String, Value>,
}

impl RpcError {
    fn new(code: i64, reason: &'static str, message: impl Into<String>) -> Self {
        RpcError { code, message: message.into(), reason, metadata: Map::new() }
    }

    pub fn meta(mut self, k: &str, v: impl Into<String>) -> Self {
        self.metadata.insert(k.into(), Value::String(v.into()));
        self
    }

    pub fn parse_error(detail: impl Into<String>) -> Self {
        Self::new(-32700, "PARSE_ERROR", detail)
    }
    pub fn invalid_request(detail: impl Into<String>) -> Self {
        Self::new(-32600, "INVALID_REQUEST", detail)
    }
    pub fn method_not_found(method: &str) -> Self {
        Self::new(-32601, "METHOD_NOT_FOUND", format!("method `{method}` not found")).meta("method", method)
    }
    pub fn invalid_params(detail: impl Into<String>) -> Self {
        Self::new(-32602, "INVALID_PARAMS", detail)
    }
    pub fn internal(detail: impl Into<String>) -> Self {
        Self::new(-32603, "INTERNAL", detail)
    }
    /// Overloaded (sent with HTTP 429 and `Retry-After`); outside A2A's reserved range.
    pub fn overloaded(detail: impl Into<String>) -> Self {
        Self::new(-32000, "RESOURCE_EXHAUSTED", detail)
    }
    pub fn task_not_found(id: &str) -> Self {
        Self::new(-32001, "TASK_NOT_FOUND", "Task not found").meta("taskId", id)
    }
    pub fn not_cancelable(id: &str, state: &str) -> Self {
        Self::new(-32002, "TASK_NOT_CANCELABLE", format!("Task is in state {state} and cannot be canceled"))
            .meta("taskId", id)
    }
    pub fn push_not_supported() -> Self {
        Self::new(-32003, "PUSH_NOTIFICATION_NOT_SUPPORTED", "Push notifications are not supported")
    }
    pub fn unsupported(detail: impl Into<String>) -> Self {
        Self::new(-32004, "UNSUPPORTED_OPERATION", detail)
    }
    pub fn extended_card_not_configured() -> Self {
        Self::new(-32007, "EXTENDED_AGENT_CARD_NOT_CONFIGURED", "No extended agent card is configured")
    }
    pub fn version_not_supported(got: &str) -> Self {
        Self::new(
            -32009,
            "VERSION_NOT_SUPPORTED",
            format!("A2A version `{got}` is not supported; this server speaks {PROTOCOL_VERSION}"),
        )
        .meta("requestedVersion", got)
        .meta("supportedVersions", PROTOCOL_VERSION)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "message": self.message,
            "data": [{
                "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                "reason": self.reason,
                "domain": "a2a-protocol.org",
                "metadata": self.metadata,
            }]
        })
    }
}

/// A JSON-RPC success response.
pub fn success(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

/// A JSON-RPC error response.
pub fn failure(id: &Value, e: &RpcError) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": e.to_json()})
}

/// A parsed JSON-RPC request.
#[derive(Clone, Debug, PartialEq)]
pub struct Rpc {
    pub id: Value,
    pub method: String,
    pub params: Value,
}

/// Parse a request body. On error, also returns the request id when it was readable.
pub fn parse_rpc(body: &[u8]) -> Result<Rpc, (Value, RpcError)> {
    let v: Value =
        serde_json::from_slice(body).map_err(|e| (Value::Null, RpcError::parse_error(format!("invalid JSON: {e}"))))?;
    let Value::Object(mut o) = v else {
        return Err((
            Value::Null,
            RpcError::invalid_request("the request must be a JSON-RPC 2.0 object (batches are not supported)"),
        ));
    };
    let id = match o.remove("id") {
        Some(id @ (Value::String(_) | Value::Number(_))) => id,
        Some(Value::Null) | None => return Err((Value::Null, RpcError::invalid_request("a request needs an `id`"))),
        Some(_) => return Err((Value::Null, RpcError::invalid_request("`id` must be a string or a number"))),
    };
    if o.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err((id, RpcError::invalid_request("`jsonrpc` must be \"2.0\"")));
    }
    let method = match o.remove("method") {
        Some(Value::String(m)) => m,
        _ => return Err((id, RpcError::invalid_request("`method` must be a string"))),
    };
    let params = o.remove("params").unwrap_or_else(|| json!({}));
    if !params.is_object() {
        return Err((id, RpcError::invalid_params("`params` must be an object")));
    }
    Ok(Rpc { id, method, params })
}

/// Check the `A2A-Version` header (or `?A2A-Version=`). Absent means 0.3 (spec §3.6.1).
pub fn check_version(v: Option<&str>) -> Result<(), RpcError> {
    let v = v.map(str::trim).unwrap_or_default();
    let effective = if v.is_empty() { "0.3" } else { v };
    let mut parts = effective.split('.');
    match (parts.next(), parts.next()) {
        (Some("1"), Some("0") | None) => Ok(()),
        _ => Err(RpcError::version_not_supported(effective)),
    }
}

/// The supported methods.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    SendMessage,
    SendStreamingMessage,
    GetTask,
    CancelTask,
}

pub fn method(name: &str) -> Result<Method, RpcError> {
    Ok(match name {
        "SendMessage" => Method::SendMessage,
        "SendStreamingMessage" => Method::SendStreamingMessage,
        "GetTask" => Method::GetTask,
        "CancelTask" => Method::CancelTask,
        "ListTasks" | "SubscribeToTask" => {
            return Err(RpcError::unsupported(format!("`{name}` is not supported by this server")));
        }
        "CreateTaskPushNotificationConfig"
        | "GetTaskPushNotificationConfig"
        | "ListTaskPushNotificationConfigs"
        | "DeleteTaskPushNotificationConfig" => return Err(RpcError::push_not_supported()),
        "GetExtendedAgentCard" => return Err(RpcError::extended_card_not_configured()),
        other => return Err(RpcError::method_not_found(other)),
    })
}

/// `SendMessage` / `SendStreamingMessage` params.
#[derive(Clone, Debug, PartialEq)]
pub struct Send {
    pub message_id: String,
    pub task_id: Option<String>,
    pub context_id: Option<String>,
    /// The text parts, joined by newlines.
    pub text: Option<String>,
    /// The first data part whose value is an object.
    pub data: Option<Map<String, Value>>,
    /// `configuration.returnImmediately` (default false: wait for a terminal or
    /// interrupted state).
    pub return_immediately: bool,
}

pub fn parse_send(params: &Value) -> Result<Send, RpcError> {
    let msg = params
        .get("message")
        .and_then(Value::as_object)
        .ok_or_else(|| RpcError::invalid_params("missing `message`"))?;
    let s = |k: &str| msg.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    let message_id = s("messageId").ok_or_else(|| RpcError::invalid_params("`message.messageId` is required"))?;
    let parts = msg
        .get("parts")
        .and_then(Value::as_array)
        .ok_or_else(|| RpcError::invalid_params("`message.parts` is required"))?;
    if parts.is_empty() {
        return Err(RpcError::invalid_params("`message.parts` must not be empty"));
    }
    let mut data = None;
    let mut texts: Vec<String> = Vec::new();
    for p in parts {
        if let Some(Value::Object(d)) = p.get("data")
            && data.is_none()
        {
            data = Some(d.clone());
        } else if let Some(t) = p.get("text").and_then(Value::as_str) {
            texts.push(t.to_string());
        }
    }
    let text = (!texts.is_empty()).then(|| texts.join("\n"));
    let return_immediately =
        params.pointer("/configuration/returnImmediately").and_then(Value::as_bool).unwrap_or(false);
    Ok(Send { message_id, task_id: s("taskId"), context_id: s("contextId"), text, data, return_immediately })
}

/// A new task's run: `$input` (the text parts) and `$context` (the data part).
pub fn start_input(m: &Send) -> (String, Map<String, Value>) {
    (m.text.clone().unwrap_or_default(), m.data.clone().unwrap_or_default())
}

/// The answers a message to an input-required task carries.
pub fn answers(m: &Send, pending: &[AskRequest]) -> Result<Map<String, Value>, RpcError> {
    let single = |v: Value| -> Result<Map<String, Value>, RpcError> {
        match pending {
            [only] => Ok([(only.key.clone(), v)].into_iter().collect()),
            _ => Err(RpcError::invalid_params(
                "several asks are pending: send a data part keyed by ask key, e.g. {\"answers\": {\"<key>\": <value>}}",
            )),
        }
    };
    match (&m.data, &m.text) {
        (Some(d), _) => {
            if let (1, Some(Value::Object(a))) = (d.len(), d.get("answers")) {
                return Ok(a.clone());
            }
            let keyed =
                !d.is_empty() && d.keys().all(|k| pending.iter().any(|p| &p.key == k || p.ask_id.as_str() == k));
            if keyed { Ok(d.clone()) } else { single(Value::Object(d.clone())) }
        }
        (None, Some(t)) => single(Value::String(t.clone())),
        (None, None) => Err(RpcError::invalid_params("the message carries no answer")),
    }
}

/// `GetTask` / `CancelTask` params: the task id.
pub fn task_id(params: &Value) -> Result<String, RpcError> {
    params.get("id").and_then(Value::as_str).map(str::to_string).ok_or_else(|| RpcError::invalid_params("missing `id`"))
}

/// The task state of a run result.
pub fn task_state(r: &RunResult) -> &'static str {
    match r.status {
        RunStatus::Running => WORKING,
        RunStatus::Paused => INPUT_REQUIRED,
        RunStatus::Completed => COMPLETED,
        RunStatus::Failed => FAILED,
        RunStatus::Stopped if r.meta.stopped_by.as_deref() == Some("cancelled") => CANCELED,
        RunStatus::Stopped => COMPLETED,
    }
}

fn agent_message(r: &RunResult, ctx: &str, parts: Vec<Value>) -> Value {
    json!({
        "messageId": format!("{}-{}-{}", r.run_id, r.status.as_str(), r.meta.steps),
        "role": "ROLE_AGENT",
        "taskId": r.run_id,
        "contextId": ctx,
        "parts": parts,
    })
}

/// `TaskStatus` of a run result. `now_ms` stamps it.
pub fn status(r: &RunResult, ctx: &str, now_ms: u64) -> Value {
    let state = task_state(r);
    let mut st = json!({"state": state, "timestamp": iso8601(now_ms)});
    let parts: Vec<Value> = match r.status {
        RunStatus::Paused => r
            .pending
            .iter()
            .flat_map(|a| {
                [
                    json!({"text": a.question}),
                    json!({"data": a, "mediaType": "application/json", "metadata": {"agenz": {"kind": "ask_request", "key": a.key}}}),
                ]
            })
            .collect(),
        RunStatus::Failed => match &r.error {
            Some(e) => vec![json!({"text": e.to_string()}), json!({"data": e, "mediaType": "application/json"})],
            None => vec![json!({"text": "the run failed"})],
        },
        RunStatus::Stopped if state == CANCELED => vec![json!({"text": "the run was cancelled"})],
        _ => vec![],
    };
    if !parts.is_empty() {
        st["message"] = agent_message(r, ctx, parts);
    }
    st
}

/// The part carrying a result: a text part for a string, a data part for other JSON.
pub fn value_part(v: &Value) -> Value {
    match v {
        Value::String(s) => json!({"text": s, "mediaType": "text/plain"}),
        other => json!({"data": other, "mediaType": "application/json"}),
    }
}

/// Artifacts of a run result: its output (`output`) or the partial result (`partial`).
pub fn artifacts(r: &RunResult) -> Vec<Value> {
    let (id, desc, value) = match (r.status, &r.output, &r.partial) {
        (RunStatus::Completed, Some(o), _) => ("output", "The result of the run's last step", o),
        (RunStatus::Stopped, _, Some(p)) if task_state(r) == COMPLETED => {
            ("partial", "The current result when a limit stopped the run", p)
        }
        _ => return vec![],
    };
    vec![json!({
        "artifactId": id,
        "name": id,
        "description": desc,
        "parts": [value_part(value)],
    })]
}

/// A `Task` for a run result.
pub fn task(r: &RunResult, ctx: &str, now_ms: u64) -> Value {
    let mut t = json!({
        "id": r.run_id,
        "contextId": ctx,
        "status": status(r, ctx, now_ms),
        "metadata": {"agenz": {"agent": r.agent, "status": r.status, "meta": r.meta}},
    });
    let arts = artifacts(r);
    if !arts.is_empty() {
        t["artifacts"] = Value::Array(arts);
    }
    t
}

/// A `Task` that is queued (`SUBMITTED`) or running (`WORKING`).
pub fn pending_task(run_id: RunId, ctx: &str, agent: &str, queued: bool, now_ms: u64) -> Value {
    json!({
        "id": run_id,
        "contextId": ctx,
        "status": {"state": if queued { SUBMITTED } else { WORKING }, "timestamp": iso8601(now_ms)},
        "metadata": {"agenz": {"agent": agent, "status": "running"}},
    })
}

/// The `StreamResponse`s for one Agenz event of a streamed task: nothing until
/// `run_ended`, then the artifact (if any) and the final status update.
pub fn stream_events(env: &EventEnvelope, ctx: &str, now_ms: u64) -> Vec<Value> {
    let agenz::Event::RunEnded { result: r } = &env.event else { return vec![] };
    let mut out: Vec<Value> = artifacts(r)
        .into_iter()
        .map(|a| json!({"artifactUpdate": {"taskId": r.run_id, "contextId": ctx, "artifact": a, "append": false, "lastChunk": true}}))
        .collect();
    out.push(json!({"statusUpdate": {"taskId": r.run_id, "contextId": ctx, "status": status(r, ctx, now_ms)}}));
    out
}

/// How the Agent Card advertises authentication.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CardSecurity {
    pub api_key: bool,
    pub jwt_issuer: Option<String>,
}

/// What the Agent Card says about the `urn:agenz:a2a:v1` extension.
const EXTENSION: &str = "Text parts of a new task's message are the run's input text; its first object data part is the run's context. The output is the `output` artifact: a text part when the result is a string, else a data part. An input-required task lists each pending ask as a data part (an Agenz AskRequest); answer with a data part keyed by the ask's `key`, or with text when one ask is pending.";

/// The Agent Card of an agent served at `url` (the JSON-RPC endpoint): text in (and an
/// optional JSON context), JSON or text out.
pub fn agent_card(p: &Program, url: &str, sec: &CardSecurity) -> Value {
    let description = p.description.clone().unwrap_or_else(|| format!("Agenz agent `{}`", p.name));
    let input_modes = ["text/plain", "application/json"];
    let output_modes = ["application/json", "text/plain"];
    let mut card = json!({
        "name": p.name,
        "description": description,
        "version": p.version.clone().unwrap_or_else(|| "0.0.0".into()),
        "supportedInterfaces": [{"url": url, "protocolBinding": "JSONRPC", "protocolVersion": PROTOCOL_VERSION}],
        "capabilities": {
            "streaming": true,
            "pushNotifications": false,
            "extendedAgentCard": false,
            "extensions": [{
                "uri": "urn:agenz:a2a:v1",
                "description": EXTENSION,
                "required": false,
                "params": {"digest": p.digest, "canPause": p.can_pause()},
            }],
        },
        "defaultInputModes": input_modes,
        "defaultOutputModes": output_modes,
        "skills": [{
            "id": p.name,
            "name": p.name,
            "description": description,
            "tags": ["agenz"],
            "inputModes": input_modes,
            "outputModes": output_modes,
        }],
    });
    let mut schemes = Map::new();
    let mut reqs = Vec::new();
    if sec.api_key {
        schemes.insert(
            "apiKey".into(),
            json!({"apiKeySecurityScheme": {"location": "header", "name": "X-API-Key", "description": "An API key."}}),
        );
        reqs.push(json!({"schemes": {"apiKey": {"list": []}}}));
    }
    if sec.api_key || sec.jwt_issuer.is_some() {
        let mut http = json!({"scheme": "Bearer", "description": "An API key or a JWT as a bearer token."});
        if sec.jwt_issuer.is_some() {
            http["bearerFormat"] = json!("JWT");
        }
        schemes.insert("bearer".into(), json!({"httpAuthSecurityScheme": http}));
        reqs.push(json!({"schemes": {"bearer": {"list": []}}}));
    }
    if let Some(iss) = &sec.jwt_issuer {
        schemes.insert(
            "oidc".into(),
            json!({"openIdConnectSecurityScheme": {"openIdConnectUrl": format!("{}/.well-known/openid-configuration", iss.trim_end_matches('/'))}}),
        );
    }
    if !schemes.is_empty() {
        card["securitySchemes"] = Value::Object(schemes);
        card["securityRequirements"] = Value::Array(reqs);
    }
    card
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenz::model::{ErrorKind, RunMeta};
    use agenz::{AskRequest, RunError};
    use rstest::rstest;

    fn result(status: RunStatus, stopped_by: Option<&str>) -> RunResult {
        let run_id = RunId::new();
        RunResult {
            run_id,
            output_meta: None,
            agent: "a".into(),
            status,
            output: (status == RunStatus::Completed).then(|| json!({"x": 1})),
            partial: (status == RunStatus::Stopped).then(|| json!({"x": 0})),
            pending: if status == RunStatus::Paused { vec![ask(run_id, "s")] } else { vec![] },
            error: (status == RunStatus::Failed).then(|| RunError::new(ErrorKind::Host, "boom")),
            meta: RunMeta { stopped_by: stopped_by.map(str::to_string), ..Default::default() },
        }
    }

    fn ask(run_id: RunId, key: &str) -> AskRequest {
        serde_json::from_value(json!({
            "ask_id": key, "key": key, "run_id": run_id, "step": "s", "to": "user", "kind": {"type": "ask"},
            "question": "ok?", "choices": [], "pick": "one", "min": 0, "allow_other": false,
            "answer_schema": {"enum": ["yes", "no"]}
        }))
        .unwrap()
    }

    #[rstest]
    #[case::running(RunStatus::Running, None, WORKING, None, false)]
    #[case::paused(RunStatus::Paused, None, INPUT_REQUIRED, None, true)]
    #[case::completed(RunStatus::Completed, None, COMPLETED, Some("output"), false)]
    #[case::failed(RunStatus::Failed, None, FAILED, None, true)]
    #[case::cancelled(RunStatus::Stopped, Some("cancelled"), CANCELED, None, true)]
    #[case::stopped_by_limit(RunStatus::Stopped, Some("timeout:run"), COMPLETED, Some("partial"), false)]
    fn status_to_task(
        #[case] status: RunStatus,
        #[case] stopped_by: Option<&str>,
        #[case] state: &str,
        #[case] artifact: Option<&str>,
        #[case] has_message: bool,
    ) {
        let r = result(status, stopped_by);
        let t = task(&r, "ctx", 0);
        assert_eq!(t["id"], json!(r.run_id));
        assert_eq!(t["contextId"], "ctx");
        assert_eq!(t["status"]["state"], state);
        assert_eq!(t["status"]["timestamp"], "1970-01-01T00:00:00.000Z");
        assert_eq!(t["artifacts"][0]["artifactId"].as_str(), artifact);
        assert_eq!(t["status"].get("message").is_some(), has_message);
        if status == RunStatus::Paused {
            let parts = &t["status"]["message"]["parts"];
            assert_eq!(parts[0]["text"], "ok?");
            assert_eq!(parts[1]["data"]["key"], "s");
            assert_eq!(t["status"]["message"]["role"], "ROLE_AGENT");
        }
    }

    #[rstest]
    #[case::ok(br#"{"jsonrpc":"2.0","id":1,"method":"GetTask","params":{"id":"x"}}"#, None)]
    #[case::no_params(br#"{"jsonrpc":"2.0","id":"a","method":"GetTask"}"#, None)]
    #[case::bad_json(b"{", Some(-32700))]
    #[case::batch(br#"[{"jsonrpc":"2.0","id":1,"method":"GetTask"}]"#, Some(-32600))]
    #[case::no_id(br#"{"jsonrpc":"2.0","method":"GetTask"}"#, Some(-32600))]
    #[case::wrong_version(br#"{"jsonrpc":"1.0","id":1,"method":"GetTask"}"#, Some(-32600))]
    #[case::no_method(br#"{"jsonrpc":"2.0","id":1}"#, Some(-32600))]
    #[case::params_not_object(br#"{"jsonrpc":"2.0","id":1,"method":"GetTask","params":[1]}"#, Some(-32602))]
    fn rpc_envelopes(#[case] body: &[u8], #[case] code: Option<i64>) {
        assert_eq!(parse_rpc(body).err().map(|(_, e)| e.code), code);
    }

    #[rstest]
    #[case::v1_0(Some("1.0"), true)]
    #[case::major_only(Some("1"), true)]
    #[case::absent_is_0_3(None, false)]
    #[case::empty_is_0_3(Some(""), false)]
    #[case::v0_3(Some("0.3"), false)]
    #[case::v2(Some("2.0"), false)]
    fn versions(#[case] header: Option<&str>, #[case] ok: bool) {
        let r = check_version(header);
        assert_eq!(r.is_ok(), ok);
        if let Err(e) = r {
            assert_eq!(e.code, -32009);
        }
    }

    #[rstest]
    #[case::send("SendMessage", Ok(Method::SendMessage))]
    #[case::stream("SendStreamingMessage", Ok(Method::SendStreamingMessage))]
    #[case::get("GetTask", Ok(Method::GetTask))]
    #[case::cancel("CancelTask", Ok(Method::CancelTask))]
    #[case::list("ListTasks", Err(-32004))]
    #[case::subscribe("SubscribeToTask", Err(-32004))]
    #[case::push("CreateTaskPushNotificationConfig", Err(-32003))]
    #[case::extended_card("GetExtendedAgentCard", Err(-32007))]
    #[case::v0_3_name("message/send", Err(-32601))]
    #[case::unknown("Frobnicate", Err(-32601))]
    fn methods(#[case] name: &str, #[case] want: Result<Method, i64>) {
        assert_eq!(method(name).map_err(|e| e.code), want);
    }

    fn msg(text: Option<&str>, data: Option<Value>) -> Send {
        Send {
            message_id: "m".into(),
            task_id: None,
            context_id: None,
            text: text.map(str::to_string),
            data: data.map(|d| d.as_object().unwrap().clone()),
            return_immediately: false,
        }
    }

    #[rstest]
    #[case::keyed(msg(None, Some(json!({"a": "yes"}))), &["a"], Some(json!({"a": "yes"})))]
    #[case::keyed_by_person(msg(None, Some(json!({"a@x": "yes"}))), &["a@x", "a@y"], Some(json!({"a@x": "yes"})))]
    #[case::wrapped(msg(None, Some(json!({"answers": {"b": 1}}))), &["a", "b"], Some(json!({"b": 1})))]
    #[case::value_for_single_ask(msg(None, Some(json!({"partial": {"amount": 4}}))), &["a"], Some(json!({"a": {"partial": {"amount": 4}}})))]
    #[case::text_for_single_ask(msg(Some("approve"), None), &["a"], Some(json!({"a": "approve"})))]
    #[case::data_wins_over_text(msg(Some("ignored"), Some(json!({"a": "yes"}))), &["a"], Some(json!({"a": "yes"})))]
    #[case::text_with_two_asks(msg(Some("yes"), None), &["a", "b"], None)]
    #[case::empty(msg(None, None), &["a"], None)]
    fn answer_parts(#[case] m: Send, #[case] pending: &[&str], #[case] want: Option<Value>) {
        let run_id = RunId::new();
        let pending: Vec<AskRequest> = pending.iter().map(|k| ask(run_id, k)).collect();
        assert_eq!(answers(&m, &pending).ok().map(Value::Object), want);
    }

    #[rstest]
    #[case::text_parts(json!([{"text": "hi"}, {"text": "there"}]), "hi\nthere", json!({}))]
    #[case::text_and_context(json!([{"text": "hi"}, {"data": {"customer_id": "c1"}}]), "hi", json!({"customer_id": "c1"}))]
    #[case::first_object_data_part(json!([{"data": [1]}, {"data": {"a": 1}}, {"data": {"b": 2}}, {"text": "t"}]), "t", json!({"a": 1}))]
    #[case::no_text(json!([{"data": {"a": 1}}]), "", json!({"a": 1}))]
    #[case::other_parts(json!([{"url": "https://x/y.png"}]), "", json!({}))]
    fn new_task_input(#[case] parts: Value, #[case] input: &str, #[case] context: Value) {
        let p = json!({"message": {"messageId": "m1", "role": "ROLE_USER", "parts": parts}});
        let s = parse_send(&p).unwrap();
        assert_eq!(start_input(&s), (input.to_string(), context.as_object().unwrap().clone()));
    }

    #[rstest]
    #[case::text(json!("done"), json!({"text": "done", "mediaType": "text/plain"}))]
    #[case::object(json!({"a": 1}), json!({"data": {"a": 1}, "mediaType": "application/json"}))]
    #[case::list(json!([1, 2]), json!({"data": [1, 2], "mediaType": "application/json"}))]
    #[case::number(json!(3), json!({"data": 3, "mediaType": "application/json"}))]
    fn output_parts(#[case] output: Value, #[case] part: Value) {
        let mut r = result(RunStatus::Completed, None);
        r.output = Some(output);
        assert_eq!(artifacts(&r)[0]["parts"][0], part);
    }

    #[rstest]
    #[case::no_message(json!({}))]
    #[case::no_message_id(json!({"message": {"parts": [{"text": "x"}]}}))]
    #[case::no_parts(json!({"message": {"messageId": "m", "parts": []}}))]
    fn bad_send_params(#[case] p: Value) {
        assert_eq!(parse_send(&p).unwrap_err().code, -32602);
    }

    #[rstest]
    #[case::none(CardSecurity::default(), &[])]
    #[case::api_keys(CardSecurity { api_key: true, jwt_issuer: None }, &["apiKey", "bearer"])]
    #[case::jwt(CardSecurity { api_key: false, jwt_issuer: Some("https://iss".into()) }, &["bearer", "oidc"])]
    fn card_security(#[case] sec: CardSecurity, #[case] schemes: &[&str]) {
        let src = "name: card\nversion: 2.1.0\nsteps:\n  done:\n    return: { result: $input }\n";
        let agent = agenz::AgentBuilder::from_source(src, None).build().unwrap();
        let card = agent_card(agent.program(), "http://h/a2a/card", &sec);
        assert_eq!(card["supportedInterfaces"][0]["protocolVersion"], "1.0");
        assert_eq!(card["supportedInterfaces"][0]["protocolBinding"], "JSONRPC");
        assert_eq!(card["version"], "2.1.0");
        assert_eq!(card["defaultInputModes"], json!(["text/plain", "application/json"]));
        assert_eq!(card["defaultOutputModes"], json!(["application/json", "text/plain"]));
        assert!(card.to_string().find("inputSchema").is_none(), "no input schema any more");
        let mut got: Vec<String> = card
            .get("securitySchemes")
            .and_then(Value::as_object)
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default();
        got.sort();
        assert_eq!(got, schemes);
    }
}
