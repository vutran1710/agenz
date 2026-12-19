//! Agenz engine: executes a compiled [`Program`] on Tokio.
//!
//! The semantics are `docs/design/07-execution.md`: a run is a set of threads (the main
//! flow and the branches of `next: [a, b]`), each moving through named steps; a step
//! waits for the branches whose results it reads, merges what they delivered, checks its
//! limits, runs its action, saves its result through the field's reducer and follows
//! its `next:`.
//!
//! The engine reaches the outside world only through the ports: [`LlmAdapter`]s for
//! model calls (by gateway name; `type: custom` gateways go to [`Host::custom_llm`]),
//! the [`Host`] for tools, handlers and people, and a [`CheckpointStore`].
//!
//! # API
//!
//! * [`Engine::new`] binds a program to its adapters, host and store.
//! * [`Engine::start`] runs until the run completes, pauses, fails or stops;
//!   [`Engine::stream`] does the same in a task and yields its events.
//! * [`Engine::resume`] answers pending asks by key and continues a paused run;
//!   [`Engine::tick`] continues it without answers (ask deadlines).
//! * [`Engine::get`], [`Engine::wait`] and [`Engine::cancel`] read, await and stop
//!   runs through the store.
//! * [`EngineOptions::mocks`] replaces model calls in tests ([`StepMocks`],
//!   [`MockReply`]); [`validate_answer`] checks an answer the way `resume` does;
//!   [`result_of`] reads a stored checkpoint as a [`RunResult`].

mod ask;
mod clock;
mod driver;
mod flow;
mod llm;
mod meta;
mod rating;
mod scope;
mod shared;
mod state;
mod step;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz_expr::Compiled;
use agenz_model::{
    Checkpoint, EventEnvelope, Next, OnError, Program, RunId, RunInput, RunMeta, RunResult, RunStatus, StepId,
    StoreError, Target,
};
use agenz_ports::{CheckpointStore, Clock, Host, LlmAdapter, Registry, SystemClock};
use serde_json::{Map, Value};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

pub use crate::ask::validate_answer;

/// Receives every event of a run, in order.
pub type EventSink = Arc<dyn Fn(EventEnvelope) + Send + Sync>;

/// Environment variable lookup for `$env.X` in expressions.
pub type EnvFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// A mocked model answer for a `prompt` or `classify` step (used by tests).
#[derive(Clone, Debug, PartialEq)]
pub struct MockReply {
    /// The model's answer: the prompt text, the `returns:` value (or JSON text), or the
    /// classify category (or `{"class", "confidence"}`). `Err` fails the model call
    /// with that message.
    pub value: Result<Value, String>,
    /// Confidence of a mocked category, per model call in the step run (the last
    /// repeats; empty: 1.0). A classify step makes one call per run.
    pub confidence: Vec<f64>,
    /// Simulated latency, counted toward the step timeout.
    pub delay: Option<Duration>,
    /// Tool calls the mocked model makes before answering, one list per round
    /// (`(tool, input)`); they go through `confirm:` and the host like real ones.
    pub calls: Vec<Vec<(String, Value)>>,
}

impl MockReply {
    /// A mocked answer.
    pub fn value(v: Value) -> Self {
        MockReply { value: Ok(v), confidence: vec![], delay: None, calls: vec![] }
    }

    /// A mocked model failure.
    pub fn error(message: impl Into<String>) -> Self {
        MockReply { value: Err(message.into()), confidence: vec![], delay: None, calls: vec![] }
    }

    /// The confidence of the `call`-th model call (0-based) of the step run.
    pub fn confidence_at(&self, call: u32) -> f64 {
        self.confidence.get(call as usize).or(self.confidence.last()).copied().unwrap_or(1.0)
    }
}

/// Replaces model calls in tests.
pub trait StepMocks: Send + Sync {
    /// The mocked answer for `step` at its `run`-th run (1-based), or `None`.
    fn reply(&self, step: &str, run: u32) -> Option<MockReply>;
    /// Whether a `prompt`/`classify` step without a mock is an error (rather than a
    /// real model call).
    fn strict(&self) -> bool {
        true
    }
}

/// How an engine behaves.
#[derive(Clone)]
pub struct EngineOptions {
    /// Save a checkpoint after every step (on unless the store is `memory`).
    pub persist_every_step: bool,
    pub mocks: Option<Arc<dyn StepMocks>>,
    pub env: EnvFn,
    /// Wall clock for timestamps, ask deadlines and `wait_timeout`.
    pub clock: Arc<dyn Clock>,
    /// How long a callback may keep running after its cancellation before it is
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
    #[error("unknown run {0}")]
    UnknownRun(RunId),
    /// The run is not paused, or another worker took it first (a compare-and-set
    /// conflict on the checkpoint).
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

/// Steps reachable from a branch start before its join, by `(start, join)`.
type ReachCache = HashMap<(StepId, StepId), Arc<HashSet<StepId>>>;

pub(crate) struct Inner {
    pub program: Arc<Program>,
    pub compiled: Arc<Compiled>,
    /// Adapters by gateway name.
    pub adapters: HashMap<String, Arc<dyn LlmAdapter>>,
    pub host: Arc<dyn Host>,
    /// What the host provides, read once: its tools' descriptions and input schemas
    /// fill in what the agent file leaves out.
    pub registry: Registry,
    pub store: Arc<dyn CheckpointStore>,
    pub opts: EngineOptions,
    /// Steps a branch can run, by (first step, join).
    reach: Mutex<ReachCache>,
}

impl Inner {
    /// Every step a branch starting at `start` can run before it reaches `join`.
    pub(crate) fn reach(&self, start: &StepId, join: &StepId) -> Arc<HashSet<StepId>> {
        let key = (start.clone(), join.clone());
        if let Some(r) = self.reach.lock().expect("reach").get(&key) {
            return r.clone();
        }
        let p = &self.program;
        let mut seen: HashSet<StepId> = HashSet::new();
        let mut todo = vec![start.clone()];
        while let Some(s) = todo.pop() {
            if &s == join || !seen.insert(s.clone()) {
                continue;
            }
            let Some(step) = p.steps.get(&s) else { continue };
            let mut push_target = |t: &Target| match t {
                Target::Step { step } => todo.push(step.clone()),
                Target::End => {}
                Target::Parallel { branches, join, .. } => {
                    todo.extend(branches.iter().cloned());
                    todo.push(join.clone());
                }
            };
            match &step.next {
                Next::Default { to } => todo.extend(to.iter().cloned()),
                Next::To { target } => push_target(target),
                Next::Cases { cases } => cases.iter().for_each(|c| push_target(&c.target)),
            }
            if let OnError::Goto(s) = &step.on_error {
                todo.push(s.clone());
            }
            if let Some(s) = step.on_max_step() {
                todo.push(s.clone());
            }
            if let Some(s) = step.on_max_tool_rounds_step() {
                todo.push(s.clone());
            }
        }
        let r = Arc::new(seen);
        self.reach.lock().expect("reach").insert(key, r.clone());
        r
    }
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

impl Engine {
    /// `adapters` maps gateway names (`Program::gateways`) to adapters; gateways of
    /// `type: custom` are served by the host's `custom_llm` instead.
    pub fn new(
        program: Arc<Program>,
        compiled: Arc<Compiled>,
        adapters: HashMap<String, Arc<dyn LlmAdapter>>,
        host: Arc<dyn Host>,
        store: Arc<dyn CheckpointStore>,
        opts: EngineOptions,
    ) -> Self {
        let registry = host.registry();
        Engine {
            inner: Arc::new(Inner {
                program,
                compiled,
                adapters,
                host,
                registry,
                store,
                opts,
                reach: Mutex::default(),
            }),
        }
    }

    pub fn program(&self) -> &Arc<Program> {
        &self.inner.program
    }

    pub fn compiled(&self) -> &Arc<Compiled> {
        &self.inner.compiled
    }

    pub fn store(&self) -> &Arc<dyn CheckpointStore> {
        &self.inner.store
    }

    pub fn options(&self) -> &EngineOptions {
        &self.inner.opts
    }

    /// Start a run and drive it until it completes, pauses, fails or stops. Failures
    /// during the run (a store error included) are reported in the [`RunResult`]; the
    /// `Result` is kept for errors before a run exists.
    pub async fn start(&self, input: RunInput, opts: RunOptions) -> Result<RunResult, EngineError> {
        Ok(driver::start(self.inner.clone(), input, opts).await)
    }

    /// [`Engine::start`] in a task, yielding its events. The last event is `run_ended`.
    pub fn stream(&self, input: RunInput, opts: RunOptions) -> RunStream {
        let this = self.clone();
        RunStream::spawn(opts, move |opts| async move { this.start(input, opts).await })
    }

    /// Answer pending asks of a paused run and continue it. Keys are ask keys
    /// (`refund`, `send.with.body`, `full_refund.confirm`, `reply.confirm.2`,
    /// `refund@admin`); a bare ask id is accepted when it names exactly one pending
    /// request. Every answer is checked against its request before any is used; a
    /// worker that loses the compare-and-set on the checkpoint gets `NotPaused`.
    pub async fn resume(
        &self,
        run_id: RunId,
        answers: Map<String, Value>,
        opts: RunOptions,
    ) -> Result<RunResult, EngineError> {
        driver::resume(self.inner.clone(), run_id, answers, opts).await
    }

    /// [`Engine::resume`] in a task, yielding its events.
    pub fn stream_resume(&self, run_id: RunId, answers: Map<String, Value>, mut opts: RunOptions) -> RunStream {
        opts.run_id = Some(run_id);
        let this = self.clone();
        RunStream::spawn(opts, move |opts| async move { this.resume(run_id, answers, opts).await })
    }

    /// Continue a paused run without new answers, e.g. after an ask deadline passed.
    pub async fn tick(&self, run_id: RunId, opts: RunOptions) -> Result<RunResult, EngineError> {
        driver::resume(self.inner.clone(), run_id, Map::new(), opts).await
    }

    /// Cancel a paused run in the store (a running run is cancelled through its
    /// [`RunOptions::cancel`] token). A finished run is returned as it is.
    pub async fn cancel(&self, run_id: RunId) -> Result<Option<RunResult>, EngineError> {
        driver::cancel_paused(self.inner.clone(), run_id).await
    }

    /// The latest stored result of a run. A paused run past `limits.wait_timeout` is
    /// ended here (`on_limit`, `stopped_by: wait_timeout`).
    pub async fn get(&self, run_id: RunId) -> Result<Option<RunResult>, EngineError> {
        driver::get(self.inner.clone(), run_id).await
    }

    /// Wait until a run reaches a terminal status (or `timeout` passes), polling the
    /// store every `poll` unless it notifies changes. Returns the latest result.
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

/// The events of one run, and its result once it ends.
pub struct RunStream {
    pub run_id: RunId,
    events: mpsc::UnboundedReceiver<EventEnvelope>,
    task: Option<JoinHandle<Result<RunResult, EngineError>>>,
    cancel: CancellationToken,
}

impl RunStream {
    fn spawn<F, Fut>(mut opts: RunOptions, f: F) -> RunStream
    where
        F: FnOnce(RunOptions) -> Fut,
        Fut: std::future::Future<Output = Result<RunResult, EngineError>> + Send + 'static,
    {
        let (tx, rx) = mpsc::unbounded_channel();
        let user = opts.events.take();
        opts.events = Some(Arc::new(move |e: EventEnvelope| {
            if let Some(u) = &user {
                u(e.clone());
            }
            let _ = tx.send(e);
        }));
        let run_id = *opts.run_id.get_or_insert_with(RunId::new);
        let cancel = opts.cancel.get_or_insert_with(CancellationToken::new).clone();
        let task = tokio::spawn(f(opts));
        RunStream { run_id, events: rx, task: Some(task), cancel }
    }

    /// The next event; `None` after `run_ended`.
    pub async fn next(&mut self) -> Option<EventEnvelope> {
        self.events.recv().await
    }

    /// Stop the run (`stopped_by: cancelled`).
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Wait for the run's result (events not yet read are dropped).
    pub async fn result(mut self) -> Result<RunResult, EngineError> {
        match self.task.take() {
            Some(t) => match t.await {
                Ok(r) => r,
                Err(e) => Err(EngineError::Store(StoreError::Io(format!("run task failed: {e}")))),
            },
            None => Err(EngineError::Store(StoreError::Io("result already taken".into()))),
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
        output_meta: None,
        agent: cp.agent.name.clone(),
        status: cp.status,
        output: None,
        partial: None,
        pending: if cp.status == RunStatus::Paused { cp.pending.clone() } else { vec![] },
        error: None,
        meta: RunMeta {
            steps: cp.steps_executed,
            runs: cp.runs.clone(),
            active_time_ms: cp.active_time_ms,
            usage: cp.usage.clone(),
            stopped_by: None,
        },
    }
}
