//! AG-UI: `POST /agui/{agent}` takes a `RunAgentInput` and answers with an AG-UI event
//! stream over SSE (one event JSON per `data:` line).
//!
//! **Pinned version:** AG-UI specification **1.0** (`PROTOCOL_VERSION = "1.0"`;
//! `@ag-ui/core` 1.0.5; schema `docs/spec/1.0/schema.json` at ag-ui-protocol/ag-ui
//! commit `2e9bd5d40296de0e76c87836ca5b3bd004aee290`). See
//! `docs/design/protocol-research.md` §2.
//!
//! Mapping of Agenz events:
//!
//! | Agenz | AG-UI |
//! |---|---|
//! | `run_started` | `RUN_STARTED` (`protocolVersion: "1.0"`, Agenz run id in `metadata`) |
//! | `step_started` / `step_ended` | `STEP_STARTED` / `STEP_FINISHED` (`stepName` = step id, `#branch` inside forks) |
//! | `token` | `TEXT_MESSAGE_START` on the step's first token, `TEXT_MESSAGE_CONTENT` per token, `TEXT_MESSAGE_END` when the step ends |
//! | `tool_called` | `TOOL_CALL_START`, `TOOL_CALL_ARGS` (input JSON), `TOOL_CALL_END`, `TOOL_CALL_RESULT` (output JSON or the error) |
//! | `state_updated` | `STATE_DELTA` with one JSON Patch `add` of the field |
//! | `ask_pending` | collected; the run's `RUN_FINISHED` carries them as interrupts |
//! | `run_ended` completed | `RUN_FINISHED` with `result` = the output (any JSON), `outcome: success` |
//! | `run_ended` paused | `RUN_FINISHED` with `outcome: { type: interrupt, interrupts }`, one per pending ask |
//! | `run_ended` stopped by cancel | `RUN_FINISHED` with `outcome: cancelled` |
//! | `run_ended` stopped by a limit | `RUN_FINISHED` with `result` = the partial result, `outcome: success`, `metadata.agenz.stopped_by` |
//! | `run_ended` failed | `RUN_ERROR` with `code` = error kind |
//!
//! Interrupts: `id` is `<agenz run id>/<ask key>`, `reason` is `agenz.ask`,
//! `message` the question, `responseSchema` the answer schema, `expiresAt` the ask
//! deadline, and `metadata.agenz` the whole `AskRequest`. The client resumes with a new
//! `RunAgentInput` whose `resume` lists every interrupt: `resolved` with `payload` = the
//! answer, or `cancelled`, which cancels the Agenz run.
//!
//! Run input for a new run: `$input` is the text of the latest `user` message (its
//! `content` string, or its text parts joined by newlines; empty when there is none).
//! `$context` is `forwardedProps.context` when it is an object (the server then merges
//! in the caller's token claims). AG-UI's own `context` entries (descriptions for a
//! model) and `state` are not used.

use agenz::model::ErrorKind;
use agenz::{AskRequest, Event, EventEnvelope, RunId, RunResult, RunStatus};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use super::{iso8601, text_of};

pub const PROTOCOL_VERSION: &str = "1.0";

/// What a `RunAgentInput` asks for.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    Start {
        /// `$input`: the latest user message's text.
        input: String,
        /// `$context`: `forwardedProps.context`.
        context: Map<String, Value>,
    },
    Resume {
        run_id: RunId,
        answers: Map<String, Value>,
    },
    /// Every interrupt was answered `cancelled` (or at least one was).
    Cancel {
        run_id: RunId,
    },
}

/// A parsed `RunAgentInput`.
#[derive(Clone, Debug, PartialEq)]
pub struct RunAgentInput {
    pub thread_id: String,
    pub run_id: String,
    pub request: Request,
}

fn interrupt_id(run_id: RunId, key: &str) -> String {
    format!("{run_id}/{key}")
}

fn last_user_text(messages: &[Value]) -> Option<String> {
    let m = messages.iter().rev().find(|m| m.get("role").and_then(Value::as_str) == Some("user"))?;
    match m.get("content")? {
        Value::String(s) => Some(s.clone()),
        Value::Array(parts) => {
            let texts: Vec<&str> = parts
                .iter()
                .filter(|p| p.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect();
            if texts.is_empty() { None } else { Some(texts.join("\n")) }
        }
        _ => None,
    }
}

/// Parse a `RunAgentInput`.
pub fn parse_input(body: &Value) -> Result<RunAgentInput, String> {
    let Value::Object(o) = body else { return Err("RunAgentInput must be a JSON object".into()) };
    let str_field = |k: &str| -> Result<String, String> {
        match o.get(k) {
            Some(Value::String(s)) if !s.is_empty() => Ok(s.clone()),
            Some(_) => Err(format!("`{k}` must be a non-empty string")),
            None => Err(format!("missing `{k}`")),
        }
    };
    let thread_id = str_field("threadId")?;
    let run_id = str_field("runId")?;
    if let Some(v) = o.get("protocolVersion") {
        let v = v.as_str().ok_or("`protocolVersion` must be a string")?;
        if v.split('.').next() != Some("1") {
            return Err(format!("unsupported AG-UI protocol version `{v}`; this server speaks {PROTOCOL_VERSION}"));
        }
    }
    let messages: Vec<Value> = match o.get("messages") {
        None | Some(Value::Null) => vec![],
        Some(Value::Array(a)) => a.clone(),
        Some(_) => return Err("`messages` must be an array".into()),
    };

    let resume = match o.get("resume") {
        None | Some(Value::Null) => vec![],
        Some(Value::Array(a)) => a.clone(),
        Some(_) => return Err("`resume` must be an array".into()),
    };
    if !resume.is_empty() {
        let mut target: Option<RunId> = None;
        let mut answers = Map::new();
        let mut cancelled = false;
        for (i, e) in resume.iter().enumerate() {
            let id =
                e.get("interruptId").and_then(Value::as_str).ok_or(format!("resume[{i}]: missing `interruptId`"))?;
            let (run, key) =
                id.split_once('/').ok_or(format!("resume[{i}]: `{id}` is not an interrupt of this server"))?;
            let run =
                RunId::parse(run).map_err(|_| format!("resume[{i}]: `{id}` is not an interrupt of this server"))?;
            if target.is_some_and(|t| t != run) {
                return Err("`resume` answers interrupts of different runs".into());
            }
            target = Some(run);
            match e.get("status").and_then(Value::as_str) {
                Some("resolved") => {
                    answers.insert(key.to_string(), e.get("payload").cloned().unwrap_or(Value::Null));
                }
                Some("cancelled") => cancelled = true,
                _ => return Err(format!("resume[{i}]: `status` must be `resolved` or `cancelled`")),
            }
        }
        let run_id_target = target.expect("resume is not empty");
        let request = if cancelled {
            Request::Cancel { run_id: run_id_target }
        } else {
            Request::Resume { run_id: run_id_target, answers }
        };
        return Ok(RunAgentInput { thread_id, run_id, request });
    }

    let context = match o.get("forwardedProps").and_then(|f| f.get("context")) {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Err("`forwardedProps.context` must be an object (the run's $context)".into()),
    };
    let input = last_user_text(&messages).unwrap_or_default();
    Ok(RunAgentInput { thread_id, run_id, request: Request::Start { input, context } })
}

/// Maps the events of one Agenz invocation to the AG-UI events of one AG-UI run.
pub struct Mapper {
    thread_id: String,
    run_id: String,
    /// Open text messages: `step#branch` -> message id.
    open: IndexMap<String, String>,
    messages: u64,
    started: bool,
    finished: bool,
}

fn step_name(step: &str, branch: Option<u32>) -> String {
    match branch {
        Some(b) => format!("{step}#{b}"),
        None => step.to_string(),
    }
}

/// JSON Pointer escaping of one reference token (RFC 6901).
fn pointer_token(s: &str) -> String {
    s.replace('~', "~0").replace('/', "~1")
}

fn kind_code(k: ErrorKind) -> String {
    serde_json::to_value(k).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| format!("{k:?}"))
}

impl Mapper {
    pub fn new(thread_id: &str, run_id: &str) -> Self {
        Mapper {
            thread_id: thread_id.into(),
            run_id: run_id.into(),
            open: IndexMap::new(),
            messages: 0,
            started: false,
            finished: false,
        }
    }

    /// Whether a terminal event (`RUN_FINISHED` or `RUN_ERROR`) was produced.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// `RUN_STARTED`.
    pub fn run_started(&mut self, agenz_run: RunId, agent: &str) -> Value {
        self.started = true;
        json!({
            "type": "RUN_STARTED",
            "threadId": self.thread_id,
            "runId": self.run_id,
            "protocolVersion": PROTOCOL_VERSION,
            "metadata": {"agenz": {"run_id": agenz_run, "agent": agent}},
        })
    }

    fn close_message(&mut self, key: &str, out: &mut Vec<Value>) {
        if let Some(id) = self.open.shift_remove(key) {
            out.push(json!({"type": "TEXT_MESSAGE_END", "messageId": id}));
        }
    }

    fn close_all(&mut self, out: &mut Vec<Value>) {
        for (_, id) in std::mem::take(&mut self.open) {
            out.push(json!({"type": "TEXT_MESSAGE_END", "messageId": id}));
        }
    }

    /// The AG-UI events for one Agenz event.
    pub fn map(&mut self, env: &EventEnvelope) -> Vec<Value> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        match &env.event {
            Event::RunStarted { run_id, agent } => {
                if !self.started {
                    out.push(self.run_started(*run_id, agent));
                }
            }
            Event::StepStarted { step, branch } => {
                out.push(json!({"type": "STEP_STARTED", "stepName": step_name(step, *branch)}));
            }
            Event::StepEnded { step, branch, .. } => {
                let name = step_name(step, *branch);
                self.close_message(&name, &mut out);
                out.push(json!({"type": "STEP_FINISHED", "stepName": name}));
            }
            Event::Token { step, branch, text } => {
                if text.is_empty() {
                    return out;
                }
                let key = step_name(step, *branch);
                let id = match self.open.get(&key) {
                    Some(id) => id.clone(),
                    None => {
                        self.messages += 1;
                        let id = format!("{}-msg-{}", self.run_id, self.messages);
                        out.push(json!({"type": "TEXT_MESSAGE_START", "messageId": id, "role": "assistant"}));
                        self.open.insert(key, id.clone());
                        id
                    }
                };
                out.push(json!({"type": "TEXT_MESSAGE_CONTENT", "messageId": id, "delta": text}));
            }
            Event::ToolCalled { step, branch, tool, call_id, input, output, error } => {
                let call = format!("{}-{call_id}", self.run_id);
                let mut start = json!({"type": "TOOL_CALL_START", "toolCallId": call, "toolCallName": tool});
                if let Some(parent) = self.open.get(&step_name(step, *branch)) {
                    start["parentMessageId"] = json!(parent);
                }
                out.push(start);
                out.push(json!({"type": "TOOL_CALL_ARGS", "toolCallId": call, "delta": input.to_string()}));
                out.push(json!({"type": "TOOL_CALL_END", "toolCallId": call}));
                let content = match (output, error) {
                    (Some(o), _) => text_of(o),
                    (None, Some(e)) => format!("error: {e}"),
                    (None, None) => "null".to_string(),
                };
                out.push(json!({"type": "TOOL_CALL_RESULT", "messageId": format!("{call}-result"), "toolCallId": call, "content": content, "role": "tool"}));
            }
            Event::StateUpdated { field, value } => {
                out.push(json!({"type": "STATE_DELTA", "delta": [{"op": "add", "path": format!("/{}", pointer_token(field)), "value": value}]}));
            }
            Event::AskPending { .. } => {}
            // Told to a named person, not necessarily the one watching the run: the app
            // decides whether to show it.
            Event::Said { step, branch, to, message, metadata, hook } => {
                let mut value = json!({"step": step_name(step, *branch), "to": to, "message": message, "hook": hook});
                if let Some(m) = metadata {
                    value["metadata"] = m.clone();
                }
                out.push(json!({"type": "CUSTOM", "name": "agenz.said", "value": value}));
            }
            Event::RunEnded { result } => out.extend(self.finish(result)),
        }
        out
    }

    /// The closing events for a run result.
    pub fn finish(&mut self, r: &RunResult) -> Vec<Value> {
        let mut out = Vec::new();
        if self.finished {
            return out;
        }
        if !self.started {
            out.push(self.run_started(r.run_id, &r.agent));
        }
        self.close_all(&mut out);
        self.finished = true;
        let base = |outcome: Value| json!({"type": "RUN_FINISHED", "threadId": self.thread_id, "runId": self.run_id, "outcome": outcome});
        match r.status {
            RunStatus::Completed => {
                let mut ev = base(json!({"type": "success"}));
                ev["result"] = json!(r.output.clone().unwrap_or_default());
                out.push(ev);
            }
            RunStatus::Paused => {
                let interrupts: Vec<Value> = r.pending.iter().map(|a| interrupt(r.run_id, a)).collect();
                out.push(base(json!({"type": "interrupt", "interrupts": interrupts})));
            }
            RunStatus::Stopped if r.meta.stopped_by.as_deref() == Some("cancelled") => {
                out.push(base(json!({"type": "cancelled"})));
            }
            RunStatus::Stopped => {
                let mut ev = base(json!({"type": "success"}));
                ev["result"] = json!(r.partial.clone().unwrap_or_default());
                ev["metadata"] = json!({"agenz": {"status": "stopped", "stopped_by": r.meta.stopped_by}});
                out.push(ev);
            }
            RunStatus::Failed => {
                let (message, code) = match &r.error {
                    Some(e) => (e.to_string(), kind_code(e.kind)),
                    None => ("the run failed".to_string(), "failed".to_string()),
                };
                out.push(json!({"type": "RUN_ERROR", "message": message, "code": code}));
            }
            RunStatus::Running => {
                out.push(json!({"type": "RUN_ERROR", "message": "the run ended without a result", "code": "internal"}));
            }
        }
        out
    }

    /// A `RUN_ERROR` for a stream that cannot finish normally.
    pub fn error(&mut self, message: &str, code: &str) -> Vec<Value> {
        if self.finished {
            return vec![];
        }
        self.finished = true;
        let mut out = Vec::new();
        self.close_all(&mut out);
        out.push(json!({"type": "RUN_ERROR", "message": message, "code": code}));
        out
    }
}

fn interrupt(run_id: RunId, a: &AskRequest) -> Value {
    let mut v = json!({
        "id": interrupt_id(run_id, &a.key),
        "reason": "agenz.ask",
        "message": a.question,
        "responseSchema": a.answer_schema,
        "metadata": {"agenz": a},
    });
    if let Some(ms) = a.deadline_ms {
        v["expiresAt"] = json!(iso8601(ms));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenz::RunError;
    use agenz::model::RunMeta;
    use rstest::rstest;

    fn env(run_id: RunId, event: Event) -> EventEnvelope {
        EventEnvelope { v: 1, seq: 1, run_id, event }
    }

    fn types(events: &[Value]) -> Vec<&str> {
        events.iter().map(|e| e["type"].as_str().unwrap()).collect()
    }

    #[rstest]
    #[case::run_started(Event::RunStarted { run_id: RunId::new(), agent: "a".into() }, &["RUN_STARTED"])]
    #[case::step_started(Event::StepStarted { step: "s".into(), branch: Some(2) }, &["STEP_STARTED"])]
    #[case::step_ended(Event::StepEnded { step: "s".into(), branch: None, duration_ms: 3, meta: None }, &["STEP_FINISHED"])]
    #[case::first_token(Event::Token { step: "s".into(), branch: None, text: "hi".into() }, &["TEXT_MESSAGE_START", "TEXT_MESSAGE_CONTENT"])]
    #[case::empty_token(Event::Token { step: "s".into(), branch: None, text: String::new() }, &[])]
    #[case::tool(
        Event::ToolCalled { step: "s".into(), branch: None, tool: "t".into(), call_id: "c1".into(), input: json!({"q": 1}), output: Some(json!({"r": 2})), error: None },
        &["TOOL_CALL_START", "TOOL_CALL_ARGS", "TOOL_CALL_END", "TOOL_CALL_RESULT"]
    )]
    #[case::state(Event::StateUpdated { field: "count".into(), value: json!(2) }, &["STATE_DELTA"])]
    #[case::said(Event::Said { step: "s".into(), branch: None, to: "lead".into(), message: "done".into(), metadata: None, hook: agenz::model::Hook::After }, &["CUSTOM"])]
    fn event_mapping(#[case] event: Event, #[case] want: &[&str]) {
        let mut m = Mapper::new("t", "r");
        let out = m.map(&env(RunId::new(), event));
        assert_eq!(types(&out), want);
    }

    fn result(status: RunStatus, stopped_by: Option<&str>) -> RunResult {
        let run_id = RunId::new();
        let ask: AskRequest = serde_json::from_value(json!({
            "ask_id": "s", "key": "s", "run_id": run_id, "step": "s", "to": "user", "kind": {"type": "ask"},
            "question": "ok?", "choices": [], "pick": "one", "min": 0, "allow_other": false,
            "answer_schema": {"enum": ["yes"]}, "deadline_ms": 0
        }))
        .unwrap();
        RunResult {
            run_id,
            output_meta: None,
            agent: "a".into(),
            status,
            output: (status == RunStatus::Completed).then(|| json!({"x": 1})),
            partial: (status == RunStatus::Stopped).then(|| json!("so far")),
            pending: if status == RunStatus::Paused { vec![ask] } else { vec![] },
            error: (status == RunStatus::Failed).then(|| RunError::new(ErrorKind::Timeout, "slow")),
            meta: RunMeta { stopped_by: stopped_by.map(str::to_string), ..Default::default() },
        }
    }

    #[rstest]
    #[case::completed(RunStatus::Completed, None, "RUN_FINISHED", Some("success"))]
    #[case::paused(RunStatus::Paused, None, "RUN_FINISHED", Some("interrupt"))]
    #[case::cancelled(RunStatus::Stopped, Some("cancelled"), "RUN_FINISHED", Some("cancelled"))]
    #[case::stopped_by_limit(RunStatus::Stopped, Some("max_steps"), "RUN_FINISHED", Some("success"))]
    #[case::failed(RunStatus::Failed, None, "RUN_ERROR", None)]
    fn run_ended_mapping(
        #[case] status: RunStatus,
        #[case] stopped_by: Option<&str>,
        #[case] kind: &str,
        #[case] outcome: Option<&str>,
    ) {
        let r = result(status, stopped_by);
        let mut m = Mapper::new("t", "r");
        m.map(&env(r.run_id, Event::RunStarted { run_id: r.run_id, agent: "a".into() }));
        m.map(&env(r.run_id, Event::Token { step: "s".into(), branch: None, text: "x".into() }));
        let out = m.map(&env(r.run_id, Event::RunEnded { result: r.clone() }));
        assert_eq!(types(&out), ["TEXT_MESSAGE_END", kind], "open messages close first");
        let last = out.last().unwrap();
        assert_eq!(last["outcome"]["type"].as_str(), outcome);
        match status {
            RunStatus::Completed => assert_eq!(last["result"], json!({"x": 1})),
            RunStatus::Paused => {
                let i = &last["outcome"]["interrupts"][0];
                assert_eq!(i["id"], format!("{}/s", r.run_id));
                assert_eq!(i["message"], "ok?");
                assert_eq!(i["responseSchema"], json!({"enum": ["yes"]}));
                assert_eq!(i["expiresAt"], "1970-01-01T00:00:00.000Z");
            }
            RunStatus::Failed => assert_eq!(last["code"], "timeout"),
            RunStatus::Stopped if stopped_by == Some("max_steps") => assert_eq!(last["result"], "so far"),
            _ => {}
        }
        assert!(m.is_finished());
        assert!(
            m.map(&env(r.run_id, Event::StepStarted { step: "s".into(), branch: None })).is_empty(),
            "nothing after the end"
        );
    }

    #[rstest]
    #[case::plain("count", "/count")]
    #[case::slash("a/b", "/a~1b")]
    #[case::tilde("a~b", "/a~0b")]
    fn state_delta_paths(#[case] field: &str, #[case] path: &str) {
        let mut m = Mapper::new("t", "r");
        let out = m.map(&env(RunId::new(), Event::StateUpdated { field: field.into(), value: json!(1) }));
        assert_eq!(out[0]["delta"], json!([{"op": "add", "path": path, "value": 1}]));
    }

    #[test]
    fn text_message_lifecycle() {
        let id = RunId::new();
        let mut m = Mapper::new("t", "r");
        let a = m.map(&env(id, Event::Token { step: "s".into(), branch: None, text: "he".into() }));
        let b = m.map(&env(id, Event::Token { step: "s".into(), branch: None, text: "llo".into() }));
        assert_eq!(types(&b), ["TEXT_MESSAGE_CONTENT"]);
        assert_eq!(a[0]["messageId"], b[0]["messageId"]);
        let c = m.map(&env(id, Event::StepEnded { step: "s".into(), branch: None, duration_ms: 1, meta: None }));
        assert_eq!(types(&c), ["TEXT_MESSAGE_END", "STEP_FINISHED"]);
    }

    fn input(extra: Value) -> Value {
        let mut v = json!({"threadId": "t", "runId": "r", "messages": [{"id": "1", "role": "user", "content": "hi"}]});
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        v
    }

    fn start(input: &str, context: Value) -> Option<Request> {
        Some(Request::Start { input: input.into(), context: context.as_object().unwrap().clone() })
    }

    #[rstest]
    #[case::user_message(input(json!({})), start("hi", json!({})))]
    #[case::latest_user_message(input(json!({"messages": [
        {"id": "1", "role": "user", "content": "first"}, {"id": "2", "role": "assistant", "content": "a"},
        {"id": "3", "role": "user", "content": "second"}, {"id": "4", "role": "assistant", "content": "b"}]})),
        start("second", json!({})))]
    #[case::content_parts(input(json!({"messages": [{"id": "1", "role": "user", "content": [{"type": "text", "text": "a"}, {"type": "binary", "mimeType": "image/png"}, {"type": "text", "text": "b"}]}]})),
        start("a\nb", json!({})))]
    #[case::no_user_message(input(json!({"messages": []})), start("", json!({})))]
    #[case::forwarded_context(input(json!({"forwardedProps": {"context": {"customer_id": "c1"}}})), start("hi", json!({"customer_id": "c1"})))]
    #[case::agui_context_ignored(input(json!({"context": [{"description": "d", "value": "v"}], "state": {"s": 1}})), start("hi", json!({})))]
    #[case::missing_thread(json!({"runId": "r"}), None)]
    #[case::bad_version(input(json!({"protocolVersion": "2.0"})), None)]
    #[case::bad_context(input(json!({"forwardedProps": {"context": "c1"}})), None)]
    #[case::bad_messages(input(json!({"messages": {}})), None)]
    #[case::foreign_interrupt(input(json!({"resume": [{"interruptId": "x", "status": "resolved"}]})), None)]
    #[case::bad_status(input(json!({"resume": [{"interruptId": format!("{}/k", RunId::new()), "status": "maybe"}]})), None)]
    fn run_inputs(#[case] body: Value, #[case] want: Option<Request>) {
        assert_eq!(parse_input(&body).ok().map(|r| r.request), want);
    }

    #[rstest]
    #[case::resolved("resolved", false)]
    #[case::cancelled("cancelled", true)]
    fn resume_inputs(#[case] status: &str, #[case] cancel: bool) {
        let id = RunId::new();
        let body =
            input(json!({"resume": [{"interruptId": format!("{id}/review"), "status": status, "payload": "approve"}]}));
        let want = if cancel {
            Request::Cancel { run_id: id }
        } else {
            Request::Resume { run_id: id, answers: json!({"review": "approve"}).as_object().unwrap().clone() }
        };
        assert_eq!(parse_input(&body).unwrap().request, want);
    }
}
