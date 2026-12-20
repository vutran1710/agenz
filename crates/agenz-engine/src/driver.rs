//! The run's driver: it owns the checkpoint and moves its threads
//! (`07-execution.md`). Each step runs as a task ([`crate::step`]); the driver decides
//! when a thread may start its next step (waiting for branches, merging what they
//! delivered, limits), and applies what the step did (save, `next`, errors, forks,
//! asks). The run pauses when no thread can move and someone was asked.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz_model::checkpoint::CHECKPOINT_SCHEMA_VERSION;
use agenz_model::{
    Action, AgentRef, AskRequest, Branch, Checkpoint, ErrorKind, Event, Hook, MAIN_THREAD, Meta, OnError, OnLimit,
    Program, ReadyKind, RunError, RunId, RunInput, RunMeta, RunResult, RunStatus, SayHook, SayRequest, Step, StepId,
    StoreError, Thread, ThreadStatus, Wait, Write,
};
use indexmap::IndexMap;
use serde_json::{Map, Value};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use crate::clock::RunClock;
use crate::flow::{self, Move};
use crate::scope::ThreadScope;
use crate::shared::{DriverMsg, Emitter, Progress, Shared};
use crate::step::{Outcome, StepJob, StepOutcome, run_step};
use crate::{EngineError, Inner, RunOptions, result_of, state};

/// How a run ends.
#[derive(Debug)]
enum End {
    Completed,
    /// The error, and the limit behind it (`stopped_by`).
    Failed(RunError, Option<String>),
    /// `stopped_by`.
    Stopped(String),
}

enum Exit {
    End(End),
    Pause,
}

type Flow<T = ()> = Result<T, End>;

/// What `wait:` decided for a step about to run.
struct Go {
    /// A branch the step waited on failed.
    error: Option<(RunError, Option<String>)>,
    /// Fields that read as null for the step.
    masked: Vec<String>,
}

struct Kid {
    id: u32,
    status: ThreadStatus,
    detached: bool,
    may_write: Vec<String>,
    start: StepId,
    join: StepId,
    error: Option<(RunError, Option<String>)>,
}

fn live(s: ThreadStatus) -> bool {
    !matches!(s, ThreadStatus::Delivered | ThreadStatus::Failed)
}

/// Fields only `others` may write, not `kept`.
fn only_written_by(others: &[&Kid], kept: &[&Kid]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for k in others {
        for f in &k.may_write {
            if !kept.iter().any(|x| x.may_write.contains(f)) && !out.contains(f) {
                out.push(f.clone());
            }
        }
    }
    out
}

struct Driver {
    sh: Arc<Shared>,
    rx: mpsc::UnboundedReceiver<DriverMsg>,
    cp: Checkpoint,
    /// The stored version, for compare-and-set.
    saved: Option<u64>,
    tasks: JoinSet<StepOutcome>,
    /// Threads with a step in flight: its ticket and cancellation token.
    executing: IndexMap<u32, (u64, CancellationToken)>,
    next_ticket: u64,
}

impl Driver {
    fn new(inner: Arc<Inner>, cp: Checkpoint, opts: &RunOptions, saved: Option<u64>) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let sh = Arc::new(Shared {
            run_id: cp.run_id,
            input: Value::String(cp.input.clone()),
            context: Value::Object(cp.context.clone()),
            emitter: Emitter::new(opts.events.clone(), cp.run_id),
            cancel: opts.cancel.clone().unwrap_or_default(),
            clock: RunClock::new(Duration::from_millis(cp.active_time_ms)),
            usage: Mutex::new(cp.usage.clone()),
            to_driver: tx,
            inner,
        });
        Driver { sh, rx, cp, saved, tasks: JoinSet::new(), executing: IndexMap::new(), next_ticket: 0 }
    }

    fn p(&self) -> Arc<Program> {
        self.sh.inner.program.clone()
    }

    // ---------------------------------------------------------------------------------
    // Threads

    fn idx(&self, id: u32) -> Option<usize> {
        self.cp.threads.iter().position(|t| t.id == id)
    }

    fn thread(&self, id: u32) -> Option<&Thread> {
        self.cp.threads.iter().find(|t| t.id == id)
    }

    /// What the thread's next step receives: what the step before it passed on (the
    /// main thread starts with the run's text). A thread saved by a version before
    /// pipelines has none: its steps read `$input` as they did then, as the run's text.
    fn input_of(&self, id: u32) -> Value {
        self.thread(id).and_then(|t| t.input.clone()).unwrap_or_else(|| self.sh.input.clone())
    }

    fn thread_mut(&mut self, id: u32) -> &mut Thread {
        let i = self.idx(id).expect("live thread");
        &mut self.cp.threads[i]
    }

    /// The `_meta` of the state a thread sees.
    fn metas(&self, id: u32) -> &IndexMap<String, Meta> {
        match self.thread(id).and_then(|t| t.branch.as_ref()) {
            Some(b) => &b.metas,
            None => &self.cp.metas,
        }
    }

    /// The `_meta` of what the thread's next step receives.
    fn input_meta_of(&self, id: u32) -> Meta {
        self.thread(id).and_then(|t| t.input_meta.clone()).unwrap_or_default()
    }

    /// The state a thread sees: the main state, or a branch's own.
    fn view(&self, id: u32) -> &IndexMap<String, Value> {
        match self.thread(id).and_then(|t| t.branch.as_ref()) {
            Some(b) => &b.state,
            None => &self.cp.state,
        }
    }

    fn set_status(&mut self, id: u32, s: ThreadStatus) -> bool {
        let t = self.thread_mut(id);
        let changed = t.status != s;
        t.status = s;
        changed
    }

    /// Unmerged children of a thread, in `(group, index)` order.
    fn children(&self, id: u32) -> Vec<Kid> {
        let mut kids: Vec<(&Thread, &Branch)> = self
            .cp
            .threads
            .iter()
            .filter_map(|t| t.branch.as_ref().filter(|b| b.parent == id).map(|b| (t, b)))
            .collect();
        kids.sort_by_key(|(_, b)| (b.group, b.index));
        kids.into_iter()
            .map(|(t, b)| Kid {
                id: t.id,
                status: t.status,
                detached: b.detached,
                may_write: b.may_write.clone(),
                start: b.start.clone(),
                join: b.join.clone(),
                error: t.error.clone().map(|e| (e, t.stopped_by.clone())),
            })
            .collect()
    }

    fn waiting_keys(t: &Thread) -> Vec<String> {
        Progress::from_value(t.progress.as_ref()).map(|p| p.waiting).unwrap_or_default()
    }

    /// Withdraw asks: pending requests, answers and deadlines of these keys.
    fn withdraw(&mut self, keys: &[String]) {
        if keys.is_empty() {
            return;
        }
        self.cp.pending.retain(|r| !keys.contains(&r.key));
        for k in keys {
            self.cp.answers.shift_remove(k);
            self.cp.ask_deadlines.shift_remove(k);
        }
    }

    /// Remove a thread and every thread under it, cancelling their steps in flight and
    /// withdrawing their asks.
    fn remove_subtree(&mut self, id: u32) {
        for k in self.children(id) {
            self.remove_subtree(k.id);
        }
        if let Some((_, tok)) = self.executing.shift_remove(&id) {
            tok.cancel();
        }
        if let Some(t) = self.thread(id) {
            let keys = Self::waiting_keys(t);
            self.withdraw(&keys);
        }
        self.cp.threads.retain(|t| t.id != id);
    }

    /// Fail a thread: the run, for the main thread; a branch becomes `Failed` (its own
    /// branches are cancelled) and whoever waits on it fails in turn.
    fn fail_thread(&mut self, id: u32, e: RunError, stopped_by: Option<String>) -> Flow {
        if id == MAIN_THREAD {
            return Err(End::Failed(e, stopped_by));
        }
        for k in self.children(id) {
            self.remove_subtree(k.id);
        }
        let keys = self.thread(id).map(Self::waiting_keys).unwrap_or_default();
        self.withdraw(&keys);
        let t = self.thread_mut(id);
        t.status = ThreadStatus::Failed;
        t.error = Some(e);
        t.stopped_by = stopped_by;
        t.progress = None;
        Ok(())
    }

    /// Writes by a thread: through the reducers into its view; a branch also buffers
    /// them for its parent. Main-state changes emit `state_updated`, once per field.
    fn apply_writes(&mut self, id: u32, writes: &[Write]) -> Result<(), RunError> {
        let p = self.p();
        if id == MAIN_THREAD {
            let mut changed: Vec<&str> = vec![];
            for w in writes {
                state::apply(&p, &mut self.cp.state, w)?;
                state::apply_meta(&p, &mut self.cp.metas, w);
                if !changed.contains(&w.field.as_str()) {
                    changed.push(&w.field);
                }
            }
            for f in changed {
                let value = self.cp.state.get(f).cloned().unwrap_or(Value::Null);
                self.sh.emitter.emit(Event::StateUpdated { field: f.to_string(), value });
            }
        } else {
            let b = self.thread_mut(id).branch.as_mut().expect("branch");
            for w in writes {
                state::apply(&p, &mut b.state, w)?;
                state::apply_meta(&p, &mut b.metas, w);
                b.writes.push(w.clone());
            }
        }
        Ok(())
    }

    /// Merge every delivered child into the thread, in `(group, index)` order.
    fn merge_delivered(&mut self, id: u32) -> Flow {
        for k in self.children(id) {
            if k.status != ThreadStatus::Delivered {
                continue;
            }
            let writes =
                self.thread(k.id).and_then(|t| t.branch.as_ref()).map(|b| b.writes.clone()).unwrap_or_default();
            self.remove_subtree(k.id);
            self.apply_writes(id, &writes).map_err(|e| End::Failed(e, None))?;
        }
        Ok(())
    }

    // ---------------------------------------------------------------------------------
    // Scheduling

    /// Move every thread as far as it can go without waiting on a step in flight.
    fn schedule(&mut self) -> Flow {
        for _ in 0..10_000 {
            let ids: Vec<u32> = self.cp.threads.iter().map(|t| t.id).collect();
            let mut changed = false;
            for id in ids {
                changed |= self.advance(id)?;
            }
            if !changed {
                return Ok(());
            }
        }
        Err(End::Failed(RunError::new(ErrorKind::Internal, "the run's threads did not settle"), None))
    }

    /// Advance one thread: wait, merge, check limits, count and start its step.
    /// Returns whether anything changed.
    fn advance(&mut self, id: u32) -> Flow<bool> {
        let p = self.p();
        let Some(t) = self.thread(id) else { return Ok(false) };
        if self.executing.contains_key(&id) || !matches!(t.status, ThreadStatus::Running | ThreadStatus::Waiting) {
            return Ok(false);
        }
        let Some(at) = t.at.clone() else {
            if id == MAIN_THREAD {
                return self.end_main();
            }
            let e = RunError::new(ErrorKind::Internal, "a branch ended before reaching its join");
            self.fail_thread(id, e, None)?;
            return Ok(true);
        };
        if t.branch.as_ref().is_some_and(|b| b.join == at) {
            return self.deliver(id);
        }
        let Some(step) = p.steps.get(&at) else {
            let e = RunError::new(ErrorKind::Internal, format!("unknown step `{at}`"));
            self.fail_thread(id, e, None)?;
            return Ok(true);
        };
        if let Some(prog) = Progress::from_value(t.progress.as_ref()) {
            // Counted already: a step resumed after a pause runs again.
            self.start(id, step, prog, None);
            return Ok(true);
        }
        // 1. Wait for the branches it reads, then merge what they delivered.
        let Some(go) = self.check_wait(id, step) else {
            let c = self.set_status(id, ThreadStatus::Waiting);
            return Ok(c);
        };
        self.merge_delivered(id)?;
        // 2. Limits. A step past its own run limit does not run: the run takes its
        // `on_max` (the end by default), and on from there.
        if self.past_max_runs(step) {
            // A branch it waited on failed: that error stands, limit or not.
            if let Some((e, sb)) = go.error {
                self.fail_thread(id, e.in_step(&step.id), sb)?;
                return Ok(true);
            }
            let prog = Progress { masked: go.masked, ..Default::default() };
            self.take_on_max(id, step, &prog)?;
            return Ok(true);
        }
        let lim = &p.limits;
        if self.cp.steps_executed + 1 > lim.max_steps {
            let msg = format!("the run reached max_steps ({})", lim.max_steps);
            return Err(self.on_limit("max_steps", ErrorKind::Limit, msg));
        }
        if self.sh.clock.elapsed() > lim.timeout.duration() {
            let msg = format!("the run's working time passed its limit ({})", lim.timeout);
            return Err(self.on_limit("timeout", ErrorKind::Timeout, msg));
        }
        // Count the run, then start it.
        *self.cp.runs.entry(at.to_string()).or_insert(0) += 1;
        self.cp.steps_executed += 1;
        let prog = Progress { seq: self.cp.steps_executed, masked: go.masked, ..Default::default() };
        self.start(id, step, prog, go.error);
        Ok(true)
    }

    /// `wait:` (`07-execution.md`, "Waiting"). `None` while the step must wait; going
    /// ahead detaches the branches `first` or a list leaves behind, and consumes failed
    /// branches the step waited on.
    fn check_wait(&mut self, id: u32, step: &Step) -> Option<Go> {
        let kids = self.children(id);
        let relevant: Vec<&Kid> =
            kids.iter().filter(|k| !k.detached && k.may_write.iter().any(|f| step.reads.contains(f))).collect();
        let mut masked = vec![];
        let (consume, detach): (Vec<&Kid>, Vec<&Kid>) = match &step.wait {
            Wait::All => {
                if relevant.iter().any(|k| live(k.status)) {
                    return None;
                }
                (relevant.iter().copied().filter(|k| k.status == ThreadStatus::Failed).collect(), vec![])
            }
            Wait::First => {
                let delivered: Vec<&Kid> =
                    relevant.iter().copied().filter(|k| k.status == ThreadStatus::Delivered).collect();
                if relevant.is_empty() {
                    (vec![], vec![])
                } else if !delivered.is_empty() {
                    let others: Vec<&Kid> =
                        relevant.iter().copied().filter(|k| k.status != ThreadStatus::Delivered).collect();
                    masked = only_written_by(&others, &delivered);
                    (vec![], others)
                } else if relevant.iter().all(|k| k.status == ThreadStatus::Failed) {
                    (relevant.clone(), vec![])
                } else {
                    return None;
                }
            }
            Wait::Steps(list) => {
                let inner = self.sh.inner.clone();
                let targets: Vec<&Kid> = kids
                    .iter()
                    .filter(|k| !k.detached && inner.reach(&k.start, &k.join).iter().any(|s| list.contains(s)))
                    .collect();
                if targets.iter().any(|k| live(k.status)) {
                    return None;
                }
                // Relevant children that already delivered merge too; the rest are
                // detached, and the fields only they may write read as null.
                let listed = |k: &Kid| targets.iter().any(|t| t.id == k.id);
                let others: Vec<&Kid> =
                    relevant.iter().copied().filter(|k| !listed(k) && k.status != ThreadStatus::Delivered).collect();
                let mut kept = targets.clone();
                kept.extend(relevant.iter().copied().filter(|k| !listed(k) && k.status == ThreadStatus::Delivered));
                masked = only_written_by(&others, &kept);
                (targets.iter().copied().filter(|k| k.status == ThreadStatus::Failed).collect(), others)
            }
        };
        let error = consume.first().and_then(|k| k.error.clone());
        let consume: Vec<u32> = consume.iter().map(|k| k.id).collect();
        let detach: Vec<(u32, ThreadStatus)> = detach.iter().map(|k| (k.id, k.status)).collect();
        for k in consume {
            self.remove_subtree(k);
        }
        for (k, status) in detach {
            if status == ThreadStatus::Failed {
                self.remove_subtree(k);
            } else if let Some(b) = self.thread_mut(k).branch.as_mut() {
                b.detached = true;
            }
        }
        Some(Go { error, masked })
    }

    /// A thread at the end of its line (a branch at its join, the main thread at the
    /// end of the run) waits for its own branches that are not detached, merges them,
    /// and cancels the detached ones still running. `Err` from `failed` when one of
    /// them failed.
    fn settle_children(&mut self, id: u32) -> Flow<Settled> {
        let kids = self.children(id);
        if kids.iter().any(|k| !k.detached && live(k.status)) {
            return Ok(Settled::Waiting);
        }
        if let Some(k) = kids.iter().find(|k| !k.detached && k.status == ThreadStatus::Failed) {
            let (e, sb) =
                k.error.clone().unwrap_or_else(|| (RunError::new(ErrorKind::Internal, "a branch failed"), None));
            return Ok(Settled::Failed(e, sb));
        }
        for k in kids.iter().filter(|k| k.detached && k.status != ThreadStatus::Delivered) {
            self.remove_subtree(k.id);
        }
        self.merge_delivered(id)?;
        Ok(Settled::Done)
    }

    /// A branch at its join delivers.
    fn deliver(&mut self, id: u32) -> Flow<bool> {
        match self.settle_children(id)? {
            Settled::Waiting => Ok(self.set_status(id, ThreadStatus::Waiting)),
            Settled::Failed(e, sb) => {
                self.fail_thread(id, e, sb)?;
                Ok(true)
            }
            Settled::Done => {
                let t = self.thread_mut(id);
                t.status = ThreadStatus::Delivered;
                t.progress = None;
                Ok(true)
            }
        }
    }

    /// The main thread reached the end: wait for its branches, then complete.
    fn end_main(&mut self) -> Flow<bool> {
        match self.settle_children(MAIN_THREAD)? {
            Settled::Waiting => Ok(self.set_status(MAIN_THREAD, ThreadStatus::Waiting)),
            Settled::Failed(e, sb) => Err(End::Failed(e, sb)),
            Settled::Done => Err(End::Completed),
        }
    }

    fn on_limit(&self, reason: &str, kind: ErrorKind, msg: String) -> End {
        match self.sh.inner.program.limits.on_limit {
            OnLimit::Fail => End::Failed(RunError::new(kind, msg), Some(reason.to_string())),
            OnLimit::Stop => End::Stopped(reason.to_string()),
        }
    }

    /// Start a step's task (`step_started`).
    fn start(&mut self, id: u32, step: &Step, prog: Progress, wait_error: Option<(RunError, Option<String>)>) {
        let view = self.view(id).clone();
        let metas = self.metas(id).clone();
        let input = self.input_of(id);
        let input_meta = self.input_meta_of(id);
        let branch = self.thread(id).and_then(|t| t.branch.as_ref()).map(|_| id);
        let carry = {
            let t = self.thread_mut(id);
            t.progress = Some(prog.to_value());
            t.status = ThreadStatus::Running;
            t.failed = None;
            std::mem::take(&mut t.carry)
        };
        let token = self.sh.cancel.child_token();
        self.next_ticket += 1;
        let ticket = self.next_ticket;
        self.sh.emitter.emit(Event::StepStarted { step: step.id.clone(), branch });
        let job = StepJob {
            ticket,
            thread: id,
            branch,
            step: step.id.clone(),
            input,
            input_meta,
            view,
            metas,
            runs: self.cp.runs.clone(),
            steps: self.cp.steps_executed,
            answers: self.cp.answers.clone(),
            pending: self.cp.pending.iter().map(|r| (r.key.clone(), r.clone())).collect(),
            deadlines: self.cp.ask_deadlines.clone(),
            progress: prog,
            carry,
            wait_error,
            cancel: token.clone(),
        };
        self.executing.insert(id, (ticket, token));
        self.sh.clock.exec_begin();
        self.tasks.spawn(run_step(self.sh.clone(), job));
    }

    // ---------------------------------------------------------------------------------
    // Step outcomes

    async fn on_outcome(&mut self, o: StepOutcome) -> Flow {
        match self.executing.get(&o.thread) {
            Some((ticket, _)) if *ticket == o.ticket => {
                self.executing.shift_remove(&o.thread);
            }
            // A cancelled thread's step, finishing late: ignored.
            _ => return Ok(()),
        }
        let id = o.thread;
        let Some(t) = self.thread(id) else { return Ok(()) };
        let p = self.p();
        let Some(step) = p.steps.get(&o.step) else { return Ok(()) };
        // The step's asks: what it no longer waits for leaves `pending`.
        let mut drop_keys = Self::waiting_keys(t);
        drop_keys.extend(o.log.used.iter().cloned());
        self.cp.pending.retain(|r| !drop_keys.contains(&r.key));
        if let Outcome::Paused = o.outcome {
            for r in o.log.waiting {
                if !self.cp.pending.iter().any(|x| x.key == r.key) {
                    self.cp.pending.push(r);
                }
            }
            self.cp.answers.extend(o.log.answers);
            self.cp.ask_deadlines.extend(o.log.deadlines);
            let t = self.thread_mut(id);
            t.status = ThreadStatus::Paused;
            t.progress = Some(o.progress.to_value());
            return Ok(());
        }
        // The step is over: its answers are used up, every one keyed under it
        // (`<step>`, `<step>.2`, `<step>.<field>`, `<step>.confirm.<n>`): a step that
        // asked over several pauses may not have touched them all in its last run, and
        // its next run (in a cycle) must ask afresh.
        let prefix = format!("{}.", o.step);
        let own = |k: &String| *k == o.step.as_str() || k.starts_with(&prefix);
        self.cp.answers.retain(|k, _| !drop_keys.contains(k) && !own(k));
        self.cp.ask_deadlines.retain(|k, _| !drop_keys.contains(k) && !own(k));
        let branch = self.thread(id).and_then(|t| t.branch.as_ref()).map(|_| id);
        let ended_meta = match &o.outcome {
            Outcome::Done { meta, .. } => meta.clone(),
            _ => None,
        };
        let ended = Event::StepEnded {
            step: o.step.clone(),
            branch,
            duration_ms: o.started.elapsed().as_millis() as u64,
            meta: ended_meta,
        };
        match o.outcome {
            Outcome::Paused => unreachable!("handled above"),
            Outcome::Done { result, returned: true, hook_error, meta, .. } => {
                self.sh.emitter.emit(ended);
                self.thread_mut(id).last_meta = meta;
                // A message after `return` not delivered: `on_error` applies, as on any
                // step (`skip`: the run returns as decided, the message dropped).
                match (hook_error, &step.on_error) {
                    (Some(e), OnError::Fail) => {
                        let stopped_by = (e.kind == ErrorKind::Timeout).then(|| format!("timeout:{}", step.id));
                        self.thread_mut(id).last = result;
                        self.fail_thread(id, e, stopped_by)?;
                    }
                    (Some(e), OnError::Goto(s)) => {
                        self.thread_mut(id).last = result;
                        self.take_on_error(id, step, s, e, &o.progress)?;
                    }
                    _ if id == MAIN_THREAD => {
                        let t = self.thread_mut(id);
                        t.last = result;
                        t.at = None;
                        t.progress = None;
                    }
                    _ => {
                        let e = RunError::new(ErrorKind::Internal, "`return` in a parallel branch").in_step(&o.step);
                        self.fail_thread(id, e, None)?;
                    }
                }
            }
            Outcome::Done { result, locals, returned: false, case, hook_error, meta } => {
                let done = Done { result, meta, locals: &locals, case, hook_error };
                self.complete_step(id, step, done, o.progress, ended)?;
            }
            Outcome::Failed { error, stopped_by, case } => {
                self.sh.emitter.emit(ended);
                self.step_failed(id, step, error, stopped_by, case, o.progress)?;
            }
            Outcome::RoundsOut { work } => {
                self.sh.emitter.emit(ended);
                self.take_rounds_out(id, step, work, &o.progress)?;
            }
            Outcome::Cancelled => {
                self.sh.emitter.emit(ended);
                if self.sh.cancel.is_cancelled() {
                    return Err(End::Stopped("cancelled".into()));
                }
                let e = RunError::new(ErrorKind::Cancelled, "cancelled").in_step(&step.id);
                self.step_failed(id, step, e, None, None, o.progress)?;
            }
        }
        if self.sh.inner.opts.persist_every_step {
            self.save().await.map_err(|e| End::Failed(e, None))?;
        }
        Ok(())
    }

    /// Save the result, then follow `next:` (evaluated on the state after the save).
    /// `done` is the step's finished run.
    fn complete_step(&mut self, id: u32, step: &Step, done: Done<'_>, prog: Progress, ended: Event) -> Flow {
        let Done { result, meta, locals, case, hook_error } = done;
        let p = self.p();
        let writes: Vec<Write> = match (&step.save, &result) {
            (Some(f), Some(v)) => vec![Write { field: f.clone(), value: v.clone(), meta: meta.clone() }],
            _ => vec![],
        };
        let mut view = self.view(id).clone();
        let mut metas = self.metas(id).clone();
        let input = self.input_of(id);
        let input_meta = self.input_meta_of(id);
        let mv = (|| {
            for w in &writes {
                state::apply(&p, &mut view, w)?;
                state::apply_meta(&p, &mut metas, w);
            }
            let scope = ThreadScope {
                sh: &self.sh,
                input: &input,
                state: &view,
                masked: &prog.masked,
                runs: &self.cp.runs,
                steps: self.cp.steps_executed,
                locals,
                metas: &metas,
                input_meta: &input_meta,
                output: Some((result.as_ref().unwrap_or(&Value::Null), meta.clone().unwrap_or_else(Meta::certain))),
            };
            if let Some(mv) = case.and_then(|i| flow::case_move(step, i)) {
                return Ok(mv);
            }
            flow::next_move(&self.sh.inner.compiled, step, result.as_ref().unwrap_or(&Value::Null), &scope)
        })();
        match mv {
            Ok(mv) => {
                self.apply_writes(id, &writes).map_err(|e| End::Failed(e.in_step(&step.id), None))?;
                let passed = passes_on(&p, step, &input, result.as_ref());
                let keeps_input = passes_input(step);
                let t = self.thread_mut(id);
                if result.is_some() {
                    t.last = result;
                    t.last_meta = meta.clone();
                }
                t.input = Some(passed);
                if !keeps_input {
                    t.input_meta = meta;
                }
                t.progress = None;
                self.sh.emitter.emit(ended);
                // A message after the action was not delivered: the result stands, and
                // `on_error` decides where to go (`skip`: as decided, the message dropped).
                match (hook_error, &step.on_error) {
                    (Some(e), OnError::Fail) => {
                        let stopped_by = (e.kind == ErrorKind::Timeout).then(|| format!("timeout:{}", step.id));
                        self.fail_thread(id, e, stopped_by)
                    }
                    // The `on_error` step receives what this step received, as for any error.
                    (Some(e), OnError::Goto(s)) => {
                        let t = self.thread_mut(id);
                        t.input = Some(input);
                        t.input_meta = Some(input_meta);
                        self.take_on_error(id, step, s, e, &prog)
                    }
                    _ => self.go(id, &step.id, mv, prog.seq),
                }
            }
            Err(e) => {
                self.sh.emitter.emit(ended);
                self.step_failed(id, step, e.in_step(&step.id), None, None, prog)
            }
        }
    }

    /// A step error goes to `on_error`: `fail` fails the thread, `skip` gives a null
    /// result (nothing saved) and follows `next:`, a step name goes there.
    fn step_failed(
        &mut self,
        id: u32,
        step: &Step,
        e: RunError,
        stopped_by: Option<String>,
        case: Option<usize>,
        prog: Progress,
    ) -> Flow {
        let stopped_by = stopped_by.or_else(|| (e.kind == ErrorKind::Timeout).then(|| format!("timeout:{}", step.id)));
        self.thread_mut(id).progress = None;
        match &step.on_error {
            OnError::Fail => self.fail_thread(id, e, stopped_by),
            OnError::Skip => {
                if !matches!(step.action, Action::Route) {
                    let t = self.thread_mut(id);
                    t.last = Some(Value::Null);
                    t.last_meta = Some(Meta::empty());
                }
                // The case the step took for its null result (its `say:` told there).
                if let Some(mv) = case.and_then(|i| flow::case_move(step, i)) {
                    return self.go(id, &step.id, mv, prog.seq);
                }
                let locals = IndexMap::new();
                let input = self.input_of(id);
                let input_meta = self.input_meta_of(id);
                let mv = {
                    let scope = ThreadScope {
                        sh: &self.sh,
                        input: &input,
                        state: self.view(id),
                        masked: &prog.masked,
                        runs: &self.cp.runs,
                        steps: self.cp.steps_executed,
                        locals: &locals,
                        metas: self.metas(id),
                        input_meta: &input_meta,
                        output: Some((&Value::Null, Meta::empty())),
                    };
                    flow::next_move(&self.sh.inner.compiled, step, &Value::Null, &scope)
                };
                match mv {
                    Ok(mv) => self.go(id, &step.id, mv, prog.seq),
                    Err(e2) => self.fail_thread(id, e2.in_step(&step.id), None),
                }
            }
            OnError::Goto(s) => self.take_on_error(id, step, s, e, &prog),
        }
    }

    fn past_max_runs(&self, step: &Step) -> bool {
        let max = step.max_runs.unwrap_or(self.p().limits.max_runs);
        self.cp.runs.get(step.id.as_str()).copied().unwrap_or(0) >= max
    }

    /// `step` would run past its `max_runs`: go to its `on_max` instead, telling its
    /// messages as the next step starts (or as the run ends). A target that is past its
    /// own limit too takes its own `on_max`, and so on; a chain that comes back fails.
    fn take_on_max(&mut self, id: u32, step: &Step, prog: &Progress) -> Flow {
        let p = self.p();
        let join = self.thread(id).and_then(|t| t.branch.as_ref()).map(|b| b.join.clone());
        let mut at = step;
        let mut carry = vec![];
        let mut seen = vec![];
        loop {
            let limit = format!("max_runs:{}", at.id);
            *self.cp.on_max_taken.entry(at.id.to_string()).or_insert(0) += 1;
            match self.edge_says(id, at, &at.on_max_say, prog, "on_max") {
                Ok(c) => carry.extend(c),
                Err(e) => return self.fail_thread(id, e.in_step(&at.id), Some(limit)),
            }
            seen.push(at.id.clone());
            let Some(to) = at.on_max_step() else {
                if id != MAIN_THREAD {
                    // The end is no way out of a branch.
                    let max = at.max_runs.unwrap_or(p.limits.max_runs);
                    let e = RunError::new(ErrorKind::Limit, format!("step `{}` reached max_runs ({max})", at.id))
                        .in_step(&at.id);
                    return self.fail_thread(id, e, Some(limit));
                }
                // A loop that kept failing (`on_error` back round) fails at its limit
                // with its last error; any other loop ends the run here.
                if let Some(e) = self.thread_mut(id).failed.take() {
                    return self.fail_thread(id, e, Some(limit));
                }
                self.cp.ended_by = Some(limit);
                let t = self.thread_mut(id);
                t.at = None;
                t.status = ThreadStatus::Running;
                t.carry.extend(carry);
                return Ok(());
            };
            let Some(next) = p.steps.get(to) else {
                let e = RunError::new(ErrorKind::Internal, format!("unknown step `{to}`"));
                return self.fail_thread(id, e, None);
            };
            // A branch reaching its join delivers there; the join's own limit is its own.
            if join.as_ref() == Some(to) || !self.past_max_runs(next) {
                let t = self.thread_mut(id);
                t.at = Some(to.clone());
                t.status = ThreadStatus::Running;
                t.carry.extend(carry);
                return Ok(());
            }
            if seen.contains(to) {
                let e = RunError::new(ErrorKind::Limit, "`on_max` targets lead back to steps at their limit")
                    .in_step(&step.id);
                return self.fail_thread(id, e, Some(format!("max_runs:{}", step.id)));
            }
            at = next;
        }
    }

    /// A prompt step's model asked for tool calls past `max_tool_rounds`: take its
    /// `on_max_tool_rounds` edge. The step has no result; its target receives `work`
    /// (so does the edge's message), with the confidence of what the step received.
    /// To the end, the run completes (`stopped_by` `max_tool_rounds:<step>`).
    fn take_rounds_out(&mut self, id: u32, step: &Step, work: Value, prog: &Progress) -> Flow {
        let limit = format!("max_tool_rounds:{}", step.id);
        {
            let t = self.thread_mut(id);
            t.progress = None;
            t.input = Some(work);
        }
        let carry = match self.edge_says(id, step, &step.on_max_tool_rounds_say, prog, "on_max_tool_rounds") {
            Ok(c) => c,
            Err(e) => return self.fail_thread(id, e.in_step(&step.id), Some(limit)),
        };
        match step.on_max_tool_rounds_step() {
            Some(to) => {
                let t = self.thread_mut(id);
                t.at = Some(to.clone());
                t.status = ThreadStatus::Running;
                t.carry = carry;
                Ok(())
            }
            None if id == MAIN_THREAD => {
                self.cp.ended_by = Some(limit);
                let t = self.thread_mut(id);
                t.at = None;
                t.status = ThreadStatus::Running;
                t.carry = carry;
                Ok(())
            }
            None => {
                let e = RunError::new(ErrorKind::Internal, "a parallel branch cannot end the run").in_step(&step.id);
                self.fail_thread(id, e, Some(limit))
            }
        }
    }

    /// Take the `on_error` edge to step `to` after `e`: its `say:` is told as `to`
    /// starts. A message that cannot be rendered fails the thread with `e` itself, the
    /// message's own error noted in it.
    fn take_on_error(&mut self, id: u32, step: &Step, to: &StepId, e: RunError, prog: &Progress) -> Flow {
        let carry = match self.edge_says(id, step, &step.on_error_say, prog, "on_error") {
            Ok(c) => c,
            Err(e2) => {
                let mut e = e;
                e.message = format!("{} (and its `on_error` message could not be told: {})", e.message, e2.message);
                return self.fail_thread(id, e, None);
            }
        };
        let t = self.thread_mut(id);
        t.at = Some(to.clone());
        t.status = ThreadStatus::Running;
        t.carry = carry;
        t.failed = Some(e);
        Ok(())
    }

    /// Render an edge's `say:` from where the thread is (the failing step's input and
    /// the state before it), to be told as the thread's next step starts.
    /// `seg` is the key's segment for the edge (`<step>#<n>.<seg>.<person>`).
    fn edge_says(
        &self,
        id: u32,
        step: &Step,
        says: &[SayHook],
        prog: &Progress,
        seg: &str,
    ) -> Result<Vec<SayRequest>, RunError> {
        if says.is_empty() {
            return Ok(vec![]);
        }
        let locals = IndexMap::new();
        let input = self.input_of(id);
        let input_meta = self.input_meta_of(id);
        let scope = ThreadScope {
            sh: &self.sh,
            input: &input,
            state: self.view(id),
            masked: &prog.masked,
            runs: &self.cp.runs,
            steps: self.cp.steps_executed,
            locals: &locals,
            metas: self.metas(id),
            input_meta: &input_meta,
            output: None,
        };
        let mut runs = self.cp.runs.get(step.id.as_str()).copied().unwrap_or(1);
        if seg == "on_max" {
            // The run `on_max` stands in for: new each time it is taken.
            runs += self.cp.on_max_taken.get(step.id.as_str()).copied().unwrap_or(1);
        }
        let branch = self.thread(id).and_then(|t| t.branch.as_ref()).map(|_| id);
        let at = match branch {
            Some(b) => format!("{}#{runs}.{b}", step.id),
            None => format!("{}#{runs}", step.id),
        };
        let compiled = &self.sh.inner.compiled;
        says.iter()
            .map(|h| {
                let message = compiled.render(h.message.id, &scope).map_err(RunError::from)?;
                let metadata = match &h.metadata {
                    Some(m) => Some(crate::scope::eval_value(compiled, m, &scope).map_err(RunError::from)?),
                    None => None,
                };
                Ok(SayRequest {
                    key: format!("{at}.{seg}.{}", h.to),
                    run_id: self.sh.run_id,
                    step: step.id.clone(),
                    to: h.to.clone(),
                    message,
                    metadata,
                    hook: Hook::Edge,
                })
            })
            .collect()
    }

    fn go(&mut self, id: u32, from: &StepId, mv: Move, seq: u32) -> Flow {
        match mv {
            Move::Step(s) => {
                let t = self.thread_mut(id);
                t.at = Some(s);
                t.status = ThreadStatus::Running;
                Ok(())
            }
            Move::End if id == MAIN_THREAD => {
                let t = self.thread_mut(id);
                t.at = None;
                t.status = ThreadStatus::Running;
                Ok(())
            }
            Move::End => {
                let e = RunError::new(ErrorKind::Internal, "a parallel branch cannot end the run").in_step(from);
                self.fail_thread(id, e, None)
            }
            Move::Fork { branches, join, may_write, inputs } => {
                self.fork(id, from, branches, join, may_write, inputs, seq);
                Ok(())
            }
        }
    }

    /// `next: [a, b]`: one branch thread per target, each with a snapshot of the
    /// forking thread's view; the forking thread moves to the join.
    #[allow(clippy::too_many_arguments)]
    fn fork(
        &mut self,
        id: u32,
        from: &StepId,
        branches: Vec<StepId>,
        join: StepId,
        may_write: Vec<Vec<String>>,
        inputs: Option<Vec<(Value, Meta)>>,
        seq: u32,
    ) {
        let snapshot = self.view(id).clone();
        let snapshot_metas = self.metas(id).clone();
        let passed_meta = self.thread(id).and_then(|t| t.input_meta.clone());
        // Each branch receives what the forking step passed on; the join has no single
        // previous step, so it receives nothing (null).
        let passed = self.thread_mut(id).input.replace(Value::Null);
        let first = self.cp.threads.iter().map(|t| t.id).max().unwrap_or(0) + 1;
        for (index, start) in branches.into_iter().enumerate() {
            let next_id = first + index as u32;
            // `split:` gives each branch its own value; `next: [a, b]` the one passed on.
            let (input, input_meta) = match inputs.as_ref().and_then(|v| v.get(index)) {
                Some((v, m)) => (Some(v.clone()), Some(m.clone())),
                None => (passed.clone(), passed_meta.clone()),
            };
            self.cp.threads.push(Thread {
                id: next_id,
                input_meta,
                last_meta: None,
                status: ThreadStatus::Running,
                at: Some(start.clone()),
                last: None,
                input,
                branch: Some(Branch {
                    parent: id,
                    metas: snapshot_metas.clone(),
                    fork: from.clone(),
                    start,
                    group: seq,
                    index: index as u32,
                    join: join.clone(),
                    state: snapshot.clone(),
                    writes: vec![],
                    may_write: may_write.get(index).cloned().unwrap_or_default(),
                    detached: false,
                }),
                progress: None,
                error: None,
                stopped_by: None,
                carry: vec![],
                failed: None,
            });
        }
        let t = self.thread_mut(id);
        t.at = Some(join);
        t.status = ThreadStatus::Running;
    }

    /// A step asks to save before delivering a question.
    async fn on_msg(&mut self, msg: DriverMsg) {
        let DriverMsg::SaveBeforeAsk { ticket, thread, mut progress, log, delivering, reply } = msg;
        if self.executing.get(&thread).is_none_or(|(t, _)| *t != ticket) {
            let _ = reply.send(Err(RunError::new(ErrorKind::Cancelled, "cancelled")));
            return;
        }
        progress.waiting = log.waiting.iter().map(|r| r.key.clone()).collect();
        if !progress.waiting.contains(&delivering.key) {
            progress.waiting.push(delivering.key.clone());
        }
        self.thread_mut(thread).progress = Some(progress.to_value());
        self.cp.answers.extend(log.answers);
        self.cp.ask_deadlines.extend(log.deadlines);
        if let Some(d) = delivering.deadline_ms {
            self.cp.ask_deadlines.insert(delivering.key.clone(), d);
        }
        for r in log.waiting.into_iter().chain(std::iter::once(delivering)) {
            if !self.cp.pending.iter().any(|x| x.key == r.key) {
                self.cp.pending.push(r);
            }
        }
        let r = self.save().await;
        let _ = reply.send(r);
    }

    // ---------------------------------------------------------------------------------
    // Running, pausing, ending

    async fn drive(mut self) -> RunResult {
        self.sh.emitter.emit(Event::RunStarted { run_id: self.cp.run_id, agent: self.sh.inner.program.name.clone() });
        match self.run_loop().await {
            Exit::Pause => self.pause().await,
            Exit::End(e) => self.finish(e).await,
        }
    }

    async fn run_loop(&mut self) -> Exit {
        let limit = self.sh.inner.program.limits.timeout.duration();
        enum Ev {
            Task(Option<Result<StepOutcome, tokio::task::JoinError>>),
            Msg(DriverMsg),
            Cancel,
            Timeout,
        }
        loop {
            if self.sh.cancel.is_cancelled() {
                return Exit::End(End::Stopped("cancelled".into()));
            }
            if let Err(end) = self.schedule() {
                return Exit::End(end);
            }
            if self.executing.is_empty() {
                if self.cp.threads.iter().any(|t| t.status == ThreadStatus::Paused) {
                    return Exit::Pause;
                }
                return Exit::End(End::Failed(RunError::new(ErrorKind::Internal, "no thread can move"), None));
            }
            let sh = self.sh.clone();
            let ev = tokio::select! {
                r = self.tasks.join_next() => Ev::Task(r),
                Some(m) = self.rx.recv() => Ev::Msg(m),
                _ = sh.cancel.cancelled() => Ev::Cancel,
                _ = sh.clock.reached(limit) => Ev::Timeout,
            };
            match ev {
                Ev::Task(r) => {
                    if r.is_some() {
                        self.sh.clock.exec_end();
                    }
                    match r {
                        Some(Ok(o)) => {
                            if let Err(end) = self.on_outcome(o).await {
                                return Exit::End(end);
                            }
                        }
                        Some(Err(e)) if e.is_panic() => {
                            let e = RunError::new(ErrorKind::Internal, format!("a step panicked: {e}"));
                            return Exit::End(End::Failed(e, None));
                        }
                        _ => {}
                    }
                }
                Ev::Msg(m) => self.on_msg(m).await,
                Ev::Cancel => return Exit::End(End::Stopped("cancelled".into())),
                Ev::Timeout => {
                    let msg = format!("the run's working time passed its limit ({})", self.p().limits.timeout);
                    return Exit::End(self.on_limit("timeout", ErrorKind::Timeout, msg));
                }
            }
        }
    }

    async fn save(&mut self) -> Result<(), RunError> {
        self.cp.usage = self.sh.usage.lock().expect("usage").clone();
        self.cp.active_time_ms = self.sh.clock.elapsed().as_millis() as u64;
        self.cp.updated_at_ms = self.sh.now_ms();
        self.cp.version = self.saved.map(|v| v + 1).unwrap_or(1);
        self.sh.inner.store.save(&self.cp, self.saved).await.map_err(RunError::from)?;
        self.saved = Some(self.cp.version);
        Ok(())
    }

    fn meta(&self, stopped_by: Option<String>) -> RunMeta {
        RunMeta {
            steps: self.cp.steps_executed,
            runs: self.cp.runs.clone(),
            active_time_ms: self.cp.active_time_ms,
            usage: self.cp.usage.clone(),
            stopped_by,
        }
    }

    async fn pause(mut self) -> RunResult {
        self.cp.status = RunStatus::Paused;
        if let Err(e) = self.save().await {
            return self.finish(End::Failed(e, None)).await;
        }
        let result = RunResult {
            run_id: self.cp.run_id,
            output_meta: None,
            agent: self.sh.inner.program.name.clone(),
            status: RunStatus::Paused,
            output: None,
            partial: None,
            pending: self.cp.pending.clone(),
            error: None,
            meta: self.meta(None),
        };
        self.sh.emitter.emit(Event::RunEnded { result: result.clone() });
        result
    }

    /// Tell the messages the main thread still carries: an `on_max` or
    /// `on_max_tool_rounds` edge to the end.
    async fn tell_carried(&mut self) -> Result<(), RunError> {
        let carry = match self.cp.threads.iter_mut().find(|t| t.id == MAIN_THREAD) {
            Some(t) => std::mem::take(&mut t.carry),
            None => return Ok(()),
        };
        let p = self.p();
        for req in carry {
            let to = crate::ask::person(&p, &req.to);
            let mut cx = agenz_ports::Cx::new(self.sh.run_id, req.step.clone());
            let left = p.limits.step_timeout.duration();
            cx.cancel = self.sh.cancel.child_token();
            cx.deadline = Some(std::time::Instant::now() + left);
            cx.deadline_ms = Some(self.sh.now_ms() + left.as_millis() as u64);
            let span = tracing::info_span!("agenz.host", agenz.step = %req.step, callback = "say", to = %req.to);
            let told = tokio::time::timeout(left, self.sh.inner.host.tell_person(&to, &req, &cx).instrument(span));
            told.await.unwrap_or(Err(agenz_model::HostError::Timeout)).map_err(|e| {
                let mut err = RunError::from(e);
                if err.kind == ErrorKind::Host {
                    err.message = format!("telling `{}`: {}", req.to, err.message);
                }
                err.in_step(&req.step)
            })?;
            self.sh.emitter.emit(Event::Said {
                step: req.step,
                branch: None,
                to: req.to,
                message: req.message,
                metadata: req.metadata,
                hook: req.hook,
            });
        }
        Ok(())
    }

    async fn finish(mut self, end: End) -> RunResult {
        let end = match end {
            End::Completed => match self.tell_carried().await {
                Ok(()) => End::Completed,
                Err(e) => End::Failed(e, self.cp.ended_by.clone()),
            },
            other => other,
        };
        // Stop whatever still runs: detached branches, or everything on a limit.
        for (_, (_, tok)) in self.executing.drain(..) {
            tok.cancel();
        }
        let grace = self.sh.inner.opts.abandon_after;
        if matches!(end, End::Completed) {
            // Branches left behind (`wait: first`, a list): the run ends now; their
            // callbacks get the same grace to see the cancellation, in the background.
            let mut left = std::mem::take(&mut self.tasks);
            if !left.is_empty() {
                tokio::spawn(async move {
                    let _ = tokio::time::timeout(grace, async { while left.join_next().await.is_some() {} }).await;
                    left.abort_all();
                });
            }
        } else if !self.tasks.is_empty() {
            let _ = tokio::time::timeout(grace, async { while self.tasks.join_next().await.is_some() {} }).await;
        }
        self.tasks.abort_all();
        let last = self.thread(MAIN_THREAD).and_then(|t| t.last.clone());
        let last_meta = self.thread(MAIN_THREAD).and_then(|t| t.last_meta.clone()).unwrap_or_default();
        let (status, output, partial, error, stopped_by) = match end {
            End::Completed => {
                (RunStatus::Completed, Some(last.unwrap_or(Value::Null)), None, None, self.cp.ended_by.clone())
            }
            End::Failed(e, sb) => (RunStatus::Failed, None, None, Some(e), sb),
            End::Stopped(r) => (RunStatus::Stopped, None, last, None, Some(r)),
        };
        self.cp.status = status;
        self.cp.threads.clear();
        self.cp.pending.clear();
        self.cp.answers.clear();
        self.cp.ask_deadlines.clear();
        self.cp.usage = self.sh.usage.lock().expect("usage").clone();
        self.cp.active_time_ms = self.sh.clock.elapsed().as_millis() as u64;
        let output_meta = output.as_ref().map(|_| last_meta);
        let mut result = RunResult {
            run_id: self.cp.run_id,
            output_meta,
            agent: self.sh.inner.program.name.clone(),
            status,
            output,
            partial,
            pending: vec![],
            error,
            meta: self.meta(stopped_by),
        };
        self.cp.result = Some(result.clone());
        if let Err(e) = self.save().await {
            tracing::warn!(error = %e, "could not save the final checkpoint");
            if result.status == RunStatus::Completed {
                result.status = RunStatus::Failed;
                result.output = None;
                result.error = Some(e);
            }
        }
        self.sh.emitter.emit(Event::RunEnded { result: result.clone() });
        result
    }
}

enum Settled {
    Waiting,
    Failed(RunError, Option<String>),
    Done,
}

// -------------------------------------------------------------------------------------
// Entry points

pub(crate) async fn start(inner: Arc<Inner>, input: RunInput, opts: RunOptions) -> RunResult {
    let p = inner.program.clone();
    let now = inner.opts.clock.now_ms();
    let run_id = opts.run_id.unwrap_or_default();
    let text = Value::String(input.input.clone());
    let cp = Checkpoint {
        schema_version: CHECKPOINT_SCHEMA_VERSION,
        metas: IndexMap::new(),
        agent: AgentRef { name: p.name.clone(), version: p.version.clone(), digest: p.digest.clone() },
        run_id,
        version: 0,
        status: RunStatus::Running,
        input: input.input,
        context: input.context,
        state: IndexMap::new(),
        threads: vec![Thread {
            id: MAIN_THREAD,
            input_meta: None,
            last_meta: None,
            status: ThreadStatus::Running,
            at: p.steps.keys().next().cloned(),
            last: None,
            input: Some(text),
            branch: None,
            progress: None,
            error: None,
            stopped_by: None,
            carry: vec![],
            failed: None,
        }],
        runs: IndexMap::new(),
        on_max_taken: IndexMap::new(),
        ended_by: None,
        steps_executed: 0,
        active_time_ms: 0,
        started_at_ms: now,
        updated_at_ms: now,
        pending: vec![],
        answers: IndexMap::new(),
        usage: Default::default(),
        ask_deadlines: IndexMap::new(),
        result: None,
    };
    let span = tracing::info_span!("agenz.run", agenz.agent = %p.name, agenz.run_id = %run_id);
    Driver::new(inner, cp, &opts, None).drive().instrument(span).await
}

/// The pending request an answer's key names: the key itself, or a bare ask id that
/// names exactly one pending request.
fn resolve_key<'a>(pending: &'a [AskRequest], key: &str) -> Option<&'a AskRequest> {
    if let Some(r) = pending.iter().find(|r| r.key == key) {
        return Some(r);
    }
    let mut it = pending.iter().filter(|r| r.ask_id.as_str() == key);
    match (it.next(), it.next()) {
        (Some(r), None) => Some(r),
        _ => None,
    }
}

fn check_upgrade(p: &Program, cp: &Checkpoint) -> Result<(), String> {
    for (k, v) in &cp.state {
        let ft = state::field_type(p, k);
        if !p.state.contains_key(k) {
            return Err(format!("state field `{k}` no longer exists"));
        }
        p.types.conform(&ft.value_ty(), v.clone()).map_err(|e| format!("state field `{k}`: {e}"))?;
    }
    for t in &cp.threads {
        let mut steps: Vec<&StepId> = t.at.iter().collect();
        if let Some(b) = &t.branch {
            steps.extend([&b.fork, &b.start, &b.join]);
        }
        for s in steps {
            if !p.steps.contains_key(s) {
                return Err(format!("step `{s}` no longer exists"));
            }
        }
    }
    for r in &cp.pending {
        if !p.asks.contains_key(&r.ask_id) {
            return Err(format!("ask `{}` no longer exists", r.ask_id));
        }
    }
    Ok(())
}

/// Take a paused run for this worker before anything runs: a compare-and-set of the
/// checkpoint to `running`. A worker that loses the race gets `NotPaused`.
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
                _ => "taken by another worker".to_string(),
            };
            Err(EngineError::NotPaused { run_id: cp.run_id, status })
        }
        Err(e) => Err(e.into()),
    }
}

fn wait_expired(inner: &Inner, cp: &Checkpoint) -> bool {
    let now = inner.opts.clock.now_ms();
    now.saturating_sub(cp.started_at_ms) > inner.program.limits.wait_timeout.as_millis()
}

fn wait_timeout_end(inner: &Inner) -> End {
    let lim = &inner.program.limits;
    match lim.on_limit {
        OnLimit::Fail => End::Failed(
            RunError::new(
                ErrorKind::Timeout,
                format!("the run waited longer than its wait_timeout ({})", lim.wait_timeout),
            ),
            Some("wait_timeout".into()),
        ),
        OnLimit::Stop => End::Stopped("wait_timeout".into()),
    }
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
    // Check every answer before using any.
    let mut accepted: Vec<(String, Value)> = vec![];
    for (k, v) in answers {
        let Some(req) = resolve_key(&cp.pending, &k) else {
            let known: Vec<&str> = cp.pending.iter().map(|r| r.key.as_str()).collect();
            return Err(EngineError::InvalidAnswer {
                key: k,
                message: format!("not a pending ask (pending: {})", known.join(", ")),
            });
        };
        let Some(decl) = p.asks.get(&req.ask_id) else {
            return Err(EngineError::InvalidAnswer { key: k, message: "the ask no longer exists".into() });
        };
        let v = crate::ask::validate_answer(&p, decl, req, v)
            .map_err(|m| EngineError::InvalidAnswer { key: req.key.clone(), message: m })?;
        accepted.push((req.key.clone(), v));
    }
    claim(&inner, &mut cp).await?;
    let saved = Some(cp.version);
    let expired = wait_expired(&inner, &cp);
    let now = inner.opts.clock.now_ms();
    let answered: HashSet<String> = accepted.iter().map(|(k, _)| k.clone()).collect();
    for (k, v) in accepted {
        cp.pending.retain(|r| r.key != k);
        cp.answers.insert(k, v);
    }
    // Paused threads with an answer, or an ask past its deadline, run again.
    let deadlines = cp.ask_deadlines.clone();
    for t in cp.threads.iter_mut().filter(|t| t.status == ThreadStatus::Paused) {
        let keys = Driver::waiting_keys(t);
        if keys.iter().any(|k| answered.contains(k) || deadlines.get(k).is_some_and(|d| now >= *d)) {
            t.status = ThreadStatus::Running;
        }
    }
    let span = tracing::info_span!("agenz.run", agenz.agent = %p.name, agenz.run_id = %run_id, resumed = true);
    let d = Driver::new(inner.clone(), cp, &opts, saved);
    if expired {
        return Ok(d.finish(wait_timeout_end(&inner)).instrument(span).await);
    }
    Ok(d.drive().instrument(span).await)
}

pub(crate) async fn cancel_paused(inner: Arc<Inner>, run_id: RunId) -> Result<Option<RunResult>, EngineError> {
    let Some(mut cp) = inner.store.load(run_id).await? else { return Ok(None) };
    if cp.status.is_terminal() {
        return Ok(Some(result_of(&cp)));
    }
    if cp.status != RunStatus::Paused {
        return Err(EngineError::NotPaused { run_id, status: cp.status.as_str().to_string() });
    }
    claim(&inner, &mut cp).await?;
    let saved = Some(cp.version);
    let d = Driver::new(inner, cp, &RunOptions::default(), saved);
    Ok(Some(d.finish(End::Stopped("cancelled".into())).await))
}

pub(crate) async fn get(inner: Arc<Inner>, run_id: RunId) -> Result<Option<RunResult>, EngineError> {
    let Some(mut cp) = inner.store.load(run_id).await? else { return Ok(None) };
    if cp.status == RunStatus::Paused && wait_expired(&inner, &cp) {
        let stored = result_of(&cp);
        if claim(&inner, &mut cp).await.is_err() {
            return Ok(Some(stored));
        }
        let saved = Some(cp.version);
        let d = Driver::new(inner.clone(), cp, &RunOptions::default(), saved);
        return Ok(Some(d.finish(wait_timeout_end(&inner)).await));
    }
    Ok(Some(result_of(&cp)))
}

#[allow(dead_code)]
fn _assert_send() {
    fn is_send<T: Send>(_: T) {}
    let _ = |inner: Arc<Inner>, input: RunInput| is_send(start(inner, input, RunOptions::default()));
    let _ = Instant::now;
}

/// What a completed step passes on to the next one: a step that only decides (a
/// routing step, `classify`, `guard`) passes on what it received; an ask with
/// `allow_other` answered in the person's own words passes on the words as text; every
/// other step passes on its result.
/// Whether a step passes on what it received (and so its `_meta`): routing steps,
/// `classify` and `guard`.
fn passes_input(step: &Step) -> bool {
    match &step.action {
        Action::Route => true,
        Action::Ready(r) => matches!(r.kind.kind(), ReadyKind::Classify | ReadyKind::Guard),
        _ => false,
    }
}

fn passes_on(p: &Program, step: &Step, input: &Value, result: Option<&Value>) -> Value {
    match &step.action {
        Action::Route => input.clone(),
        Action::Ready(r) if matches!(r.kind.kind(), ReadyKind::Classify | ReadyKind::Guard) => input.clone(),
        Action::Ask(a) if p.asks.get(&a.ask).is_some_and(|d| d.allow_other) => match result {
            Some(Value::Object(m)) if m.len() == 1 && m.get("other").is_some_and(Value::is_string) => {
                m["other"].clone()
            }
            r => r.cloned().unwrap_or(Value::Null),
        },
        _ => result.cloned().unwrap_or(Value::Null),
    }
}

/// A step that finished: its result, its inline-ask answers, the case it took (if it
/// chose one), and a message after its action that could not be delivered.
pub(crate) struct Done<'a> {
    pub result: Option<Value>,
    /// The result's `_meta`.
    pub meta: Option<Meta>,
    pub locals: &'a IndexMap<String, Value>,
    pub case: Option<usize>,
    pub hook_error: Option<RunError>,
}
