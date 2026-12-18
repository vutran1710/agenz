//! `parallel` and `map`: branches as child tasks, snapshots, buffered writes, joins,
//! per-branch pause.

use std::sync::Arc;

use agenz_model::{
    AskRequest, BranchState, BranchStatus, ErrorKind, Event, ForkState, Frame, Join, OnError, OnLimit, RunError, Step,
    StepKind, Target, Value, Write,
};
use indexmap::IndexMap;
use serde_json::json;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::exec::{Hop, StepCtx};
use crate::run::{Asked, Exec, Gate, Prepared, Shared, bind_answers, call_humans, exec_timed, gate, prepare_asks};
use crate::scope::eval_value;
use crate::{ask_key, state};

pub(crate) enum Outcome {
    Done { value: Value, writes: Vec<Write> },
    Paused { fs: ForkState, pending: Vec<AskRequest> },
    Failed(RunError),
    Timeout,
    RunTimeout,
    Cancelled,
}

fn branch_start(t: &Target, fork_step: &agenz_model::StepId) -> (Option<agenz_model::StepId>, Vec<Frame>) {
    match t {
        Target::Step { step } => (Some(step.clone()), vec![]),
        Target::Call { target, then } => {
            (Some(target.clone()), vec![Frame { then: then.clone(), caller: fork_step.clone() }])
        }
        Target::End | Target::Return => (None, vec![]),
    }
}

fn new_branch(
    index: u32,
    at: Option<agenz_model::StepId>,
    stack: Vec<Frame>,
    locals: IndexMap<String, Value>,
) -> BranchState {
    BranchState {
        index,
        status: BranchStatus::Pending,
        at,
        stack,
        writes: vec![],
        locals,
        answers: IndexMap::new(),
        last_value: None,
        result: None,
        error: None,
    }
}

/// Create the fork state for a `parallel` or `map` step.
pub(crate) fn create(sh: &Arc<Shared>, step: &Step, ctx: &StepCtx, stack: Vec<Frame>) -> Result<ForkState, RunError> {
    let branches = match &step.kind {
        StepKind::Parallel(p) => p
            .branches
            .iter()
            .enumerate()
            .map(|(i, t)| {
                let (at, st) = branch_start(t, &step.id);
                new_branch(i as u32, at, st, IndexMap::new())
            })
            .collect(),
        StepKind::Map(m) => {
            let c = sh.inner.compiled.clone();
            let items = sh.with_scope(ctx, |s| eval_value(&c, &m.over, s)).map_err(RunError::from)?;
            let items = match items {
                Value::Array(a) => a,
                Value::Null => vec![],
                other => {
                    return Err(RunError::new(
                        ErrorKind::Eval,
                        format!("`over` must be a list, found {}", agenz_model::json::kind_name(&other)),
                    ));
                }
            };
            let (at, st) = branch_start(&m.body, &step.id);
            items
                .into_iter()
                .enumerate()
                .map(|(i, item)| {
                    let mut locals = ctx.locals.clone();
                    locals.insert(m.binding.clone(), item);
                    new_branch(i as u32, at.clone(), st.clone(), locals)
                })
                .collect()
        }
        _ => return Err(RunError::new(ErrorKind::Internal, "not a fork step")),
    };
    Ok(ForkState { step: step.id.clone(), stack, branches, elapsed_ms: 0 })
}

/// Run one branch until it finishes, fails, pauses or is cancelled.
async fn run_branch(
    sh: Arc<Shared>,
    snapshot: Arc<IndexMap<String, Value>>,
    mut b: BranchState,
    token: CancellationToken,
    group_deadline: Option<Instant>,
) -> (BranchState, Vec<AskRequest>) {
    let p = sh.inner.program.clone();
    let mut view: IndexMap<String, Value> = (*snapshot).clone();
    for w in &b.writes {
        let _ = state::apply(&p, &mut view, w);
    }
    let mut resumed = b.status == BranchStatus::Paused;
    b.status = BranchStatus::Running;
    let branch = Some(b.index);
    let fail = |mut b: BranchState, e: RunError| {
        b.status = BranchStatus::Failed;
        b.error = Some(e);
        (b, vec![])
    };
    loop {
        if token.is_cancelled() || sh.cancel.is_cancelled() {
            b.status = BranchStatus::Cancelled;
            return (b, vec![]);
        }
        let Some(at) = b.at.clone() else {
            b.status = BranchStatus::Succeeded;
            b.result = Some(b.last_value.clone().unwrap_or(Value::Null));
            return (b, vec![]);
        };
        let Some(step) = p.steps.get(&at) else {
            return fail(b, RunError::new(ErrorKind::Internal, format!("unknown step `{at}`")));
        };
        if !std::mem::take(&mut resumed) {
            match gate(&sh, step, p.limits.max_steps) {
                Gate::Run => {}
                Gate::Loop(OnLimit::Goto(s)) => {
                    b.at = Some(s);
                    continue;
                }
                Gate::Loop(_) => {
                    let e = RunError::new(ErrorKind::Limit, format!("step `{at}` reached its loop limit")).in_step(&at);
                    return fail(b, e);
                }
                Gate::MaxSteps => {
                    let e =
                        RunError::new(ErrorKind::Limit, format!("the run reached max_steps ({})", p.limits.max_steps));
                    return fail(b, e.in_step(&at));
                }
            }
        }
        let started = std::time::Instant::now();
        sh.emitter.emit(Event::StepStarted { step: at.clone(), branch });
        let caller = b.stack.last().map(|f| f.caller.to_string());

        // Ask phase.
        let prepared = {
            let ctx = StepCtx { state: &view, locals: &b.locals, caller: caller.clone() };
            prepare_asks(&sh, step, branch, &ctx, &mut b.answers)
        };
        match prepared {
            Err(e) => return fail(b, e),
            Ok(Prepared::TimedOut) => match ask_timed_out(step, &p, &at) {
                Ok(s) => {
                    b.at = Some(s);
                    continue;
                }
                Err(e) => return fail(b, e),
            },
            Ok(Prepared::Ready) => {}
            Ok(Prepared::Ask(reqs)) => match call_humans(&sh, step, branch, reqs, &mut b.answers).await {
                Err(e) => return fail(b, e),
                Ok(Asked::TimedOut) => match ask_timed_out(step, &p, &at) {
                    Ok(s) => {
                        b.at = Some(s);
                        continue;
                    }
                    Err(e) => return fail(b, e),
                },
                Ok(Asked::Deferred(deferred)) if !deferred.is_empty() => {
                    b.status = BranchStatus::Paused;
                    return (b, deferred);
                }
                Ok(Asked::Deferred(_)) => {}
            },
        }
        let locals = bind_answers(&sh, step, branch, &b.locals, &b.answers);
        let r = {
            let ctx = StepCtx { state: &view, locals: &locals, caller };
            exec_timed(&sh, step, &ctx, branch, group_deadline, &token).await
        };
        sh.emitter.emit(Event::StepEnded {
            step: at.clone(),
            branch,
            duration_ms: started.elapsed().as_millis() as u64,
        });
        for id in &step.asks {
            b.answers.shift_remove(&ask_key(id, branch));
        }
        match r {
            Exec::Done(done) => {
                for w in &done.writes {
                    if let Err(e) = state::apply(&p, &mut view, w) {
                        return fail(b, e.in_step(&at));
                    }
                    b.writes.push(w.clone());
                }
                b.last_value = Some(done.value.clone());
                match done.hop {
                    Hop::To(Target::Step { step: s }) => b.at = Some(s),
                    Hop::To(Target::Call { target, then }) => {
                        if b.stack.len() >= 16 {
                            return fail(b, RunError::new(ErrorKind::Limit, "call depth exceeds 16").in_step(&at));
                        }
                        b.stack.push(Frame { then, caller: at.clone() });
                        b.at = Some(target);
                    }
                    Hop::To(Target::Return) => match b.stack.pop() {
                        Some(Frame { then: Some(t), .. }) => b.at = Some(t),
                        _ => b.at = None,
                    },
                    Hop::Fallthrough => b.at = None,
                    Hop::To(Target::End) | Hop::Finish(_) => {
                        return fail(b, RunError::new(ErrorKind::Internal, "a branch reached `end`").in_step(&at));
                    }
                }
            }
            Exec::Failed(e) => return fail(b, e),
            Exec::StepTimeout => match step.on_timeout.clone().unwrap_or_else(|| p.limits.on_timeout.clone()) {
                OnLimit::Goto(s) if s != at => b.at = Some(s),
                _ => return fail(b, RunError::new(ErrorKind::Timeout, format!("step `{at}` timed out")).in_step(&at)),
            },
            // The fork owns the group and run deadlines: stop here and let it decide.
            Exec::RunTimeout | Exec::GroupTimeout | Exec::Cancelled => {
                b.status = BranchStatus::Cancelled;
                return (b, vec![]);
            }
        }
    }
}

fn err_value(e: &RunError) -> Value {
    json!({ "Err": { "kind": e.kind, "message": e.message, "step": e.step } })
}

/// Run (or continue) a fork until it joins, pauses, fails or times out.
pub(crate) async fn run(
    sh: &Arc<Shared>,
    step: &Step,
    mut fs: ForkState,
    snapshot: Arc<IndexMap<String, Value>>,
) -> Outcome {
    let p = sh.inner.program.clone();
    let (join, on_error, limit) = match &step.kind {
        StepKind::Parallel(x) => (x.join.clone(), x.on_error, None),
        StepKind::Map(m) => (Join::All, m.on_error, Some(m.max_concurrency as usize)),
        _ => return Outcome::Failed(RunError::new(ErrorKind::Internal, "not a fork step")),
    };
    let started = Instant::now();
    let group_deadline =
        step.timeout.map(|t| started + t.duration().saturating_sub(std::time::Duration::from_millis(fs.elapsed_ms)));
    let run_deadline = sh.run_deadline();
    let token = sh.cancel.child_token();
    let sem = limit.map(|n| Arc::new(Semaphore::new(n.max(1))));

    let mut set: JoinSet<(BranchState, Vec<AskRequest>)> = JoinSet::new();
    let mut pending: Vec<AskRequest> = vec![];
    for b in fs.branches.iter_mut() {
        if b.status.is_done() {
            continue;
        }
        let b2 = b.clone();
        b.status = BranchStatus::Running;
        let (sh2, snap, tok, sem) = (sh.clone(), snapshot.clone(), token.clone(), sem.clone());
        set.spawn(async move {
            let _permit = match &sem {
                Some(s) => Some(s.clone().acquire_owned().await),
                None => None,
            };
            run_branch(sh2, snap, b2, tok, group_deadline).await
        });
    }

    let wanted = match join {
        Join::All => fs.branches.len(),
        Join::First => 1,
        Join::AtLeast(n) => n as usize,
    };
    let succeeded = |fs: &ForkState| fs.branches.iter().filter(|b| b.status == BranchStatus::Succeeded).count();
    let mut first_error: Option<RunError> = None;
    let mut satisfied = join != Join::All && succeeded(&fs) >= wanted;
    let deadline = group_deadline.map_or(run_deadline, |g| g.min(run_deadline));
    let mut timed_out: Option<bool> = None;
    while !set.is_empty() {
        tokio::select! {
            r = set.join_next() => {
                let Some(r) = r else { break };
                let (b, asks) = match r {
                    Ok(x) => x,
                    Err(e) => {
                        first_error.get_or_insert(RunError::new(ErrorKind::Internal, format!("branch task failed: {e}")));
                        token.cancel();
                        continue;
                    }
                };
                let idx = b.index as usize;
                let failed = b.status == BranchStatus::Failed;
                if failed && first_error.is_none() && on_error == OnError::FailFast {
                    first_error = b.error.clone();
                    token.cancel();
                }
                pending.extend(asks);
                if let Some(slot) = fs.branches.get_mut(idx) {
                    *slot = b;
                }
                if !satisfied && join != Join::All && succeeded(&fs) >= wanted {
                    satisfied = true;
                    token.cancel();
                }
            }
            _ = tokio::time::sleep_until(deadline) => {
                timed_out = Some(group_deadline.is_some_and(|g| g <= run_deadline));
                token.cancel();
                // Drain the cancelled branches.
                while let Some(r) = set.join_next().await {
                    if let Ok((b, _)) = r {
                        let idx = b.index as usize;
                        if let Some(slot) = fs.branches.get_mut(idx) {
                            *slot = b;
                        }
                    }
                }
            }
            _ = sh.cancel.cancelled() => {
                token.cancel();
                while set.join_next().await.is_some() {}
                return Outcome::Cancelled;
            }
        }
    }
    // A branch can see the group or run deadline before this loop's timer fires;
    // it then stops as cancelled, and the deadline is still the fork's.
    if timed_out.is_none()
        && first_error.is_none()
        && !satisfied
        && Instant::now() >= deadline
        && fs.branches.iter().any(|b| b.status == BranchStatus::Cancelled)
    {
        timed_out = Some(group_deadline.is_some_and(|g| g <= run_deadline));
    }
    fs.elapsed_ms += started.elapsed().as_millis() as u64;
    if let Some(group) = timed_out {
        return if group { Outcome::Timeout } else { Outcome::RunTimeout };
    }
    if let Some(e) = first_error {
        return Outcome::Failed(e);
    }
    if !satisfied {
        let paused = fs.branches.iter().any(|b| b.status == BranchStatus::Paused);
        if paused {
            pending
                .retain(|r| fs.branches.iter().any(|b| Some(b.index) == r.branch && b.status == BranchStatus::Paused));
            // Source order of the asks, then branch index.
            pending.sort_by_key(|r| (p.asks.get_index_of(&r.ask_id).unwrap_or(usize::MAX), r.branch));
            return Outcome::Paused { fs, pending };
        }
        if join != Join::All {
            return Outcome::Failed(RunError::new(
                ErrorKind::Limit,
                format!("only {} of the {wanted} required branches succeeded", succeeded(&fs)),
            ));
        }
    }

    // Join: merge buffered writes in branch order, collect results.
    let mut writes: Vec<Write> = vec![];
    let mut writers: IndexMap<String, u32> = IndexMap::new();
    let mut results: Vec<Value> = vec![];
    for b in &fs.branches {
        match b.status {
            BranchStatus::Succeeded => {
                let mut fields: Vec<&str> = b.writes.iter().map(|w| w.field.as_str()).collect();
                fields.dedup();
                for f in fields {
                    *writers.entry(f.to_string()).or_default() += 1;
                }
                writes.extend(b.writes.iter().cloned());
                let v = b.result.clone().unwrap_or(Value::Null);
                results.push(if on_error == OnError::Collect { json!({ "Ok": v }) } else { v });
            }
            BranchStatus::Failed if on_error == OnError::Collect => {
                if let Some(e) = &b.error {
                    results.push(err_value(e));
                }
            }
            _ => {}
        }
    }
    for (f, n) in &writers {
        if *n > 1 && p.state.get(f).is_some_and(|ft| !ft.commutative()) {
            return Outcome::Failed(RunError::new(
                ErrorKind::State,
                format!("`${f}` was written by {n} branches but its reducer is not commutative"),
            ));
        }
    }
    let value = Value::Array(results);
    if let Some(o) = step.kind.output() {
        writes.push(Write::new(o.field.clone(), value.clone()));
    }
    Outcome::Done { value, writes }
}

/// Where a branch goes when an ask in `step` timed out without a default: the step's
/// (or the agent's) `on_timeout` target, else the branch fails.
fn ask_timed_out(
    step: &Step,
    p: &agenz_model::Program,
    at: &agenz_model::StepId,
) -> Result<agenz_model::StepId, RunError> {
    match step.on_timeout.clone().unwrap_or_else(|| p.limits.on_timeout.clone()) {
        OnLimit::Goto(s) if &s != at => Ok(s),
        _ => Err(RunError::new(ErrorKind::Timeout, "an ask timed out").in_step(at)),
    }
}
