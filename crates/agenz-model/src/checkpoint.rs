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
    /// What the user typed: `$run.input`, and the first step's `$input`.
    pub input: String,
    /// `$context`: facts the app passed in.
    #[serde(default)]
    pub context: Map<String, Value>,
    /// The main state: set fields only; unset fields are absent.
    pub state: IndexMap<String, Value>,
    /// `_meta` of each set state field, keyed like `state`. Missing (a checkpoint from
    /// before 0.5): confidence 1.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub metas: IndexMap<String, crate::meta::Meta>,
    /// Every thread that has not finished; thread 0 (main) first.
    pub threads: Vec<Thread>,
    /// Runs per step (`$run.runs`).
    pub runs: IndexMap<String, u32>,
    /// Times each step's `on_max` was taken, for its messages' keys.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub on_max_taken: IndexMap<String, u32>,
    /// `max_runs:<step>` once the main thread went to the end by that step's `on_max`:
    /// the completed run's `stopped_by`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_by: Option<String>,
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
    /// progress). For a delivered branch, its join. `None` once the main thread has
    /// reached the end of the run (it then waits for its branches before completing).
    pub at: Option<StepId>,
    /// The result of the last step this thread ran: the run's output, for the main
    /// thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<Value>,
    /// What the thread's next step receives as `$input`: what the step before it passed
    /// on. `None` on the main thread before its first step (it receives the run's
    /// text) and at a parallel join, which has no single previous step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// `_meta` of `input`; `None` reads as confidence 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_meta: Option<crate::meta::Meta>,
    /// `_meta` of `last`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_meta: Option<crate::meta::Meta>,
    /// For a branch thread: where it came from and where it stops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<Branch>,
    /// Work done inside the current step, so a resumed step does not repeat it: a
    /// prompt step's conversation and confirmed calls, the asks it waits on. Present
    /// from the moment the step is counted until it ends: a step with progress is
    /// re-run, never counted again. Owned by the engine; opaque here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<Value>,
    /// Why a branch failed (status `Failed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RunError>,
    /// The limit behind `error`, if any (`timeout:<step>`): becomes the run's
    /// `stopped_by` if the failure ends the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_by: Option<String>,
    /// Messages of the edge this thread took (`on_error: { to, say }`), told as its
    /// next step starts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub carry: Vec<crate::ask::SayRequest>,
    /// The error of the step that sent this thread on by `on_error`, until its next step
    /// starts: a step at its `max_runs` then fails the run with it, not ends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed: Option<RunError>,
}

/// A branch thread's place in its parallel group.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Branch {
    /// The thread that started the group.
    pub parent: u32,
    /// The step whose `next:` started the group.
    pub fork: StepId,
    /// The branch's first step (its target in `next:`).
    pub start: StepId,
    /// The group: the number of the fork step's run (`steps_executed` once it was
    /// counted), unique in the run and increasing, so a fork step run again in a cycle
    /// starts a new group and older groups merge first.
    pub group: u32,
    /// The branch's place in the group (its target's position in `next:`): the merge
    /// order.
    pub index: u32,
    /// The step where the branches meet. The branch stops on reaching it.
    pub join: StepId,
    /// State as the branch sees it: the snapshot taken when the group started, plus
    /// the branch's own writes.
    pub state: IndexMap<String, Value>,
    /// `_meta` of the fields in `state`.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub metas: IndexMap<String, crate::meta::Meta>,
    /// The branch's writes, in order, merged into the parent when it delivers.
    pub writes: Vec<Write>,
    /// Fields the branch may still write (computed by the loader per branch), so steps
    /// reading them know to wait.
    pub may_write: Vec<String>,
    /// A step went ahead without this branch (`wait: first` or a list). Detached
    /// branches are never waited for again: they merge if they deliver, and are
    /// cancelled if still running when the run (or their parent branch) ends; others
    /// are waited for.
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
    /// A branch that reached its join (after its own branches delivered); its writes
    /// are waiting to merge.
    Delivered,
    /// A branch that failed (`error`); a step waiting on it fails with that error, and
    /// so does the run if nothing consumed it before the run ends.
    Failed,
}

#[cfg(test)]
mod meta_tests {
    use serde_json::json;

    use super::*;

    /// A checkpoint written by 0.4.0 has no metadata: it loads, every value reads
    /// confidence 1, and it is written back without the new keys.
    #[test]
    fn old_checkpoint_loads() {
        let old = json!({
            "schema_version": 1,
            "agent": { "name": "a", "version": null, "digest": "d" },
            "run_id": "0190b3c4-0000-7000-8000-000000000000",
            "version": 3, "status": "paused", "input": "hi",
            "state": { "topic": "damaged" },
            "threads": [{ "id": 0, "status": "paused", "at": "clarify", "input": "hi", "last": "damaged" }],
            "runs": { "topic": 1 }, "steps_executed": 1,
            "active_time_ms": 5, "started_at_ms": 1, "updated_at_ms": 2
        });
        let cp: Checkpoint = serde_json::from_value(old).unwrap();
        assert!(cp.metas.is_empty());
        assert_eq!(cp.threads[0].input_meta, None);
        assert_eq!(cp.threads[0].last_meta, None);
        let back = serde_json::to_value(&cp).unwrap();
        assert!(back["threads"][0].get("input_meta").is_none(), "{back}");
        assert!(back["threads"][0].get("last_meta").is_none(), "{back}");
    }
}
