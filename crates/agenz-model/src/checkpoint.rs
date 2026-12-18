//! Checkpoints: serialized run state sufficient to resume in another process.
//!
//! A run is a set of threads (see `docs/design/07-execution.md`). Thread 0 is the main
//! flow. `next: [a, b]` starts one branch thread per target; each runs its own chain
//! of steps on a snapshot of state, buffers its writes, and stops at the step where
//! the branches meet (the join), where its writes are delivered. The thread that
//! forked moves to the join and runs it once its `wait:` is met.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::ask::AskRequest;
use crate::chat::Usage;
use crate::error::RunError;
use crate::ids::{Digest, RunId, StepId};
use crate::patch::Write;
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
    /// `$input`: always text.
    pub input: String,
    /// `$context`: facts the app passed in.
    #[serde(default)]
    pub context: Map<String, Value>,
    /// The main state: set fields only; unset fields are absent.
    pub state: IndexMap<String, Value>,
    /// Every thread that has not finished; thread 0 (main) first.
    pub threads: Vec<Thread>,
    /// Runs per step (`$run.runs`).
    pub runs: IndexMap<String, u32>,
    pub steps_executed: u32,
    pub active_time_ms: u64,
    pub started_at_ms: u64,
    pub updated_at_ms: u64,
    /// Outstanding asks (when paused).
    #[serde(default)]
    pub pending: Vec<AskRequest>,
    /// Answers received and not yet used, by ask key.
    #[serde(default)]
    pub answers: IndexMap<String, Value>,
    #[serde(default)]
    pub usage: Usage,
    /// Ask deadlines already started (ask key -> unix ms).
    #[serde(default)]
    pub ask_deadlines: IndexMap<String, u64>,
    /// The terminal result, once the run ended.
    #[serde(default)]
    pub result: Option<RunResult>,
}

impl Checkpoint {
    pub fn main(&self) -> Option<&Thread> {
        self.threads.iter().find(|t| t.id == MAIN_THREAD)
    }
}

/// The id of the main thread.
pub const MAIN_THREAD: u32 = 0;

/// One line of execution.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    pub id: u32,
    pub status: ThreadStatus,
    /// The step this thread runs next, or is running (re-run on resume, with its
    /// progress). `None` once the thread is done.
    pub at: Option<StepId>,
    /// The result of the last step this thread ran: the run's output, for the main
    /// thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<Value>,
    /// For a branch thread: where it came from and where it stops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<Branch>,
    /// Work done inside the current step, so a resumed step does not repeat it:
    /// finished `for_each` items, a prompt step's conversation and confirmed calls,
    /// answers already used. Owned by the engine; opaque here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RunError>,
}

/// A branch thread's place in its parallel group.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Branch {
    /// The thread that started the group.
    pub parent: u32,
    /// The step whose `next:` started the group.
    pub fork: StepId,
    /// Counts the groups a step has started, so a fork step run again in a cycle starts
    /// a new group.
    pub group: u32,
    /// The branch's place in the group (its target's position in `next:`): the merge
    /// order.
    pub index: u32,
    /// The step where the branches meet. The branch stops on reaching it.
    pub join: StepId,
    /// State as the branch sees it: the snapshot taken when the group started, plus
    /// the branch's own writes.
    pub state: IndexMap<String, Value>,
    /// The branch's writes, in order, merged into the parent when it delivers.
    pub writes: Vec<Write>,
    /// Fields the branch may still write (computed by the loader per branch), so steps
    /// reading them know to wait.
    pub may_write: Vec<String>,
    /// The join went ahead without this branch (`wait: first` or a list). A detached
    /// branch still running when the run ends is cancelled; others are waited for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub detached: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    /// Ready to run, or running.
    Running,
    /// Waiting for branch results (`wait:`).
    Waiting,
    /// Waiting for a person.
    Paused,
    /// A branch that reached its join; its writes are waiting to merge.
    Delivered,
    /// A branch that failed; steps waiting on it fail unless it delivered an empty
    /// result through `on_error: skip`.
    Failed,
}
