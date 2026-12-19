//! The run event stream: a stable, versioned JSON schema shared by all bindings.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ask::{AskRequest, Hook};
use crate::ids::{RunId, StepId};
use crate::result::RunResult;

/// Version of the event schema.
pub const EVENT_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    RunStarted {
        run_id: RunId,
        agent: String,
    },
    StepStarted {
        step: StepId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<u32>,
    },
    Token {
        step: StepId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<u32>,
        text: String,
    },
    ToolCalled {
        step: StepId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<u32>,
        tool: String,
        call_id: String,
        input: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    StateUpdated {
        field: String,
        value: Value,
    },
    AskPending {
        request: AskRequest,
    },
    /// A `say:` hook told `to` something; sent once it is delivered.
    Said {
        step: StepId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<u32>,
        to: String,
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metadata: Option<Value>,
        hook: Hook,
    },
    StepEnded {
        step: StepId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<u32>,
        duration_ms: u64,
        /// The `_meta` of the step's result, when it has one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meta: Option<crate::meta::Meta>,
    },
    RunEnded {
        result: RunResult,
    },
}

impl Event {
    pub fn type_name(&self) -> &'static str {
        match self {
            Event::RunStarted { .. } => "run_started",
            Event::StepStarted { .. } => "step_started",
            Event::Token { .. } => "token",
            Event::ToolCalled { .. } => "tool_called",
            Event::StateUpdated { .. } => "state_updated",
            Event::AskPending { .. } => "ask_pending",
            Event::Said { .. } => "said",
            Event::StepEnded { .. } => "step_ended",
            Event::RunEnded { .. } => "run_ended",
        }
    }
}

/// An event with its per-run sequence number.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub v: u32,
    pub seq: u64,
    pub run_id: RunId,
    #[serde(flatten)]
    pub event: Event,
}
