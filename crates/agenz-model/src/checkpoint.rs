//! Checkpoints: serialized run state sufficient to resume in another process.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ask::AskRequest;
use crate::chat::Usage;
use crate::error::RunError;
use crate::ids::{Digest, RunId, StepId};
use crate::result::{RunResult, RunStatus};

/// Checkpoint format version.
pub const CHECKPOINT_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentRef {
    pub name: String,
    pub version: Option<String>,
    pub digest: Digest,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub schema_version: u32,
    pub agent: AgentRef,
    pub run_id: RunId,
    /// Optimistic-concurrency counter; `save` is compare-and-set on it.
    pub version: u64,
    pub status: RunStatus,
    pub input: Value,
    /// Set fields only; unset fields are absent.
    pub state: IndexMap<String, Value>,
    pub cursor: Cursor,
    pub visits: IndexMap<String, u32>,
    pub steps_executed: u32,
    pub active_time_ms: u64,
    pub started_at_ms: u64,
    pub updated_at_ms: u64,
    /// Outstanding asks (when paused).
    #[serde(default)]
    pub pending: Vec<AskRequest>,
    /// Answers received for the current step (main flow), by ask key.
    #[serde(default)]
    pub answers: IndexMap<String, Value>,
    #[serde(default)]
    pub usage: Usage,
    /// Whether `limits.on_limit: <step>` was already taken.
    #[serde(default)]
    pub limit_jumped: bool,
    /// Step value of the last executed step (for implicit outputs).
    #[serde(default)]
    pub last_value: Option<Value>,
    /// Ask deadlines already started (ask key -> unix ms).
    #[serde(default)]
    pub ask_deadlines: IndexMap<String, u64>,
    /// The terminal result, once the run ended.
    #[serde(default)]
    pub result: Option<RunResult>,
}

/// Where a run is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "at", rename_all = "snake_case")]
pub enum Cursor {
    /// About to execute (or re-execute, on resume) `step`.
    Step {
        step: StepId,
        stack: Vec<Frame>,
    },
    /// Inside a `parallel` or `map` group.
    Fork(ForkState),
    Finished,
}

/// One call-stack frame: where `return` continues, and who called.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    /// The `then` step; `None` returns to the enclosing branch's join.
    pub then: Option<StepId>,
    pub caller: StepId,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ForkState {
    /// The `parallel` or `map` step.
    pub step: StepId,
    /// The main call stack at the fork.
    pub stack: Vec<Frame>,
    pub branches: Vec<BranchState>,
    /// Active time spent in this group so far (for the group timeout).
    #[serde(default)]
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BranchState {
    pub index: u32,
    pub status: BranchStatus,
    /// The step the branch is at (when pending, running or paused).
    pub at: Option<StepId>,
    pub stack: Vec<Frame>,
    /// Buffered writes, merged at the join in branch order.
    pub writes: Vec<crate::patch::Write>,
    /// Branch-local bindings (the `map` item).
    pub locals: IndexMap<String, Value>,
    /// Answers for the branch's current step, by ask key.
    pub answers: IndexMap<String, Value>,
    /// Visits made by this branch (shared limits are counted on the run).
    #[serde(default)]
    pub last_value: Option<Value>,
    pub result: Option<Value>,
    pub error: Option<RunError>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BranchStatus {
    Pending,
    Running,
    Paused,
    Succeeded,
    Failed,
    Cancelled,
}

impl BranchStatus {
    pub fn is_done(self) -> bool {
        matches!(self, BranchStatus::Succeeded | BranchStatus::Failed | BranchStatus::Cancelled)
    }
}
