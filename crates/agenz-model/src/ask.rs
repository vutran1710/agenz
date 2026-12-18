//! Requests for human input.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{AskId, RunId, StepId};
pub use crate::program::SelectMode;

/// What the person asked receives, and what a paused run reports as pending.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AskRequest {
    pub ask_id: AskId,
    /// Key to answer by in `resume`: the ask id, plus `#<branch>` inside a fork.
    pub key: String,
    pub run_id: RunId,
    pub step: StepId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<u32>,
    /// Who is asked: `caller` (a plain `ask(...)`) or a name from the agent's `humans:`.
    pub to: String,
    pub question: String,
    pub choices: Vec<Choice>,
    pub select: SelectMode,
    pub min: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
    pub custom: bool,
    /// JSON Schema of a valid answer, so hosts can render it without knowing the agent.
    pub answer_schema: Value,
    /// When the ask times out (unix ms), if it has a timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
}

/// One offered choice.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    /// The value to answer with. For payload variants this is the variant name; the
    /// answer is then `{ "<Variant>": { ...payload } }`.
    pub value: Value,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema of the payload form, for sum variants with payload fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<Value>,
}
