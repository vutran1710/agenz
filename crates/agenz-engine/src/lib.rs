//! Agenz engine: executes a [`Program`] on Tokio.
//!
//! The engine reaches the outside world only through the ports: [`LlmAdapter`]s for
//! model calls, the [`Host`] for tools, custom steps and asks to people, and a
//! [`CheckpointStore`] for persistence.

mod ask;
mod exec;
mod fork;
mod llm;
mod run;
mod scope;
mod state;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use agenz_expr::Compiled;
use agenz_model::{
    AskId, AskKey, Checkpoint, EventEnvelope, Program, RunId, RunMeta, RunResult, RunStatus, StoreError, Ty, ValueExpr,
};
use agenz_ports::{CheckpointStore, Clock, Host, LlmAdapter, SystemClock};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

pub use crate::ask::validate_answer;

/// Receives every event of a run, in order.
pub type EventSink = Arc<dyn Fn(EventEnvelope) + Send + Sync>;

/// Environment variable lookup for `$env.X` in expressions.
pub type EnvFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// A mocked model result for an `llm` or `classify` step (used by tests).
#[derive(Clone, Debug, PartialEq)]
pub struct MockReply {
    /// The step's value, or an error message the step fails with.
    pub value: Result<Value, String>,
    /// Confidence for `classify` (default 1.0).
    pub confidence: Option<f64>,
    /// Simulated latency, counted toward the step timeout.
    pub delay: Option<Duration>,
}

/// Replaces model calls in tests.
pub trait StepMocks: Send + Sync {
    /// The mocked result for `step` at its `visit`-th execution (1-based), or `None`.
    fn reply(&self, step: &str, visit: u32) -> Option<MockReply>;
    /// Whether an `llm`/`classify` step without a mock is an error (rather than a real
    /// model call).
    fn strict(&self) -> bool {
        true
    }
}

/// How an engine behaves.
#[derive(Clone)]
pub struct EngineOptions {
    /// Save a checkpoint after every step (on for persistent stores).
    pub persist_every_step: bool,
    pub mocks: Option<Arc<dyn StepMocks>>,
    pub env: EnvFn,
    pub clock: Arc<dyn Clock>,
    /// How long a host callback may keep running after cancellation before it is
    /// abandoned.
    pub abandon_after: Duration,
}

impl Default for EngineOptions {
    fn default() -> Self {
        EngineOptions {
            persist_every_step: false,
            mocks: None,
            env: Arc::new(|k: &str| std::env::var(k).ok()),
            clock: Arc::new(SystemClock),
            abandon_after: Duration::from_secs(5),
        }
    }
}

/// Per-invocation options.
#[derive(Clone, Default)]
pub struct RunOptions {
    /// Use this id for a new run (default: a fresh UUID v7).
    pub run_id: Option<RunId>,
    pub events: Option<EventSink>,
    /// Cancelling this token stops the run with `stopped_by: cancelled`.
    pub cancel: Option<CancellationToken>,
    /// Resume a checkpoint written by a different program version when compatible.
    pub allow_upgrade: bool,
}

/// Errors that prevent a run from starting or resuming. Failures *during* a run are
/// reported in the [`RunResult`].
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum EngineError {
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("unknown run {0}")]
    UnknownRun(RunId),
    #[error("run {run_id} is {status}, not paused")]
    NotPaused { run_id: RunId, status: String },
    #[error("invalid answer for `{key}`: {message}")]
    InvalidAnswer { key: String, message: String },
    #[error("incompatible checkpoint: {0}")]
    IncompatibleCheckpoint(String),
    #[error("run {0} belongs to agent `{1}`")]
    WrongAgent(RunId, String),
    #[error(transparent)]
    Store(#[from] StoreError),
}

pub(crate) struct Inner {
    pub program: Arc<Program>,
    pub compiled: Arc<Compiled>,
    pub adapters: HashMap<String, Arc<dyn LlmAdapter>>,
    pub host: Arc<dyn Host>,
    pub store: Arc<dyn CheckpointStore>,
    pub opts: EngineOptions,
    /// Ask id -> the placeholder its answer is bound to in expressions.
    pub placeholders: HashMap<AskId, String>,
}

/// Executes runs of one program.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine").field("agent", &self.inner.program.name).finish()
    }
}

fn collect_placeholders(v: &ValueExpr, out: &mut HashMap<AskId, String>) {
    for e in v.exprs() {
        for (ph, id) in &e.asks {
            out.insert(id.clone(), ph.clone());
        }
    }
}

impl Engine {
    /// `adapters` maps gateway names to adapters; `custom` gateways are served by the
    /// host's `custom_llm`.
    pub fn new(
        program: Arc<Program>,
        compiled: Arc<Compiled>,
        adapters: HashMap<String, Arc<dyn LlmAdapter>>,
        host: Arc<dyn Host>,
        store: Arc<dyn CheckpointStore>,
        opts: EngineOptions,
    ) -> Self {
        let mut placeholders = HashMap::new();
        for s in program.steps.values() {
            use agenz_model::StepKind::*;
            match &s.kind {
                Llm(l) => {
                    if let Some(i) = &l.input {
                        collect_placeholders(i, &mut placeholders);
                    }
                }
                Classify(c) => collect_placeholders(&c.input, &mut placeholders),
                Match(m) => collect_placeholders(&m.on, &mut placeholders),
                Tool(t) => collect_placeholders(&t.input, &mut placeholders),
                Map(m) => collect_placeholders(&m.over, &mut placeholders),
                End(e) => e.output.values().for_each(|v| collect_placeholders(v, &mut placeholders)),
                Custom(_) | Parallel(_) => {}
            }
        }
        Engine { inner: Arc::new(Inner { program, compiled, adapters, host, store, opts, placeholders }) }
    }

    pub fn program(&self) -> &Arc<Program> {
        &self.inner.program
    }

    pub fn store(&self) -> &Arc<dyn CheckpointStore> {
        &self.inner.store
    }

    pub fn options(&self) -> &EngineOptions {
        &self.inner.opts
    }

    /// Check and normalize run input against the declared `inputs`.
    pub fn validate_input(&self, input: Value) -> Result<Value, EngineError> {
        let p = &self.inner.program;
        let input = match input {
            Value::Null => Value::Object(Map::new()),
            v => v,
        };
        let ty = Ty::record(p.inputs.clone());
        p.types.conform(&ty, input).map_err(|e| EngineError::InvalidInput(e.to_string()))
    }

    /// Start a run and drive it until it completes, pauses, fails or stops.
    pub async fn start(&self, input: Value, opts: RunOptions) -> Result<RunResult, EngineError> {
        let input = self.validate_input(input)?;
        Ok(run::start(self.inner.clone(), input, opts).await)
    }

    /// Answer pending asks of a paused run and continue it. Keys are ask keys
    /// (`step.field.ask`, plus `#n` inside a branch); a bare ask id is accepted when it
    /// names exactly one pending ask.
    pub async fn resume(
        &self,
        run_id: RunId,
        answers: Map<String, Value>,
        opts: RunOptions,
    ) -> Result<RunResult, EngineError> {
        run::resume(self.inner.clone(), run_id, answers, opts).await
    }

    /// Continue a paused run without new answers, e.g. after an ask deadline passed.
    pub async fn tick(&self, run_id: RunId, opts: RunOptions) -> Result<RunResult, EngineError> {
        run::resume(self.inner.clone(), run_id, Map::new(), opts).await
    }

    /// Cancel a paused run (a running run is cancelled through its token).
    pub async fn cancel(&self, run_id: RunId) -> Result<Option<RunResult>, EngineError> {
        run::cancel_paused(self.inner.clone(), run_id).await
    }

    /// The latest stored result of a run.
    pub async fn get(&self, run_id: RunId) -> Result<Option<RunResult>, EngineError> {
        Ok(self.inner.store.load(run_id).await?.map(|cp| result_of(&cp)))
    }

    /// Wait until a run reaches a terminal status (or `timeout` passes), polling the
    /// store every `poll`. Returns the latest result.
    pub async fn wait(
        &self,
        run_id: RunId,
        timeout: Duration,
        poll: Duration,
    ) -> Result<Option<RunResult>, EngineError> {
        let until = tokio::time::Instant::now() + timeout;
        let mut watch = self.inner.store.watch(run_id);
        loop {
            let r = self.get(run_id).await?;
            match &r {
                None => return Ok(None),
                Some(res) if res.status.is_terminal() => return Ok(r),
                _ => {}
            }
            let now = tokio::time::Instant::now();
            if now >= until {
                return Ok(r);
            }
            let nap = poll.min(until - now);
            match watch.as_mut() {
                Some(w) => {
                    use futures::StreamExt;
                    let _ = tokio::time::timeout(nap, w.next()).await;
                }
                None => tokio::time::sleep(nap).await,
            }
        }
    }
}

/// The `RunResult` a checkpoint stands for.
pub fn result_of(cp: &Checkpoint) -> RunResult {
    if let Some(r) = &cp.result {
        return r.clone();
    }
    RunResult {
        run_id: cp.run_id,
        agent: cp.agent.name.clone(),
        status: cp.status,
        output: None,
        partial: None,
        pending: if cp.status == RunStatus::Paused { cp.pending.clone() } else { vec![] },
        error: None,
        meta: RunMeta {
            steps: cp.steps_executed,
            visits: cp.visits.clone(),
            active_time_ms: cp.active_time_ms,
            usage: cp.usage.clone(),
            stopped_by: None,
        },
    }
}

/// The ask key of an ask raised in a branch (or the main flow).
pub fn ask_key(id: &AskId, branch: Option<u32>) -> String {
    AskKey::new(id.clone(), branch).to_string()
}

#[cfg(test)]
mod tests;
