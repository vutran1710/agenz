//! The run loop: cursor, call stack, limits, timeouts, asks, checkpoints, events.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz_model::{
    AgentRef, AskRequest, Checkpoint, Cursor, ErrorKind, Event, EventEnvelope, Frame, OnLimit, RunError, RunId,
    RunMeta, RunResult, RunStatus, Step, StepId, StepKind, StoreError, Target, Usage,
};
use agenz_ports::{Cx, HumanReply};
use indexmap::IndexMap;
use serde_json::{Map, Value};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::exec::{Done, Hop, StepCtx, exec_step};
use crate::{EngineError, EventSink, Inner, RunOptions, ask_key, fork, state};

const MAX_CALL_DEPTH: usize = 16;

pub(crate) struct Counters {
    pub visits: IndexMap<String, u32>,
    pub steps: u32,
    pub usage: Usage,
    pub ask_deadlines: IndexMap<String, u64>,
}

pub(crate) struct Emitter {
    sink: Option<EventSink>,
    seq: AtomicU64,
    run_id: RunId,
}

impl Emitter {
    pub fn emit(&self, event: Event) {
        if let Some(s) = &self.sink {
            let seq = self.seq.fetch_add(1, Ordering::SeqCst);
            s(EventEnvelope { v: agenz_model::event::EVENT_SCHEMA_VERSION, seq, run_id: self.run_id, event });
        }
    }
    pub fn wants_tokens(&self) -> bool {
        self.sink.is_some()
    }
}

/// Run-wide data shared with branch tasks.
pub(crate) struct Shared {
    pub inner: Arc<Inner>,
    pub run_id: RunId,
    pub input: Value,
    pub counters: Mutex<Counters>,
    pub emitter: Emitter,
    pub cancel: CancellationToken,
    run_deadline: Mutex<Instant>,
}

impl Shared {
    pub fn counters_snapshot(&self) -> (IndexMap<String, u32>, u32) {
        let c = self.counters.lock().expect("counters");
        (c.visits.clone(), c.steps)
    }
    pub fn visits_of(&self, step: &str) -> u32 {
        self.counters.lock().expect("counters").visits.get(step).copied().unwrap_or(0)
    }
    pub fn add_usage(&self, u: &Usage) {
        self.counters.lock().expect("counters").usage.add(u);
    }
    pub fn run_deadline(&self) -> Instant {
        *self.run_deadline.lock().expect("deadline")
    }
    pub fn extend_deadline(&self, d: Duration) {
        *self.run_deadline.lock().expect("deadline") += d;
    }
    pub fn now_ms(&self) -> u64 {
        self.inner.opts.clock.now_ms()
    }
    /// Count one execution of `step`. Returns `false` when `max_steps` is exhausted.
    pub fn count(&self, step: &str, budget: u32) -> bool {
        let mut c = self.counters.lock().expect("counters");
        if c.steps >= budget {
            return false;
        }
        c.steps += 1;
        *c.visits.entry(step.to_string()).or_insert(0) += 1;
        true
    }
}

/// Before a step runs: may it, or does a limit redirect?
pub(crate) enum Gate {
    Run,
    MaxSteps,
    Loop(OnLimit),
}

pub(crate) fn gate(sh: &Shared, step: &Step, budget: u32) -> Gate {
    if let Some(l) = &step.loop_spec
        && sh.visits_of(step.id.as_str()) >= l.max_visits
    {
        return Gate::Loop(l.on_limit.clone());
    }
    if sh.count(step.id.as_str(), budget) { Gate::Run } else { Gate::MaxSteps }
}

/// Ask phase, part 1: build requests for unanswered asks of a step.
pub(crate) enum Prepared {
    Ready,
    Ask(Vec<AskRequest>),
    /// An ask's deadline passed with no default.
    TimedOut,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn prepare_asks(
    sh: &Shared,
    step: &Step,
    branch: Option<u32>,
    ctx: &StepCtx,
    answers: &mut IndexMap<String, Value>,
) -> Result<Prepared, RunError> {
    let p = &sh.inner.program;
    let mut reqs = vec![];
    for id in &step.asks {
        let key = ask_key(id, branch);
        if answers.contains_key(&key) {
            continue;
        }
        let Some(decl) = p.asks.get(id) else { continue };
        let now = sh.now_ms();
        let deadline = {
            let mut c = sh.counters.lock().expect("counters");
            match c.ask_deadlines.get(&key) {
                Some(d) => Some(*d),
                None => decl.timeout.map(|t| {
                    let d = now + t.as_millis();
                    c.ask_deadlines.insert(key.clone(), d);
                    d
                }),
            }
        };
        if let Some(d) = deadline
            && now >= d
        {
            match &decl.default {
                Some(v) => {
                    answers.insert(key, v.clone());
                    continue;
                }
                None => return Ok(Prepared::TimedOut),
            }
        }
        let req = sh.with_scope(ctx, |s| {
            crate::ask::build_request(
                p,
                &sh.inner.compiled,
                decl,
                key.clone(),
                sh.run_id,
                &step.id,
                branch,
                s,
                deadline,
            )
        });
        reqs.push(req.map_err(|e| RunError::from(e).in_step(&step.id))?);
    }
    Ok(if reqs.is_empty() { Prepared::Ready } else { Prepared::Ask(reqs) })
}

/// What asking produced.
pub(crate) enum Asked {
    /// Every ask was answered, or these were deferred (the run pauses on them).
    Deferred(Vec<AskRequest>),
    /// Nobody answered in time and the ask has no `default`.
    TimedOut,
}

/// Ask phase, part 2: put each question to whoever it asks.
pub(crate) async fn call_humans(
    sh: &Arc<Shared>,
    step: &Step,
    branch: Option<u32>,
    reqs: Vec<AskRequest>,
    answers: &mut IndexMap<String, Value>,
) -> Result<Asked, RunError> {
    let p = &sh.inner.program;
    let mut deferred = vec![];
    for req in reqs {
        let mut cx = Cx::new(sh.run_id, step.id.clone());
        cx.branch = branch;
        cx.cancel = sh.cancel.child_token();
        cx.deadline_ms = req.deadline_ms;
        cx.deadline = req
            .deadline_ms
            .map(|d| std::time::Instant::now() + std::time::Duration::from_millis(d.saturating_sub(sh.now_ms())));
        let started = std::time::Instant::now();
        let span = tracing::info_span!("agenz.host", agenz.step = %step.id, callback = "ask", to = %req.to);
        let reply = {
            use tracing::Instrument;
            sh.inner.host.ask_human(&req, &cx).instrument(span).await
        };
        sh.extend_deadline(started.elapsed());
        let reply = match reply {
            // Nobody answered in time (the ask's `timeout`, or every delivery attempt).
            Err(agenz_model::HostError::Timeout) => match &p.asks[&req.ask_id].default {
                Some(v) => HumanReply::Answer(v.clone()),
                None => return Ok(Asked::TimedOut),
            },
            r => r.map_err(|e| RunError::from(e).in_step(&step.id))?,
        };
        match reply {
            HumanReply::Answer(v) => {
                let decl = &p.asks[&req.ask_id];
                let v = crate::ask::validate_answer(p, decl, &req, v).map_err(|m| {
                    RunError::new(ErrorKind::InvalidAnswer, format!("answer to `{}`: {m}", req.key)).in_step(&step.id)
                })?;
                answers.insert(req.key.clone(), v);
            }
            HumanReply::Defer => {
                sh.emitter.emit(Event::AskPending { request: req.clone() });
                deferred.push(req);
            }
        }
    }
    Ok(Asked::Deferred(deferred))
}

/// Bind a step's answers to their expression placeholders.
pub(crate) fn bind_answers(
    sh: &Shared,
    step: &Step,
    branch: Option<u32>,
    base: &IndexMap<String, Value>,
    answers: &IndexMap<String, Value>,
) -> IndexMap<String, Value> {
    let mut locals = base.clone();
    for id in &step.asks {
        if let (Some(ph), Some(v)) = (sh.inner.placeholders.get(id), answers.get(&ask_key(id, branch))) {
            locals.insert(ph.clone(), v.clone());
        }
    }
    locals
}

/// Run a step body under its timeout and the run deadline.
pub(crate) enum Exec {
    Done(Done),
    Failed(RunError),
    StepTimeout,
    RunTimeout,
    /// The enclosing fork's group deadline passed (branches only). The fork decides.
    GroupTimeout,
    Cancelled,
}

/// Run one step under its deadlines. `scope` is the cancellation token of the
/// enclosing flow: the run's, or a fork's for a branch.
///
/// On a timeout or cancellation the step's `Cx.cancel` fires, and the step gets
/// `abandon_after` (default 5 s) to stop before it is dropped; its result is
/// discarded either way.
pub(crate) async fn exec_timed(
    sh: &Arc<Shared>,
    step: &Step,
    ctx: &StepCtx<'_>,
    branch: Option<u32>,
    group_deadline: Option<Instant>,
    scope: &CancellationToken,
) -> Exec {
    let p = &sh.inner.program;
    let step_limit = step.timeout.unwrap_or(p.limits.step).duration();
    let now = Instant::now();
    let step_deadline = now + step_limit;
    let run_deadline = sh.run_deadline();
    let mut deadline = step_deadline.min(run_deadline);
    if let Some(g) = group_deadline {
        deadline = deadline.min(g);
    }
    let mut cx = Cx::new(sh.run_id, step.id.clone());
    cx.branch = branch;
    cx.cancel = scope.child_token();
    cx.deadline = Some(std::time::Instant::now() + deadline.saturating_duration_since(now));
    cx.deadline_ms = Some(sh.now_ms() + deadline.saturating_duration_since(now).as_millis() as u64);
    let span = tracing::info_span!("agenz.step", agenz.step = %step.id, agenz.run_id = %sh.run_id, kind = step.type_name());
    let fut = {
        use tracing::Instrument;
        exec_step(sh, step, ctx, &cx, Some(deadline)).instrument(span)
    };
    let mut fut = std::pin::pin!(fut);
    let grace = sh.inner.opts.abandon_after;
    let res = tokio::select! {
        r = tokio::time::timeout_at(deadline, fut.as_mut()) => r,
        _ = scope.cancelled() => {
            cx.cancel.cancel();
            let _ = tokio::time::timeout(grace, fut.as_mut()).await;
            return Exec::Cancelled;
        }
    };
    // Which deadline expired: the earliest one that has passed. Ties go to the
    // outermost (group, then run), whose owner handles them.
    let expired = || {
        let now = Instant::now();
        match group_deadline {
            Some(g) if now >= g && g <= step_deadline && g <= run_deadline => Exec::GroupTimeout,
            _ if now >= run_deadline && run_deadline <= step_deadline => Exec::RunTimeout,
            _ => Exec::StepTimeout,
        }
    };
    match res {
        Ok(Ok(d)) => Exec::Done(d),
        Ok(Err(e)) if e.kind == ErrorKind::Cancelled && scope.is_cancelled() => Exec::Cancelled,
        Ok(Err(e)) if e.kind == ErrorKind::Timeout => expired(),
        Ok(Err(e)) => Exec::Failed(e.in_step(&step.id)),
        Err(_) => {
            cx.cancel.cancel();
            let _ = tokio::time::timeout(grace, fut.as_mut()).await;
            expired()
        }
    }
}

/// The main-flow state of one invocation.
pub(crate) struct Run {
    pub sh: Arc<Shared>,
    pub cp: Checkpoint,
    saved: Option<u64>,
    /// The step at the cursor was already counted (resuming a paused step).
    resumed: bool,
}

fn new_shared(inner: Arc<Inner>, cp: &Checkpoint, opts: &RunOptions) -> Arc<Shared> {
    let run_limit = inner.program.limits.run.duration();
    let remaining = run_limit.saturating_sub(Duration::from_millis(cp.active_time_ms));
    Arc::new(Shared {
        run_id: cp.run_id,
        input: cp.input.clone(),
        counters: Mutex::new(Counters {
            visits: cp.visits.clone(),
            steps: cp.steps_executed,
            usage: cp.usage.clone(),
            ask_deadlines: cp.ask_deadlines.clone(),
        }),
        emitter: Emitter { sink: opts.events.clone(), seq: AtomicU64::new(0), run_id: cp.run_id },
        cancel: opts.cancel.clone().unwrap_or_default(),
        run_deadline: Mutex::new(Instant::now() + remaining),
        inner,
    })
}

pub(crate) async fn start(inner: Arc<Inner>, input: Value, opts: RunOptions) -> RunResult {
    let p = inner.program.clone();
    let now = inner.opts.clock.now_ms();
    let run_id = opts.run_id.unwrap_or_default();
    let cp = Checkpoint {
        schema_version: agenz_model::checkpoint::CHECKPOINT_SCHEMA_VERSION,
        agent: AgentRef { name: p.name.clone(), version: p.version.clone(), digest: p.digest.clone() },
        run_id,
        version: 0,
        status: RunStatus::Running,
        input,
        state: state::initial(&p),
        cursor: Cursor::Step { step: p.entry.clone(), stack: vec![] },
        visits: IndexMap::new(),
        steps_executed: 0,
        active_time_ms: 0,
        started_at_ms: now,
        updated_at_ms: now,
        pending: vec![],
        answers: IndexMap::new(),
        usage: Usage::default(),
        limit_jumped: false,
        last_value: None,
        ask_deadlines: IndexMap::new(),
        result: None,
    };
    let sh = new_shared(inner, &cp, &opts);
    let mut run = Run { sh, cp, saved: None, resumed: false };
    run.sh.emitter.emit(Event::RunStarted { run_id, agent: p.name.clone() });
    let span = tracing::info_span!("agenz.run", agenz.agent = %p.name, agenz.run_id = %run_id);
    use tracing::Instrument;
    run.drive().instrument(span).await
}

fn resolve_key(pending: &[AskRequest], key: &str) -> Option<usize> {
    if let Some(i) = pending.iter().position(|r| r.key == key) {
        return Some(i);
    }
    let matches: Vec<usize> =
        pending.iter().enumerate().filter(|(_, r)| r.ask_id.as_str() == key).map(|(i, _)| i).collect();
    if matches.len() == 1 { Some(matches[0]) } else { None }
}

fn check_upgrade(p: &agenz_model::Program, cp: &Checkpoint) -> Result<(), String> {
    for (k, v) in &cp.state {
        let Some(f) = p.state.get(k) else { return Err(format!("state field `{k}` no longer exists")) };
        p.types.conform(&f.value_ty(), v.clone()).map_err(|e| format!("state field `{k}`: {e}"))?;
    }
    let mut steps: Vec<&StepId> = vec![];
    match &cp.cursor {
        Cursor::Step { step, stack } => {
            steps.push(step);
            steps.extend(stack.iter().flat_map(|f| f.then.iter().chain(std::iter::once(&f.caller))));
        }
        Cursor::Fork(fs) => {
            steps.push(&fs.step);
            for b in &fs.branches {
                steps.extend(b.at.iter());
            }
        }
        Cursor::Finished => {}
    }
    for s in steps {
        if !p.steps.contains_key(s) {
            return Err(format!("step `{s}` no longer exists"));
        }
    }
    for r in &cp.pending {
        if !p.asks.contains_key(&r.ask_id) {
            return Err(format!("ask `{}` no longer exists", r.ask_id));
        }
    }
    Ok(())
}

pub(crate) async fn resume(
    inner: Arc<Inner>,
    run_id: RunId,
    answers: Map<String, Value>,
    opts: RunOptions,
) -> Result<RunResult, EngineError> {
    let p = inner.program.clone();
    let Some(mut cp) = inner.store.load(run_id).await? else { return Err(EngineError::UnknownRun(run_id)) };
    if cp.agent.name != p.name {
        return Err(EngineError::WrongAgent(run_id, cp.agent.name.clone()));
    }
    if cp.status != RunStatus::Paused {
        return Err(EngineError::NotPaused { run_id, status: cp.status.as_str().to_string() });
    }
    if cp.agent.digest != p.digest {
        if !opts.allow_upgrade {
            return Err(EngineError::IncompatibleCheckpoint(format!(
                "the run was started by {} and this agent is {}; pass allow_upgrade to resume anyway",
                cp.agent.digest, p.digest
            )));
        }
        check_upgrade(&p, &cp).map_err(EngineError::IncompatibleCheckpoint)?;
        cp.agent.digest = p.digest.clone();
        cp.agent.version = p.version.clone();
    }
    // Validate every answer before applying any.
    let mut accepted: Vec<(AskRequest, Value)> = vec![];
    for (k, v) in answers {
        let Some(i) = resolve_key(&cp.pending, &k) else {
            let known: Vec<&str> = cp.pending.iter().map(|r| r.key.as_str()).collect();
            return Err(EngineError::InvalidAnswer {
                key: k,
                message: format!("not a pending ask (pending: {})", known.join(", ")),
            });
        };
        let req = cp.pending[i].clone();
        let decl = &p.asks[&req.ask_id];
        let v = crate::ask::validate_answer(&p, decl, &req, v)
            .map_err(|m| EngineError::InvalidAnswer { key: req.key.clone(), message: m })?;
        accepted.push((req, v));
    }
    for (req, v) in accepted {
        match (&mut cp.cursor, req.branch) {
            (Cursor::Fork(fs), Some(b)) => {
                if let Some(bs) = fs.branches.iter_mut().find(|x| x.index == b) {
                    bs.answers.insert(req.key.clone(), v);
                }
            }
            _ => {
                cp.answers.insert(req.key.clone(), v);
            }
        }
    }
    claim(&inner, &mut cp).await?;
    let saved = Some(cp.version);
    let sh = new_shared(inner, &cp, &opts);
    let mut run = Run { sh, cp, saved, resumed: true };
    run.sh.emitter.emit(Event::RunStarted { run_id, agent: p.name.clone() });
    let span = tracing::info_span!("agenz.run", agenz.agent = %p.name, agenz.run_id = %run_id, resumed = true);
    use tracing::Instrument;
    Ok(run.drive().instrument(span).await)
}

/// Take a paused run for this worker before anything executes: a compare-and-set of the
/// checkpoint to `running` (D-52). A worker that loses the race gets `NotPaused` and runs
/// nothing, so a resumed step and its side effects happen once across processes.
async fn claim(inner: &Inner, cp: &mut Checkpoint) -> Result<(), EngineError> {
    let expected = cp.version;
    cp.status = RunStatus::Running;
    cp.version = expected + 1;
    cp.updated_at_ms = inner.opts.clock.now_ms();
    match inner.store.save(cp, Some(expected)).await {
        Ok(()) => Ok(()),
        Err(StoreError::Conflict { .. }) => {
            let status = match inner.store.load(cp.run_id).await {
                Ok(Some(now)) if now.status != RunStatus::Paused => now.status.as_str().to_string(),
                // Paused again (a later pause) or gone: another worker took this pause.
                _ => "taken by another worker".to_string(),
            };
            Err(EngineError::NotPaused { run_id: cp.run_id, status })
        }
        Err(e) => Err(e.into()),
    }
}

pub(crate) async fn cancel_paused(inner: Arc<Inner>, run_id: RunId) -> Result<Option<RunResult>, EngineError> {
    let Some(mut cp) = inner.store.load(run_id).await? else { return Ok(None) };
    if cp.status.is_terminal() {
        return Ok(Some(crate::result_of(&cp)));
    }
    if cp.status != RunStatus::Paused {
        return Err(EngineError::NotPaused { run_id, status: cp.status.as_str().to_string() });
    }
    claim(&inner, &mut cp).await?;
    let saved = Some(cp.version);
    let sh = new_shared(inner, &cp, &RunOptions::default());
    let mut run = Run { sh, cp, saved, resumed: false };
    Ok(Some(run.stop("cancelled").await))
}

// Short-lived and returned by value once per step; boxing buys nothing.
#[allow(clippy::large_enum_variant)]
enum Flow {
    Continue,
    Return(RunResult),
}

impl Run {
    fn p(&self) -> &agenz_model::Program {
        &self.sh.inner.program
    }

    fn sync_counters(&mut self) {
        let c = self.sh.counters.lock().expect("counters");
        self.cp.visits = c.visits.clone();
        self.cp.steps_executed = c.steps;
        self.cp.usage = c.usage.clone();
        self.cp.ask_deadlines = c.ask_deadlines.clone();
    }

    fn active_ms(&self) -> u64 {
        let limit = self.p().limits.run.duration();
        let remaining = self.sh.run_deadline().saturating_duration_since(Instant::now());
        limit.saturating_sub(remaining).as_millis() as u64
    }

    async fn save(&mut self) -> Result<(), RunError> {
        self.sync_counters();
        self.cp.active_time_ms = self.active_ms();
        self.cp.updated_at_ms = self.sh.now_ms();
        self.cp.version = self.saved.map(|v| v + 1).unwrap_or(1);
        match self.sh.inner.store.save(&self.cp, self.saved).await {
            Ok(()) => {
                self.saved = Some(self.cp.version);
                Ok(())
            }
            Err(e) => Err(RunError::from(e)),
        }
    }

    fn meta(&self, stopped_by: Option<String>) -> RunMeta {
        RunMeta {
            steps: self.cp.steps_executed,
            visits: self.cp.visits.clone(),
            active_time_ms: self.cp.active_time_ms,
            usage: self.cp.usage.clone(),
            stopped_by,
        }
    }

    async fn finish(
        &mut self,
        status: RunStatus,
        output: Option<Map<String, Value>>,
        error: Option<RunError>,
        stopped_by: Option<String>,
    ) -> RunResult {
        self.sync_counters();
        self.cp.active_time_ms = self.active_ms();
        let partial = if status == RunStatus::Stopped { Some(self.partial()) } else { None };
        self.cp.status = status;
        self.cp.cursor = Cursor::Finished;
        self.cp.pending.clear();
        let result = RunResult {
            run_id: self.cp.run_id,
            agent: self.p().name.clone(),
            status,
            output,
            partial,
            pending: vec![],
            error,
            meta: self.meta(stopped_by),
        };
        self.cp.result = Some(result.clone());
        let result = match self.save().await {
            Ok(()) => result,
            Err(e) => {
                tracing::warn!(error = %e, "could not save the final checkpoint");
                let mut r = result;
                if r.status == RunStatus::Completed {
                    r.status = RunStatus::Failed;
                    r.output = None;
                    r.error = Some(e);
                }
                r
            }
        };
        self.sh.emitter.emit(Event::RunEnded { result: result.clone() });
        result
    }

    fn partial(&self) -> Map<String, Value> {
        let mut m = Map::new();
        match &self.p().outputs {
            Some(outs) => {
                for (k, ty) in outs {
                    if let Some(v) = self.cp.state.get(k)
                        && self.p().types.conform(ty, v.clone()).is_ok()
                    {
                        m.insert(k.clone(), v.clone());
                    }
                }
            }
            None => {
                if let Some(v) = &self.cp.last_value {
                    m.insert("result".into(), v.clone());
                }
            }
        }
        m
    }

    async fn fail(&mut self, e: RunError, stopped_by: Option<String>) -> RunResult {
        self.finish(RunStatus::Failed, None, Some(e), stopped_by).await
    }

    async fn stop(&mut self, reason: &str) -> RunResult {
        self.finish(RunStatus::Stopped, None, None, Some(reason.to_string())).await
    }

    async fn complete(&mut self, out: Map<String, Value>) -> RunResult {
        let types = self.p().output_types();
        let mut checked = Map::new();
        for (k, ty) in &types {
            let Some(v) = out.get(k) else {
                let e = RunError::new(ErrorKind::InvalidOutput, format!("output `{k}` is missing"));
                return self.fail(e, None).await;
            };
            match self.p().types.conform(ty, v.clone()) {
                Ok(v) => {
                    checked.insert(k.clone(), v);
                }
                Err(e) => {
                    let e = RunError::new(ErrorKind::InvalidOutput, format!("output `{k}`: {e}"));
                    return self.fail(e, None).await;
                }
            }
        }
        self.finish(RunStatus::Completed, Some(checked), None, None).await
    }

    /// The run ends without an explicit `end` output (D-10).
    async fn implicit_end(&mut self) -> RunResult {
        match self.p().outputs.clone() {
            Some(outs) => {
                let mut m = Map::new();
                for k in outs.keys() {
                    match self.cp.state.get(k) {
                        Some(v) => {
                            m.insert(k.clone(), v.clone());
                        }
                        None => {
                            if self.p().state.get(k).is_some_and(|f| f.reads_optional()) {
                                m.insert(k.clone(), Value::Null);
                            } else {
                                let e = RunError::new(ErrorKind::Eval, format!("output `{k}`: `${k}` is not set"));
                                return self.fail(e, None).await;
                            }
                        }
                    }
                }
                self.complete(m).await
            }
            None => {
                let mut m = Map::new();
                m.insert("result".into(), self.cp.last_value.clone().unwrap_or(Value::Null));
                self.complete(m).await
            }
        }
    }

    /// Apply a limit's action. `keep_stack` for step-level jumps.
    async fn on_limit(
        &mut self,
        lim: &OnLimit,
        reason: String,
        msg: String,
        stack: Vec<Frame>,
        at: Option<&StepId>,
    ) -> Flow {
        match lim {
            OnLimit::Fail => {
                let kind = if reason.starts_with("timeout") { ErrorKind::Timeout } else { ErrorKind::Limit };
                let mut e = RunError::new(kind, msg);
                if let Some(s) = at {
                    e = e.in_step(s);
                }
                Flow::Return(self.fail(e, Some(reason)).await)
            }
            OnLimit::End => Flow::Return(self.stop(&reason).await),
            OnLimit::Goto(s) => {
                if at == Some(s) {
                    let e = RunError::new(ErrorKind::Timeout, msg);
                    return Flow::Return(self.fail(e, Some(reason)).await);
                }
                self.cp.cursor = Cursor::Step { step: s.clone(), stack };
                Flow::Continue
            }
        }
    }

    async fn apply_writes(&mut self, writes: &[agenz_model::Write], step: &StepId) -> Result<(), RunError> {
        let p = self.sh.inner.program.clone();
        let mut changed: Vec<String> = vec![];
        for w in writes {
            state::apply(&p, &mut self.cp.state, w).map_err(|e| e.in_step(step))?;
            if !changed.contains(&w.field) {
                changed.push(w.field.clone());
            }
        }
        for f in changed {
            let value = self.cp.state.get(&f).cloned().unwrap_or(Value::Null);
            self.sh.emitter.emit(Event::StateUpdated { field: f, value });
        }
        Ok(())
    }

    /// Move along a hop from `step`. Returns a result when the run ends.
    async fn follow(&mut self, step: &StepId, hop: Hop, mut stack: Vec<Frame>) -> Flow {
        match hop {
            Hop::Finish(out) => Flow::Return(self.complete(out).await),
            Hop::Fallthrough | Hop::To(Target::End) => Flow::Return(self.implicit_end().await),
            Hop::To(Target::Step { step: s }) => {
                self.cp.cursor = Cursor::Step { step: s, stack };
                Flow::Continue
            }
            Hop::To(Target::Call { target, then }) => {
                if stack.len() >= MAX_CALL_DEPTH {
                    let e =
                        RunError::new(ErrorKind::Limit, format!("call depth exceeds {MAX_CALL_DEPTH}")).in_step(step);
                    return Flow::Return(self.fail(e, None).await);
                }
                stack.push(Frame { then, caller: step.clone() });
                self.cp.cursor = Cursor::Step { step: target, stack };
                Flow::Continue
            }
            Hop::To(Target::Return) => match stack.pop() {
                Some(Frame { then: Some(t), .. }) => {
                    self.cp.cursor = Cursor::Step { step: t, stack };
                    Flow::Continue
                }
                _ => {
                    let e = RunError::new(ErrorKind::Internal, "`return` with no caller").in_step(step);
                    Flow::Return(self.fail(e, None).await)
                }
            },
        }
    }

    fn budget(&self) -> u32 {
        let m = self.p().limits.max_steps;
        // D-19: after an `on_limit` jump only the target step may run past the limit.
        if self.cp.limit_jumped { m.saturating_add(1) } else { m }
    }

    async fn pause(&mut self, pending: Vec<AskRequest>) -> RunResult {
        self.cp.status = RunStatus::Paused;
        self.cp.pending = pending.clone();
        let res = RunResult {
            run_id: self.cp.run_id,
            agent: self.p().name.clone(),
            status: RunStatus::Paused,
            output: None,
            partial: None,
            pending,
            error: None,
            meta: RunMeta::default(),
        };
        if let Err(e) = self.save().await {
            return self.fail(e, None).await;
        }
        let res = RunResult { meta: self.meta(None), ..res };
        self.cp.result = None;
        self.sh.emitter.emit(Event::RunEnded { result: res.clone() });
        res
    }

    pub(crate) async fn drive(&mut self) -> RunResult {
        loop {
            if self.sh.cancel.is_cancelled() {
                return self.stop("cancelled").await;
            }
            let p = self.sh.inner.program.clone();
            let wall = p.limits.wall.as_millis();
            if self.sh.now_ms().saturating_sub(self.cp.started_at_ms) > wall {
                return self.run_timeout("timeout:wall").await;
            }
            if Instant::now() >= self.sh.run_deadline() {
                return self.run_timeout("timeout:run").await;
            }
            let flow = match self.cp.cursor.clone() {
                Cursor::Finished => {
                    return self.cp.result.clone().unwrap_or_else(|| crate::result_of(&self.cp));
                }
                Cursor::Fork(fs) => {
                    self.resumed = false;
                    self.run_fork(fs).await
                }
                Cursor::Step { step, stack } => self.step(step, stack).await,
            };
            if let Flow::Return(r) = flow {
                return r;
            }
        }
    }

    async fn run_timeout(&mut self, reason: &str) -> RunResult {
        // D-18: run and wall timeouts follow limits.on_timeout for fail/end; a step
        // target is treated as fail.
        match self.p().limits.on_timeout {
            OnLimit::End => self.stop(reason).await,
            _ => {
                let e = RunError::new(
                    ErrorKind::Timeout,
                    format!("run exceeded its {} limit", &reason["timeout:".len()..]),
                );
                self.fail(e, Some(reason.to_string())).await
            }
        }
    }

    async fn step_timeout(&mut self, step: &Step, stack: Vec<Frame>) -> Flow {
        let lim = step.on_timeout.clone().unwrap_or_else(|| self.p().limits.on_timeout.clone());
        let reason = format!("timeout:{}", step.id);
        self.on_limit(&lim, reason, format!("step `{}` timed out", step.id), stack, Some(&step.id)).await
    }

    async fn step(&mut self, id: StepId, stack: Vec<Frame>) -> Flow {
        let p = self.sh.inner.program.clone();
        let Some(step) = p.steps.get(&id) else {
            let e = RunError::new(ErrorKind::Internal, format!("unknown step `{id}`"));
            return Flow::Return(self.fail(e, None).await);
        };
        let resumed = std::mem::take(&mut self.resumed);
        if !resumed {
            match gate(&self.sh, step, self.budget()) {
                Gate::Run => {}
                Gate::Loop(lim) => {
                    let reason = format!("loop:{id}");
                    let msg = format!("step `{id}` reached its loop limit");
                    return self.on_limit(&lim, reason, msg, stack, None).await;
                }
                Gate::MaxSteps => {
                    let lim = p.limits.on_limit.clone();
                    if matches!(lim, OnLimit::Goto(_)) {
                        if self.cp.limit_jumped {
                            let e = RunError::new(ErrorKind::Limit, "max_steps reached again after on_limit");
                            return Flow::Return(self.fail(e, Some("max_steps".into())).await);
                        }
                        self.cp.limit_jumped = true;
                    }
                    let msg = format!("the run reached max_steps ({})", p.limits.max_steps);
                    return self.on_limit(&lim, "max_steps".into(), msg, vec![], None).await;
                }
            }
        }
        let started = Instant::now();
        self.sh.emitter.emit(Event::StepStarted { step: id.clone(), branch: None });
        let caller = stack.last().map(|f| f.caller.to_string());

        // Ask phase.
        let empty = IndexMap::new();
        let prepared = {
            let state = self.cp.state.clone();
            let ctx = StepCtx { state: &state, locals: &empty, caller: caller.clone() };
            prepare_asks(&self.sh, step, None, &ctx, &mut self.cp.answers)
        };
        match prepared {
            Err(e) => return Flow::Return(self.fail(e, None).await),
            Ok(Prepared::TimedOut) => return self.step_timeout(step, stack).await,
            Ok(Prepared::Ready) => {}
            Ok(Prepared::Ask(reqs)) => {
                // Save before asking, so whoever answers may resume the run elsewhere.
                self.cp.pending = reqs.clone();
                if let Err(e) = self.save().await {
                    return Flow::Return(self.fail(e, None).await);
                }
                self.cp.pending.clear();
                let mut answers = std::mem::take(&mut self.cp.answers);
                let r = call_humans(&self.sh, step, None, reqs, &mut answers).await;
                self.cp.answers = answers;
                match r {
                    Err(e) => return Flow::Return(self.fail(e, None).await),
                    Ok(Asked::TimedOut) => return self.step_timeout(step, stack).await,
                    Ok(Asked::Deferred(deferred)) if !deferred.is_empty() => {
                        self.cp.cursor = Cursor::Step { step: id.clone(), stack };
                        return Flow::Return(self.pause(deferred).await);
                    }
                    Ok(Asked::Deferred(_)) => {}
                }
            }
        }
        let locals = bind_answers(&self.sh, step, None, &empty, &self.cp.answers);

        // Forks become a cursor state.
        if matches!(step.kind, StepKind::Parallel(_) | StepKind::Map(_)) {
            let state = self.cp.state.clone();
            let ctx = StepCtx { state: &state, locals: &locals, caller };
            match fork::create(&self.sh, step, &ctx, stack.clone()) {
                Ok(fs) => {
                    self.clear_answers(step);
                    self.cp.cursor = Cursor::Fork(fs);
                    return Flow::Continue;
                }
                Err(e) => return Flow::Return(self.fail(e.in_step(&id), None).await),
            }
        }

        let state = self.cp.state.clone();
        let ctx = StepCtx { state: &state, locals: &locals, caller };
        let r = exec_timed(&self.sh, step, &ctx, None, None, &self.sh.cancel).await;
        let ended = |sh: &Shared| {
            sh.emitter.emit(Event::StepEnded {
                step: id.clone(),
                branch: None,
                duration_ms: started.elapsed().as_millis() as u64,
            })
        };
        match r {
            Exec::Done(done) => {
                let applied = self.apply_writes(&done.writes, &id).await;
                ended(&self.sh);
                if let Err(e) = applied {
                    return Flow::Return(self.fail(e, None).await);
                }
                if !matches!(step.kind, StepKind::End(_)) {
                    self.cp.last_value = Some(done.value.clone());
                }
                self.clear_answers(step);
                let flow = self.follow(&id, done.hop, stack).await;
                if let Flow::Continue = flow
                    && self.sh.inner.opts.persist_every_step
                    && let Err(e) = self.save().await
                {
                    return Flow::Return(self.fail(e, None).await);
                }
                flow
            }
            other => {
                ended(&self.sh);
                match other {
                    Exec::Failed(e) => Flow::Return(self.fail(e, None).await),
                    Exec::StepTimeout => self.step_timeout(step, stack).await,
                    Exec::RunTimeout | Exec::GroupTimeout => Flow::Return(self.run_timeout("timeout:run").await),
                    _ => Flow::Return(self.stop("cancelled").await),
                }
            }
        }
    }

    fn clear_answers(&mut self, step: &Step) {
        for id in &step.asks {
            let k = ask_key(id, None);
            self.cp.answers.shift_remove(&k);
            self.sh.counters.lock().expect("counters").ask_deadlines.shift_remove(&k);
        }
    }

    async fn run_fork(&mut self, fs: agenz_model::ForkState) -> Flow {
        let p = self.sh.inner.program.clone();
        let Some(step) = p.steps.get(&fs.step).cloned() else {
            let e = RunError::new(ErrorKind::Internal, format!("unknown step `{}`", fs.step));
            return Flow::Return(self.fail(e, None).await);
        };
        let stack = fs.stack.clone();
        let snapshot = Arc::new(self.cp.state.clone());
        let started = Instant::now();
        let out = fork::run(&self.sh, &step, fs, snapshot).await;
        let ended = |sh: &Shared| {
            sh.emitter.emit(Event::StepEnded {
                step: step.id.clone(),
                branch: None,
                duration_ms: started.elapsed().as_millis() as u64,
            })
        };
        if !matches!(out, fork::Outcome::Done { .. } | fork::Outcome::Paused { .. }) {
            ended(&self.sh);
        }
        match out {
            fork::Outcome::Done { value, writes } => {
                let applied = self.apply_writes(&writes, &step.id).await;
                ended(&self.sh);
                if let Err(e) = applied {
                    return Flow::Return(self.fail(e, None).await);
                }
                self.cp.last_value = Some(value);
                let hop = match &step.next {
                    Some(t) => Hop::To(t.clone()),
                    None => Hop::Fallthrough,
                };
                let flow = self.follow(&step.id, hop, stack).await;
                if let Flow::Continue = flow
                    && self.sh.inner.opts.persist_every_step
                    && let Err(e) = self.save().await
                {
                    return Flow::Return(self.fail(e, None).await);
                }
                flow
            }
            fork::Outcome::Paused { fs, pending } => {
                self.cp.cursor = Cursor::Fork(fs);
                Flow::Return(self.pause(pending).await)
            }
            fork::Outcome::Failed(e) => Flow::Return(self.fail(e.in_step(&step.id), None).await),
            fork::Outcome::Timeout => self.step_timeout(&step, stack).await,
            fork::Outcome::RunTimeout => Flow::Return(self.run_timeout("timeout:run").await),
            fork::Outcome::Cancelled => Flow::Return(self.stop("cancelled").await),
        }
    }
}
