//! The run supervisor: every invocation (start or resume) of a run is one Tokio task,
//! admitted through [`admission`], with its events buffered per run in an
//! [`entry::RunEntry`] for SSE replay. Also: cancel, get, long-poll wait and graceful
//! drain.

pub mod admission;
pub mod entry;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agenz::model::RunMeta;
use agenz::{AgentError, EngineError, RunId, RunInput, RunOptions, RunResult, RunStatus};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

pub use admission::{Admission, Full, Ticket};
pub use entry::{InvocationError, Outcome, Phase, RunEntry, Subscription, Until};

use crate::metrics::Metrics;
use crate::registry::ServedAgent;

/// How long a resume waits for the previous invocation of the same run to finish (a
/// person may be asked, and answer through resume, before the paused checkpoint is
/// saved).
const RESUME_SETTLE: Duration = Duration::from_secs(1);
/// How long a cancel waits for the cancelled invocation to checkpoint.
const CANCEL_WAIT: Duration = Duration::from_secs(15);

/// Supervisor settings.
#[derive(Clone, Debug)]
pub struct SupervisorConfig {
    pub max_concurrent_runs: usize,
    pub per_agent_concurrent_runs: usize,
    pub max_queued_runs: usize,
    pub events_retention: Duration,
    pub paused_retention: Duration,
    pub max_events_per_run: usize,
}

/// Why a run could not be admitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejected {
    /// Slots and queue are full (`429`).
    Full,
    /// The server is shutting down (`503`).
    Draining,
}

/// An invocation in flight.
#[derive(Clone)]
pub struct Invocation {
    pub entry: Arc<RunEntry>,
    pub generation: u64,
    /// Sequence number of the invocation's first event.
    pub first_seq: u64,
    pub cancel: CancellationToken,
}

impl Invocation {
    pub fn run_id(&self) -> RunId {
        self.entry.run_id
    }

    /// Wait for the invocation's outcome.
    pub async fn outcome(&self) -> Outcome {
        self.entry
            .wait_generation(self.generation, None)
            .await
            .unwrap_or_else(|| Err(InvocationError::Other("the run's outcome is no longer available".into())))
    }
}

/// Why a resume did not start.
#[derive(Clone, Debug)]
pub enum ResumeError {
    /// Another invocation of the run is in flight.
    Busy,
    Failed(InvocationError),
}

/// What a cancel did.
#[derive(Clone, Debug)]
pub enum CancelOutcome {
    Cancelled(RunResult),
    /// The run had already ended.
    AlreadyEnded(RunResult),
    NotFound,
}

enum Work {
    Start(RunInput),
    Resume(Map<String, Value>),
}

/// Runs, their events, and admission.
pub struct Supervisor {
    entries: Mutex<HashMap<RunId, Arc<RunEntry>>>,
    admission: Admission,
    metrics: Arc<Metrics>,
    tracker: TaskTracker,
    draining: AtomicBool,
    streams_stop: CancellationToken,
    cfg: SupervisorConfig,
    last_sweep: Mutex<Instant>,
}

/// A placeholder result for a run in flight that has no stored checkpoint yet.
pub fn running_result(run_id: RunId, agent: &str) -> RunResult {
    RunResult {
        run_id,
        output_meta: None,
        agent: agent.to_string(),
        status: RunStatus::Running,
        output: None,
        partial: None,
        pending: vec![],
        error: None,
        meta: RunMeta::default(),
    }
}

impl Supervisor {
    pub fn new(agents: Vec<String>, cfg: SupervisorConfig, metrics: Arc<Metrics>) -> Arc<Self> {
        Arc::new(Supervisor {
            entries: Mutex::new(HashMap::new()),
            admission: Admission::new(
                agents,
                cfg.max_concurrent_runs,
                cfg.per_agent_concurrent_runs,
                cfg.max_queued_runs,
            ),
            metrics,
            tracker: TaskTracker::new(),
            draining: AtomicBool::new(false),
            streams_stop: CancellationToken::new(),
            cfg,
            last_sweep: Mutex::new(Instant::now()),
        })
    }

    fn entries(&self) -> std::sync::MutexGuard<'_, HashMap<RunId, Arc<RunEntry>>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn is_draining(&self) -> bool {
        self.draining.load(Ordering::SeqCst)
    }

    pub fn queued(&self) -> usize {
        self.admission.queued()
    }

    pub fn available_slots(&self) -> usize {
        self.admission.available()
    }

    pub fn tracked_runs(&self) -> usize {
        self.entries().len()
    }

    /// Reserve an admission slot (or a queue place) for one invocation of `agent`.
    pub fn reserve(&self, agent: &str) -> Result<Ticket, Rejected> {
        if self.is_draining() {
            return Err(Rejected::Draining);
        }
        self.admission.reserve(agent).map_err(|Full| {
            self.metrics.rejected(agent);
            Rejected::Full
        })
    }

    pub fn entry(&self, run_id: RunId) -> Option<Arc<RunEntry>> {
        self.entries().get(&run_id).cloned()
    }

    fn entry_or_insert(&self, run_id: RunId, agent: &str) -> Arc<RunEntry> {
        self.sweep();
        self.entries()
            .entry(run_id)
            .or_insert_with(|| RunEntry::new(run_id, agent, self.cfg.max_events_per_run, None))
            .clone()
    }

    /// Drop entries whose retention has passed (at most every 10 seconds).
    fn sweep(&self) {
        let now = Instant::now();
        {
            let mut last = self.last_sweep.lock().unwrap_or_else(|e| e.into_inner());
            if now.saturating_duration_since(*last) < Duration::from_secs(10) {
                return;
            }
            *last = now;
        }
        let (r, p) = (self.cfg.events_retention, self.cfg.paused_retention);
        self.entries().retain(|_, e| !e.expired(now, r, p));
    }

    /// Start a new run of `input` (`$input` and `$context`).
    pub fn start(
        self: &Arc<Self>,
        served: Arc<ServedAgent>,
        input: RunInput,
        ticket: Ticket,
        context_id: Option<String>,
    ) -> Invocation {
        self.sweep();
        let run_id = RunId::new();
        let entry = RunEntry::new(run_id, &served.name, self.cfg.max_events_per_run, context_id);
        self.entries().insert(run_id, entry.clone());
        let (inv, _started) =
            self.spawn(entry, served, Work::Start(input), ticket).expect("a new run has no invocation in flight");
        inv
    }

    /// Resume a paused run. Returns once the engine accepted the answers (or refused).
    pub async fn resume(
        self: &Arc<Self>,
        served: Arc<ServedAgent>,
        run_id: RunId,
        answers: Map<String, Value>,
        ticket: Ticket,
    ) -> Result<Invocation, ResumeError> {
        let entry = self.entry_or_insert(run_id, &served.name);
        if entry.is_active() {
            entry.wait_idle(RESUME_SETTLE).await;
        }
        let (inv, started) = self.spawn(entry, served, Work::Resume(answers), ticket).ok_or(ResumeError::Busy)?;
        match started.await {
            Ok(Ok(())) => Ok(inv),
            Ok(Err(e)) => Err(ResumeError::Failed(e)),
            Err(_) => Err(ResumeError::Failed(InvocationError::Other("the run task ended unexpectedly".into()))),
        }
    }

    fn spawn(
        self: &Arc<Self>,
        entry: Arc<RunEntry>,
        served: Arc<ServedAgent>,
        work: Work,
        ticket: Ticket,
    ) -> Option<(Invocation, tokio::sync::oneshot::Receiver<Result<(), InvocationError>>)> {
        let cancel = CancellationToken::new();
        let begun = entry.begin(cancel.clone())?;
        let inv = Invocation {
            entry: entry.clone(),
            generation: begun.generation,
            first_seq: begun.first_seq,
            cancel: cancel.clone(),
        };
        let metrics = self.metrics.clone();
        let queued = ticket.is_queued();
        if queued {
            metrics.queued(&served.name, 1);
        }
        let generation = begun.generation;
        self.tracker.spawn(async move {
            let permits = tokio::select! {
                p = ticket.admit() => Some(p),
                // Cancelled while queued: run with the cancelled token so the engine
                // records the run as stopped right away.
                _ = cancel.cancelled() => None,
            };
            if queued {
                metrics.queued(&served.name, -1);
            }
            entry.set_running();
            metrics.started(&served.name);
            let t0 = Instant::now();
            let opts = RunOptions {
                run_id: Some(entry.run_id),
                events: Some(entry.sink()),
                cancel: Some(cancel.clone()),
                allow_upgrade: false,
            };
            let res: Result<RunResult, AgentError> = match work {
                Work::Start(input) => served.agent.run_with(input, opts).await,
                Work::Resume(answers) => resume_settled(&served, entry.run_id, answers, opts).await,
            };
            drop(permits);
            let outcome: Outcome = res.map_err(InvocationError::from);
            let label = match &outcome {
                Ok(r) => r.status.as_str(),
                Err(_) => "error",
            };
            metrics.ended(&served.name, label, t0.elapsed().as_secs_f64());
            entry.finish(generation, outcome);
        });
        Some((inv, begun.started))
    }

    /// The latest result: the stored one, or `running` for an invocation in flight that
    /// has not checkpointed yet.
    pub async fn get(&self, served: &ServedAgent, run_id: RunId) -> Result<Option<RunResult>, InvocationError> {
        let entry = self.entry(run_id);
        let active = entry.as_ref().is_some_and(|e| e.is_active());
        let stored = served.agent.get(run_id).await.map_err(InvocationError::from)?;
        Ok(match (stored, active) {
            (Some(r), false) => Some(r),
            (Some(r), true) if r.status == RunStatus::Running => Some(r),
            (_, true) => Some(running_result(run_id, &served.name)),
            (None, false) => entry.and_then(|e| e.last_result()),
        })
    }

    /// Long-poll until the run reaches a terminal status or `timeout` passes.
    pub async fn wait(
        &self,
        served: &ServedAgent,
        run_id: RunId,
        timeout: Duration,
    ) -> Result<Option<RunResult>, InvocationError> {
        let deadline = tokio::time::Instant::now() + timeout;
        let mut rx = self.entry(run_id).map(|e| e.changes());
        loop {
            if let Some(rx) = rx.as_mut() {
                rx.borrow_and_update();
            }
            let r = self.get(served, run_id).await?;
            match &r {
                None => return Ok(None),
                Some(res) if res.status.is_terminal() => return Ok(r),
                _ => {}
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Ok(r);
            }
            let nap = (deadline - now).min(Duration::from_millis(500));
            match rx.as_mut() {
                Some(rx) => {
                    let _ = tokio::time::timeout(nap, rx.changed()).await;
                }
                None => tokio::time::sleep(nap).await,
            }
            if rx.is_none() {
                rx = self.entry(run_id).map(|e| e.changes());
            }
        }
    }

    /// Cancel a running or paused run.
    pub async fn cancel(&self, served: &ServedAgent, run_id: RunId) -> Result<CancelOutcome, InvocationError> {
        if let Some(entry) = self.entry(run_id)
            && let Some((token, generation)) = entry.active()
        {
            token.cancel();
            match entry.wait_generation(generation, Some(CANCEL_WAIT)).await {
                Some(Ok(r)) => {
                    self.metrics.cancelled(&served.name);
                    return Ok(CancelOutcome::Cancelled(r));
                }
                // A resume that failed before running: fall through to the stored state.
                Some(Err(_)) => {}
                None => return Err(InvocationError::Other("the run did not stop in time".into())),
            }
        }
        let Some(current) = served.agent.get(run_id).await.map_err(InvocationError::from)? else {
            return Ok(CancelOutcome::NotFound);
        };
        if current.status.is_terminal() {
            return Ok(CancelOutcome::AlreadyEnded(current));
        }
        match served.agent.cancel(run_id).await.map_err(InvocationError::from)? {
            Some(r) => {
                self.metrics.cancelled(&served.name);
                if let Some(e) = self.entry(run_id)
                    && !e.is_active()
                {
                    e.push_end(r.clone());
                }
                Ok(CancelOutcome::Cancelled(r))
            }
            None => Ok(CancelOutcome::NotFound),
        }
    }

    /// Track a run this server holds no events for (it ran in another process or before
    /// a restart), seeding its buffer with a `run_ended` for its stored `result`.
    pub fn adopt(&self, agent: &str, result: RunResult) -> Arc<RunEntry> {
        let entry = self.entry_or_insert(result.run_id, agent);
        if entry.status().is_none() && !entry.is_active() {
            entry.push_end(result);
        }
        entry
    }

    /// Follow a run's events after `after`.
    pub fn subscribe(&self, entry: &Arc<RunEntry>, after: u64, until: Until) -> Subscription {
        entry.subscribe(after, until, self.streams_stop.clone())
    }

    /// Graceful drain: refuse new runs, let invocations in flight finish for up to
    /// `grace`, then cancel the rest (they checkpoint as stopped) and end open streams.
    pub async fn shutdown(&self, grace: Duration) {
        self.draining.store(true, Ordering::SeqCst);
        self.tracker.close();
        if tokio::time::timeout(grace, self.tracker.wait()).await.is_err() {
            let active: Vec<CancellationToken> =
                self.entries().values().filter_map(|e| e.active().map(|(t, _)| t)).collect();
            tracing::warn!(runs = active.len(), "shutdown grace elapsed; cancelling the runs still in flight");
            for t in active {
                t.cancel();
            }
            if tokio::time::timeout(CANCEL_WAIT, self.tracker.wait()).await.is_err() {
                tracing::error!("some runs did not stop after cancellation");
            }
        }
        self.streams_stop.cancel();
    }
}

/// Resume, retrying briefly while the run still looks `running`: whoever is asked may
/// answer through resume before the engine saves the paused checkpoint.
async fn resume_settled(
    served: &ServedAgent,
    run_id: RunId,
    answers: Map<String, Value>,
    opts: RunOptions,
) -> Result<RunResult, AgentError> {
    let until = Instant::now() + RESUME_SETTLE;
    loop {
        match served.agent.resume_with(run_id, answers.clone(), opts.clone()).await {
            Err(AgentError::Engine(EngineError::NotPaused { status, .. }))
                if status == "running" && Instant::now() < until =>
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            other => return other,
        }
    }
}
