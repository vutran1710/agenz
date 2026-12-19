//! Questions put to people: `ask:` steps, inline `ask.<person>(...)` calls and tool
//! confirmations.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{AskId, RunId, StepId};
pub use crate::program::{Need, Pick};

/// What the person asked receives, and what a paused run reports as pending.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AskRequest {
    /// The declaration in `Program::asks`.
    pub ask_id: AskId,
    /// What `resume` answers it by. The step name for an `ask:` step (`refund`);
    /// `<step>.<path>` for an inline ask (`send.with.body`); `<step>.confirm` for a tool confirmation
    /// (`<step>.confirm.<n>` for the n-th confirmed call a prompt step's model makes).
    /// When several people are asked, each gets their own request, `<key>@<person>`.
    pub key: String,
    pub run_id: RunId,
    pub step: StepId,
    /// Who is asked: a name from the agent's `ask:` block, or `user`.
    pub to: String,
    pub kind: AskKind,
    pub question: String,
    pub choices: Vec<Choice>,
    pub pick: Pick,
    pub min: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
    pub allow_other: bool,
    /// JSON Schema of a valid answer, so hosts can render it without knowing the agent.
    pub answer_schema: Value,
    /// When the ask times out (unix ms), if it has a timeout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
}

/// What a person told something by a `say:` hook receives. Nothing is answered.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SayRequest {
    /// `<step>#<n>.<hook>.<person>` (`<step>#<n>.<branch>.…` in a parallel branch):
    /// the same on every delivery attempt of one message.
    pub key: String,
    pub run_id: RunId,
    pub step: StepId,
    /// Who is told: a name from the agent's `ask:` block, or `user`.
    pub to: String,
    pub message: String,
    /// Structured data sent with the message (`{ message, metadata }`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    /// When it was sent: before the step's action, after the step, or on an edge.
    pub hook: Hook,
}

/// When a `say:` hook fires.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hook {
    /// `say_before:`: the step has its input; its action has not run.
    Before,
    /// `say:`: the step succeeded.
    After,
    /// A case's, or `on_error`'s, `say:`: the run takes that edge.
    Edge,
    /// A prompt step's model called its say tool.
    Tool,
}

impl Hook {
    pub fn as_str(self) -> &'static str {
        match self {
            Hook::Before => "before",
            Hook::After => "after",
            Hook::Edge => "edge",
            Hook::Tool => "tool",
        }
    }
}

/// An ask, or a confirmation before a tool call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AskKind {
    Ask,
    /// Answer `yes` to make the call, `no` to skip it.
    Confirm {
        tool: String,
        input: Value,
    },
}

/// One offered choice.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Choice {
    /// The value to answer with. For a choice that carries fields this is its name;
    /// the answer is then `{ "<name>": { ...fields } }`.
    pub value: Value,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema of the fields to fill in, for a choice that carries fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<Value>,
}

/// The key of a free-text answer: `{ "other": "..." }`.
pub const OTHER: &str = "other";
