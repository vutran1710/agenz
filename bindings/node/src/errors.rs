//! Errors thrown to JavaScript.
//!
//! The message of every error this addon throws is a JSON object
//! `{"agenz": 1, "code": "<Code>", "message": "...", ...details}`; the wrapper turns it
//! into `AgentError`, `LoadError` or `RegistrationError`.

use agenz::{AgentError, EngineError};
use serde_json::{Map, Value, json};

/// A JavaScript error carrying `code`, `message` and details.
pub fn raise(code: &str, message: impl Into<String>, mut details: Map<String, Value>) -> napi::Error {
    details.insert("agenz".into(), json!(1));
    details.insert("code".into(), json!(code));
    details.insert("message".into(), json!(message.into()));
    napi::Error::new(napi::Status::GenericFailure, Value::Object(details).to_string())
}

fn details(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        _ => Map::new(),
    }
}

pub fn agent_error(e: AgentError) -> napi::Error {
    let message = e.to_string();
    match e {
        AgentError::Io(_) => raise("Io", message, Map::new()),
        AgentError::Config(_) => raise("Config", message, Map::new()),
        AgentError::Load(le) => {
            raise("Load", message, details(json!({ "origin": le.origin, "diagnostics": le.diagnostics })))
        }
        AgentError::Registration(r) => raise("Registration", message, details(json!({ "registration": r }))),
        AgentError::Engine(ee) => engine_error(ee),
    }
}

fn engine_error(e: EngineError) -> napi::Error {
    let message = e.to_string();
    match e {
        EngineError::UnknownRun(id) => raise("UnknownRun", message, details(json!({ "runId": id.to_string() }))),
        EngineError::NotPaused { run_id, status } => {
            raise("NotPaused", message, details(json!({ "runId": run_id.to_string(), "status": status })))
        }
        EngineError::InvalidAnswer { key, .. } => raise("InvalidAnswer", message, details(json!({ "key": key }))),
        EngineError::IncompatibleCheckpoint(_) => raise("IncompatibleCheckpoint", message, Map::new()),
        EngineError::WrongAgent(id, agent) => {
            raise("WrongAgent", message, details(json!({ "runId": id.to_string(), "agent": agent })))
        }
        EngineError::Store(_) => raise("Store", message, Map::new()),
    }
}

pub fn invalid_input(message: impl Into<String>) -> napi::Error {
    raise("InvalidInput", message, Map::new())
}

pub fn internal(message: impl Into<String>) -> napi::Error {
    raise("Internal", message, Map::new())
}

/// Serialize a value the core produced (never fails for core types).
pub fn to_json<T: serde::Serialize>(v: &T) -> napi::Result<String> {
    serde_json::to_string(v).map_err(|e| internal(format!("cannot serialize a result: {e}")))
}

#[cfg(test)]
mod tests {
    use agenz::model::{DiagCode, Diagnostic, StoreError};
    use agenz::{AgentError, EngineError, LoadErrors, RegistrationError, RunId};
    use rstest::rstest;
    use serde_json::{Value, json};

    use super::agent_error;

    fn run() -> RunId {
        RunId::parse("01890a5d-ac96-774b-bcce-b302099a8057").unwrap()
    }

    #[rstest]
    #[case::io(AgentError::Io("cannot read a.yaml".into()), "Io", None)]
    #[case::config(AgentError::Config("no path".into()), "Config", None)]
    #[case::load(
        AgentError::Load(LoadErrors {
            origin: Some("a.yaml".into()),
            diagnostics: vec![Diagnostic::new(DiagCode::UnknownStep, "steps.a.next", "no step `b`")],
        }),
        "Load",
        Some(("/diagnostics/0/code", json!("UnknownStep")))
    )]
    #[case::registration(
        AgentError::Registration(Box::new(RegistrationError { agent: "a".into(), missing_tools: vec!["t".into()], ..Default::default() })),
        "Registration",
        Some(("/registration/missing_tools", json!(["t"])))
    )]
    #[case::missing_gateways(
        AgentError::Registration(Box::new(RegistrationError { agent: "a".into(), missing_gateways: vec!["internal".into()], ..Default::default() })),
        "Registration",
        Some(("/registration/missing_gateways", json!(["internal"])))
    )]
    #[case::missing_people(
        AgentError::Registration(Box::new(RegistrationError { agent: "a".into(), missing_people: vec!["customer".into()], ..Default::default() })),
        "Registration",
        Some(("/registration/missing_people", json!(["customer"])))
    )]
    #[case::unknown_people(
        AgentError::Registration(Box::new(RegistrationError { agent: "a".into(), unknown_people: vec!["modrator".into()], ..Default::default() })),
        "Registration",
        Some(("/registration/unknown_people", json!(["modrator"])))
    )]
    #[case::missing_channels(
        AgentError::Registration(Box::new(RegistrationError { agent: "a".into(), missing_channels: vec!["oncall (slack)".into()], ..Default::default() })),
        "Registration",
        Some(("/registration/missing_channels", json!(["oncall (slack)"])))
    )]
    #[case::unknown_run(EngineError::UnknownRun(run()).into(), "UnknownRun", Some(("/runId", json!(run().to_string()))))]
    #[case::not_paused(
        EngineError::NotPaused { run_id: run(), status: "completed".into() }.into(),
        "NotPaused",
        Some(("/status", json!("completed")))
    )]
    #[case::invalid_answer(
        EngineError::InvalidAnswer { key: "review".into(), message: "not a choice".into() }.into(),
        "InvalidAnswer",
        Some(("/key", json!("review")))
    )]
    #[case::incompatible(EngineError::IncompatibleCheckpoint("digest".into()).into(), "IncompatibleCheckpoint", None)]
    #[case::wrong_agent(EngineError::WrongAgent(run(), "other".into()).into(), "WrongAgent", Some(("/agent", json!("other"))))]
    #[case::store(EngineError::Store(StoreError::Io("disk full".into())).into(), "Store", None)]
    fn agent_errors_become_coded_json(
        #[case] e: AgentError,
        #[case] code: &str,
        #[case] detail: Option<(&str, Value)>,
    ) {
        let message = e.to_string();
        let err = agent_error(e);
        let v: Value = serde_json::from_str(&err.reason).expect("the message is JSON");
        assert_eq!(v["agenz"], 1);
        assert_eq!(v["code"], code);
        assert_eq!(v["message"], message);
        if let Some((pointer, want)) = detail {
            assert_eq!(v.pointer(pointer), Some(&want), "{v}");
        }
    }
}
