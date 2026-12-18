//! Run results.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ask::AskRequest;
use crate::chat::Usage;
use crate::error::RunError;
use crate::ids::RunId;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Only seen in stored checkpoints of runs in flight.
    Running,
    Paused,
    Completed,
    Failed,
    Stopped,
}

impl RunStatus {
    pub fn is_terminal(self) -> bool {
        matches!(self, RunStatus::Completed | RunStatus::Failed | RunStatus::Stopped)
    }
    pub fn as_str(self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::Paused => "paused",
            RunStatus::Completed => "completed",
            RunStatus::Failed => "failed",
            RunStatus::Stopped => "stopped",
        }
    }
}

/// What every way of running an agent ends in.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunResult {
    pub run_id: RunId,
    pub agent: String,
    pub status: RunStatus,
    /// `completed` only: the result of the last step that ran, or a `return` step's
    /// value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    /// `stopped` only: the current result when a limit stopped the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub partial: Option<Value>,
    /// `paused` only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<AskRequest>,
    /// `failed` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RunError>,
    pub meta: RunMeta,
}

#[derive(Clone, Debug, PartialEq, Default, Serialize, Deserialize)]
pub struct RunMeta {
    /// Step runs, all loops and `for_each` items included.
    pub steps: u32,
    /// Runs per step (`$run.runs.<step>`).
    pub runs: IndexMap<String, u32>,
    /// Working time; waiting for people excluded.
    pub active_time_ms: u64,
    pub usage: Usage,
    /// `max_steps`, `max_runs:<step>`, `timeout:<step>`, `timeout`, `wait_timeout`,
    /// `cancelled`, or null.
    pub stopped_by: Option<String>,
}
