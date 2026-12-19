//! One run as the supervisor tracks it: its event ring buffer, the invocation in
//! flight (start or resume), and the outcomes of recent invocations.
//!
//! **Sequence numbers.** The engine numbers events from 0 in every invocation, so a
//! resumed run would repeat ids. The entry renumbers: every event of a run gets the next
//! per-run sequence number, starting at 1 and continuing across resumes for as long as
//! the entry lives. The SSE `id` and the event's `seq` field carry this number, so a
//! client reconnecting with `Last-Event-ID: n` receives exactly the events after `n`.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use agenz::model::event::EVENT_SCHEMA_VERSION;
use agenz::{EngineError, Event, EventEnvelope, EventSink, RunId, RunResult, RunStatus};
use futures::Stream;
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

/// Why an invocation produced no `RunResult`.
#[derive(Clone, Debug)]
pub enum InvocationError {
    Engine(EngineError),
    Other(String),
}

impl std::fmt::Display for InvocationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InvocationError::Engine(e) => e.fmt(f),
            InvocationError::Other(m) => f.write_str(m),
        }
    }
}

impl From<agenz::AgentError> for InvocationError {
    fn from(e: agenz::AgentError) -> Self {
        match e {
            agenz::AgentError::Engine(e) => InvocationError::Engine(e),
            other => InvocationError::Other(other.to_string()),
        }
    }
}

pub type Outcome = Result<RunResult, InvocationError>;

/// One buffered event: the renumbered envelope and its JSON.
pub struct Buffered {
    pub seq: u64,
    pub envelope: EventEnvelope,
    pub json: String,
}

/// Where the run's current invocation is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Waiting for an admission slot.
    Queued,
    Running,
    /// No invocation in flight (never started here, paused, or ended).
    Idle,
}

/// When a subscription ends (after delivering every buffered event).
#[derive(Clone, Copy, Debug)]
pub enum Until {
    /// The given invocation has finished.
    Generation(u64),
    /// No invocation is in flight.
    Idle,
    /// The run reached a terminal status and no invocation is in flight.
    Terminal,
}

struct State {
    events: VecDeque<Arc<Buffered>>,
    next_seq: u64,
    phase: Phase,
    /// Invocations begun / finished (1-based generation numbers).
    generation: u64,
    finished: u64,
    cancel: Option<CancellationToken>,
    outcomes: VecDeque<(u64, Outcome)>,
    status: Option<RunStatus>,
    ended_at: Option<Instant>,
    started: Option<oneshot::Sender<Result<(), InvocationError>>>,
    context_id: Option<String>,
}

/// A run tracked by the supervisor.
pub struct RunEntry {
    pub run_id: RunId,
    pub agent: String,
    state: Mutex<State>,
    tx: watch::Sender<u64>,
    max_events: usize,
}

/// What [`RunEntry::begin`] hands the invocation task.
pub struct Begun {
    pub generation: u64,
    /// Sequence number the invocation's first event will get.
    pub first_seq: u64,
    pub started: oneshot::Receiver<Result<(), InvocationError>>,
}

const KEEP_OUTCOMES: usize = 8;

impl RunEntry {
    pub fn new(run_id: RunId, agent: &str, max_events: usize, context_id: Option<String>) -> Arc<Self> {
        Arc::new(RunEntry {
            run_id,
            agent: agent.to_string(),
            state: Mutex::new(State {
                events: VecDeque::new(),
                next_seq: 1,
                phase: Phase::Idle,
                generation: 0,
                finished: 0,
                cancel: None,
                outcomes: VecDeque::new(),
                status: None,
                ended_at: None,
                started: None,
                context_id,
            }),
            tx: watch::channel(0).0,
            max_events: max_events.max(1),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn notify(&self) {
        self.tx.send_modify(|v| *v = v.wrapping_add(1));
    }

    /// Start tracking a new invocation. Fails when one is already in flight.
    pub fn begin(&self, cancel: CancellationToken) -> Option<Begun> {
        let (tx, rx) = oneshot::channel();
        let begun = {
            let mut s = self.lock();
            if s.phase != Phase::Idle {
                return None;
            }
            s.phase = Phase::Queued;
            s.generation += 1;
            s.cancel = Some(cancel);
            s.started = Some(tx);
            Begun { generation: s.generation, first_seq: s.next_seq, started: rx }
        };
        self.notify();
        Some(begun)
    }

    pub fn set_running(&self) {
        self.lock().phase = Phase::Running;
        self.notify();
    }

    /// Append an event (renumbered) to the ring buffer.
    pub fn push(&self, mut env: EventEnvelope) {
        {
            let mut s = self.lock();
            env.seq = s.next_seq;
            s.next_seq += 1;
            match &env.event {
                Event::RunStarted { .. } => {
                    if let Some(tx) = s.started.take() {
                        let _ = tx.send(Ok(()));
                    }
                }
                Event::RunEnded { result } => s.status = Some(result.status),
                _ => {}
            }
            let json =
                serde_json::to_string(&env).unwrap_or_else(|e| format!("{{\"error\":\"unserializable event: {e}\"}}"));
            let b = Buffered { seq: env.seq, envelope: env, json };
            s.events.push_back(Arc::new(b));
            while s.events.len() > self.max_events {
                s.events.pop_front();
            }
        }
        self.notify();
    }

    /// The engine event sink for an invocation of this run.
    pub fn sink(self: &Arc<Self>) -> EventSink {
        let me = self.clone();
        Arc::new(move |env: EventEnvelope| me.push(env))
    }

    /// Record a `run_ended` produced outside an invocation (cancelling a paused run).
    pub fn push_end(&self, result: RunResult) {
        self.push(EventEnvelope {
            v: EVENT_SCHEMA_VERSION,
            seq: 0,
            run_id: self.run_id,
            event: Event::RunEnded { result },
        });
        self.lock().ended_at = Some(Instant::now());
        self.notify();
    }

    /// The invocation `generation` finished.
    pub fn finish(&self, generation: u64, outcome: Outcome) {
        {
            let mut s = self.lock();
            if let Some(tx) = s.started.take() {
                let _ = tx.send(match &outcome {
                    Ok(_) => Ok(()),
                    Err(e) => Err(e.clone()),
                });
            }
            if let Ok(r) = &outcome {
                s.status = Some(r.status);
            }
            s.phase = Phase::Idle;
            s.cancel = None;
            s.finished = s.finished.max(generation);
            s.ended_at = Some(Instant::now());
            s.outcomes.push_back((generation, outcome));
            while s.outcomes.len() > KEEP_OUTCOMES {
                s.outcomes.pop_front();
            }
        }
        self.notify();
    }

    pub fn phase(&self) -> Phase {
        self.lock().phase
    }

    pub fn is_active(&self) -> bool {
        self.phase() != Phase::Idle
    }

    /// The cancel token and generation of the invocation in flight.
    pub fn active(&self) -> Option<(CancellationToken, u64)> {
        let s = self.lock();
        s.cancel.clone().map(|c| (c, s.generation))
    }

    /// The latest status seen in an event or result.
    pub fn status(&self) -> Option<RunStatus> {
        self.lock().status
    }

    /// The result of the most recent invocation that produced one.
    pub fn last_result(&self) -> Option<RunResult> {
        self.lock().outcomes.iter().rev().find_map(|(_, o)| o.as_ref().ok().cloned())
    }

    pub fn context_id(&self) -> Option<String> {
        self.lock().context_id.clone()
    }

    pub fn set_context_id(&self, ctx: &str) {
        let mut s = self.lock();
        if s.context_id.is_none() {
            s.context_id = Some(ctx.to_string());
        }
    }

    pub fn changes(&self) -> watch::Receiver<u64> {
        self.tx.subscribe()
    }

    fn outcome_of(&self, generation: u64) -> Option<Option<Outcome>> {
        let s = self.lock();
        if s.finished < generation {
            return None;
        }
        Some(s.outcomes.iter().find(|(g, _)| *g == generation).map(|(_, o)| o.clone()))
    }

    /// Wait for invocation `generation` to finish; `None` on timeout or if its outcome
    /// is no longer kept.
    pub async fn wait_generation(&self, generation: u64, timeout: Option<Duration>) -> Option<Outcome> {
        let mut rx = self.changes();
        let fut = async {
            loop {
                rx.borrow_and_update();
                if let Some(o) = self.outcome_of(generation) {
                    return o;
                }
                if rx.changed().await.is_err() {
                    return None;
                }
            }
        };
        match timeout {
            Some(t) => tokio::time::timeout(t, fut).await.ok().flatten(),
            None => fut.await,
        }
    }

    /// Wait until no invocation is in flight. Returns whether that happened in time.
    pub async fn wait_idle(&self, timeout: Duration) -> bool {
        let mut rx = self.changes();
        let fut = async {
            loop {
                rx.borrow_and_update();
                if !self.is_active() {
                    return;
                }
                if rx.changed().await.is_err() {
                    return;
                }
            }
        };
        tokio::time::timeout(timeout, fut).await.is_ok()
    }

    /// Whether the entry may be dropped: idle, and ended longer ago than the retention
    /// (`paused` for a paused run).
    pub fn expired(&self, now: Instant, retention: Duration, paused: Duration) -> bool {
        let s = self.lock();
        if s.phase != Phase::Idle {
            return false;
        }
        let Some(t) = s.ended_at else { return false };
        let keep = if s.status == Some(RunStatus::Paused) { paused.max(retention) } else { retention };
        now.saturating_duration_since(t) >= keep
    }

    /// Copy the events after `cursor` into `out`; returns whether the subscription is
    /// finished once those are delivered.
    fn read_after(&self, cursor: u64, until: Until, out: &mut VecDeque<Arc<Buffered>>) -> bool {
        let s = self.lock();
        let start = s.events.partition_point(|b| b.seq <= cursor);
        out.extend(s.events.iter().skip(start).cloned());
        match until {
            Until::Generation(g) => s.finished >= g,
            Until::Idle => s.phase == Phase::Idle,
            Until::Terminal => s.phase == Phase::Idle && s.status.is_some_and(RunStatus::is_terminal),
        }
    }

    /// Follow the run's events after sequence number `after`.
    pub fn subscribe(self: &Arc<Self>, after: u64, until: Until, stop: CancellationToken) -> Subscription {
        Subscription {
            entry: self.clone(),
            rx: self.changes(),
            cursor: after,
            until,
            queue: VecDeque::new(),
            done: false,
            stop,
        }
    }
}

/// A live view of a run's events: buffered ones first, then new ones as they come.
pub struct Subscription {
    entry: Arc<RunEntry>,
    rx: watch::Receiver<u64>,
    cursor: u64,
    until: Until,
    queue: VecDeque<Arc<Buffered>>,
    done: bool,
    stop: CancellationToken,
}

impl Subscription {
    pub async fn next(&mut self) -> Option<Arc<Buffered>> {
        loop {
            if let Some(b) = self.queue.pop_front() {
                self.cursor = b.seq;
                return Some(b);
            }
            if self.done {
                return None;
            }
            self.rx.borrow_and_update();
            let finished = self.entry.read_after(self.cursor, self.until, &mut self.queue);
            if !self.queue.is_empty() {
                continue;
            }
            if finished {
                self.done = true;
                return None;
            }
            tokio::select! {
                r = self.rx.changed() => if r.is_err() { self.done = true },
                _ = self.stop.cancelled() => self.done = true,
            }
        }
    }

    /// Whether the subscription ended because the server is shutting down.
    pub fn stopped(&self) -> bool {
        self.stop.is_cancelled()
    }

    pub fn into_stream(self) -> impl Stream<Item = Arc<Buffered>> + Send {
        futures::stream::unfold(self, |mut s| async move { s.next().await.map(|b| (b, s)) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenz::model::RunMeta;

    fn ended(run_id: RunId, status: RunStatus) -> EventEnvelope {
        let result = RunResult {
            run_id,
            output_meta: None,
            agent: "a".into(),
            status,
            output: None,
            partial: None,
            pending: vec![],
            error: None,
            meta: RunMeta::default(),
        };
        EventEnvelope { v: 1, seq: 0, run_id, event: Event::RunEnded { result } }
    }

    #[tokio::test]
    async fn renumbers_across_invocations_and_replays() {
        let id = RunId::new();
        let e = RunEntry::new(id, "a", 100, None);
        let b1 = e.begin(CancellationToken::new()).unwrap();
        assert!(e.begin(CancellationToken::new()).is_none(), "one invocation at a time");
        e.push(EventEnvelope { v: 1, seq: 0, run_id: id, event: Event::RunStarted { run_id: id, agent: "a".into() } });
        e.push(ended(id, RunStatus::Paused));
        e.finish(b1.generation, Err(InvocationError::Other("x".into())));
        let b2 = e.begin(CancellationToken::new()).unwrap();
        assert_eq!(b2.first_seq, 3);
        e.push(EventEnvelope { v: 1, seq: 0, run_id: id, event: Event::RunStarted { run_id: id, agent: "a".into() } });
        e.push(ended(id, RunStatus::Completed));
        e.finish(b2.generation, Err(InvocationError::Other("y".into())));
        let mut sub = e.subscribe(1, Until::Terminal, CancellationToken::new());
        let mut seqs = vec![];
        while let Some(b) = sub.next().await {
            assert_eq!(b.envelope.seq, b.seq);
            seqs.push(b.seq);
        }
        assert_eq!(seqs, [2, 3, 4]);
    }

    #[tokio::test]
    async fn ring_drops_oldest() {
        let id = RunId::new();
        let e = RunEntry::new(id, "a", 2, None);
        for _ in 0..5 {
            e.push(EventEnvelope {
                v: 1,
                seq: 0,
                run_id: id,
                event: Event::RunStarted { run_id: id, agent: "a".into() },
            });
        }
        let mut sub = e.subscribe(0, Until::Idle, CancellationToken::new());
        assert_eq!(sub.next().await.unwrap().seq, 4);
        assert_eq!(sub.next().await.unwrap().seq, 5);
        assert!(sub.next().await.is_none());
    }
}
