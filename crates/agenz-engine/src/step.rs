//! One step's action on one thread, as a task: inline asks, checks, the action under
//! the step's timeout (asks' waiting time excluded), and asks to people.
//!
//! The task reads a snapshot of its thread and returns an outcome; the driver owns the
//! checkpoint and applies it (save, `next`, errors).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz_model::{
    AskDecl, AskKind, AskRequest, ChatRequest, ErrorKind, EvalError, Event, ExprRef, Hook, HostError, Message, Meta,
    Need, Part, PersonTool, Pick, PromptAction, RunAction, RunError, SayHook, SayRequest, Step, StepId, ToolAction,
    ToolDecl, ToolRunner, Ty, ValueExpr,
};
use agenz_ports::{Cx, HumanReply, StateView, TokenSink};
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use crate::MockReply;
use crate::ask::{self, RequestSite, confirmed, person_keys, validate_answer};
use crate::clock::{AskGuard, StepTimer};
use crate::llm;
use crate::scope::{ThreadScope, eval_value};
use crate::shared::{AskLog, CallProgress, DriverMsg, Progress, PromptProgress, Shared};

mod ready;

/// What a step task needs from its thread, as a snapshot.
pub(crate) struct StepJob {
    /// Identifies this execution to the driver.
    pub ticket: u64,
    pub thread: u32,
    /// The thread id, for branch threads (events and `Cx::branch`).
    pub branch: Option<u32>,
    pub step: StepId,
    /// What the step receives: `$input`.
    pub input: Value,
    /// `$input._meta`.
    pub input_meta: Meta,
    /// The thread's state.
    pub view: IndexMap<String, Value>,
    /// `_meta` of the state's fields.
    pub metas: IndexMap<String, Meta>,
    pub runs: IndexMap<String, u32>,
    pub steps: u32,
    /// Answers received (by `resume` or earlier in this step), by key.
    pub answers: IndexMap<String, Value>,
    /// Requests already delivered and waiting, by key: never delivered twice.
    pub pending: IndexMap<String, AskRequest>,
    pub deadlines: IndexMap<String, u64>,
    pub progress: Progress,
    /// Messages of the edge that led here, told before anything else.
    pub carry: Vec<SayRequest>,
    /// A branch this step waited on failed: the step fails with its error (and the
    /// limit behind it).
    pub wait_error: Option<(RunError, Option<String>)>,
    /// Fires when the thread or the run is cancelled.
    pub cancel: CancellationToken,
}

pub(crate) enum Outcome {
    /// `result` is `None` for steps without one (`route`); `returned` for `return`.
    /// `locals` are the inline-ask answers, for `match:`.
    Done {
        result: Option<Value>,
        locals: IndexMap<String, Value>,
        returned: bool,
        /// The `next:` case the step took, if it chose one.
        case: Option<usize>,
        /// A message after the action that was not delivered: `on_error` decides.
        hook_error: Option<RunError>,
        /// The result's `_meta` (`None` without a result).
        meta: Option<Meta>,
    },
    /// Waiting for a person.
    Paused,
    /// A prompt step's model asked for tool calls past `max_tool_rounds`, and the step
    /// has `on_max_tool_rounds:`: no result; `work` is what its target receives.
    RoundsOut {
        work: Value,
    },
    /// `stopped_by`: the limit behind the error, if any. `case`: with `on_error: skip`,
    /// the `next:` case the step took for its null result (its `say:` already told).
    Failed {
        error: RunError,
        stopped_by: Option<String>,
        case: Option<usize>,
    },
    Cancelled,
}

pub(crate) struct StepOutcome {
    pub ticket: u64,
    pub thread: u32,
    pub step: StepId,
    pub started: Instant,
    pub outcome: Outcome,
    pub log: AskLog,
    pub progress: Progress,
}

// One per step run, moved straight into an `Outcome`: boxing would only add an allocation.
#[allow(clippy::large_enum_variant)]
enum Body {
    Done {
        result: Option<Value>,
        locals: IndexMap<String, Value>,
        returned: bool,
        /// The `next:` case taken, when the step chose it (to send its `say:`).
        case: Option<usize>,
        /// A `say:` or case `say:` that could not be delivered after the action ran.
        hook_error: Option<RunError>,
        meta: Option<Meta>,
    },
    Paused,
    RoundsOut {
        work: Value,
    },
}

struct StepRun {
    sh: Arc<Shared>,
    job: StepJob,
    step: Step,
    timer: StepTimer,
    limit: Duration,
    log: Mutex<AskLog>,
    progress: Mutex<Progress>,
    /// The token every callback of this step gets.
    cx_cancel: CancellationToken,
    /// The action's result, once it ran: kept if the step's time runs out while its
    /// messages after the action are being delivered.
    acted: Mutex<Option<Acted>>,
    /// The step's own rating of its result, when it has one (a model's, a tool's
    /// `_meta`, a person's answer).
    own: Mutex<Option<Meta>>,
}

/// An action that ran: its result, the inline answers, whether it was `return`, and
/// the result's `_meta`.
type Acted = (Option<Value>, IndexMap<String, Value>, bool, Option<Meta>);

/// How a prompt step's model conversation ended.
enum Prompted {
    Answer(Value),
    /// A confirmation or an ask waits.
    Waiting,
    /// Past `max_tool_rounds`, with `on_max_tool_rounds:`: the step's work so far.
    OutOfRounds(Value),
}

/// A prompt step's work so far, as its `on_max_tool_rounds:` target receives it:
/// `{ input, calls: [{ tool, with, result }] }`, each call of the finished rounds in
/// order with the result the model saw. A round's results answer only that round's
/// calls: providers may give every round the same call ids.
fn tool_work(input: &Value, messages: &[agenz_model::Message]) -> Value {
    let mut calls: Vec<Value> = vec![];
    let mut round: Vec<(String, String, Value)> = vec![];
    let mut flush = |round: &mut Vec<(String, String, Value)>, results: &IndexMap<String, Value>| {
        for (id, tool, with) in round.drain(..) {
            let result = results.get(&id).cloned().unwrap_or(Value::Null);
            calls.push(json!({ "tool": tool, "with": with, "result": result }));
        }
    };
    for m in messages {
        let asked = m.tool_calls();
        if !asked.is_empty() {
            flush(&mut round, &IndexMap::new());
            round =
                asked.into_iter().map(|(id, name, args)| (id.to_string(), name.to_string(), args.clone())).collect();
            continue;
        }
        let results: IndexMap<String, Value> = m
            .parts
            .iter()
            .filter_map(|p| match p {
                Part::ToolResult { call_id, content, .. } => Some((call_id.clone(), content.clone())),
                _ => None,
            })
            .collect();
        if !results.is_empty() {
            flush(&mut round, &results);
        }
    }
    flush(&mut round, &IndexMap::new());
    json!({ "input": input, "calls": calls })
}

/// Run one step and report what happened.
pub(crate) async fn run_step(sh: Arc<Shared>, mut job: StepJob) -> StepOutcome {
    let started = Instant::now();
    let program = sh.inner.program.clone();
    let id = job.step.clone();
    let base = |outcome: Outcome, job: &StepJob| StepOutcome {
        ticket: job.ticket,
        thread: job.thread,
        step: id.clone(),
        started,
        outcome,
        log: AskLog::default(),
        progress: job.progress.clone(),
    };
    let Some(step) = program.steps.get(&id).cloned() else {
        let e = RunError::new(ErrorKind::Internal, format!("unknown step `{id}`"));
        return base(Outcome::Failed { error: e, stopped_by: None, case: None }, &job);
    };
    if let Some((e, stopped_by)) = job.wait_error.take() {
        return base(Outcome::Failed { error: e, stopped_by, case: None }, &job);
    }
    let limit = step.timeout.unwrap_or(program.limits.step_timeout).duration();
    let grace = sh.inner.opts.abandon_after;
    let progress = job.progress.clone();
    let cx_cancel = job.cancel.child_token();
    let run = StepRun {
        sh: sh.clone(),
        job,
        step,
        timer: StepTimer::new(),
        limit,
        log: Mutex::default(),
        progress: Mutex::new(progress),
        cx_cancel,
        acted: Mutex::default(),
        own: Mutex::default(),
    };
    enum Stop {
        Timeout,
        Cancelled,
    }
    let span =
        tracing::info_span!("agenz.step", agenz.step = %id, agenz.run_id = %sh.run_id, kind = run.step.kind_name());
    let res = async {
        let fut = run.body();
        let mut fut = std::pin::pin!(fut);
        tokio::select! {
            biased;
            r = &mut fut => Ok(r),
            _ = run.timer.reached(limit) => {
                run.cx_cancel.cancel();
                let _ = tokio::time::timeout(grace, &mut fut).await;
                Err(Stop::Timeout)
            }
            _ = run.job.cancel.cancelled() => {
                let _ = tokio::time::timeout(grace, &mut fut).await;
                Err(Stop::Cancelled)
            }
        }
    }
    .instrument(span)
    .await;
    let cancelled = run.job.cancel.is_cancelled();
    let timed_out = || {
        RunError::new(ErrorKind::Timeout, format!("step `{id}` timed out after {}", agenz_model::Dur::from(limit)))
            .in_step(&id)
    };
    let acted = run.acted.lock().unwrap_or_else(|p| p.into_inner()).take();
    let outcome = match res {
        Ok(Ok(Body::Done { result, locals, returned, case, hook_error, meta })) => {
            Outcome::Done { result, locals, returned, case, hook_error: hook_error.map(|e| e.in_step(&id)), meta }
        }
        Ok(Ok(Body::Paused)) => Outcome::Paused,
        Ok(Ok(Body::RoundsOut { work })) => Outcome::RoundsOut { work },
        Ok(Err(e)) if e.kind == ErrorKind::Cancelled && cancelled => Outcome::Cancelled,
        Ok(Err(e)) => Outcome::Failed { error: e.in_step(&id), stopped_by: None, case: None },
        // The action ran and its time ran out while its messages were being told: the
        // result stands, and the timeout is a message not delivered (`on_error` decides).
        Err(Stop::Timeout) => match acted {
            Some((result, locals, returned, meta)) => {
                Outcome::Done { result, locals, returned, case: None, hook_error: Some(timed_out()), meta }
            }
            None => Outcome::Failed { error: timed_out(), stopped_by: Some(format!("timeout:{id}")), case: None },
        },
        Err(Stop::Cancelled) => Outcome::Cancelled,
    };
    // `on_error: skip`: the step goes on as if it gave null, so it takes a `next:` case
    // like any step, and tells that case's `say:` (not delivered: dropped, as skip says).
    let outcome = match outcome {
        Outcome::Failed { error, stopped_by, .. } if matches!(run.step.on_error, agenz_model::OnError::Skip) => {
            let case = run.skip_case().await;
            Outcome::Failed { error, stopped_by, case }
        }
        o => o,
    };
    let log = run.log.into_inner().unwrap_or_else(|p| p.into_inner());
    let mut progress = run.progress.into_inner().unwrap_or_else(|p| p.into_inner());
    progress.waiting = log.waiting.iter().map(|r| r.key.clone()).collect();
    StepOutcome { ticket: run.job.ticket, thread: run.job.thread, step: id, started, outcome, log, progress }
}

fn check_exprs(step: &Step) -> Vec<&ExprRef> {
    let mut out = vec![];
    for c in &step.checks {
        out.push(&c.value);
        out.extend(c.cond.iter());
    }
    out
}

fn value_exprs(step: &Step) -> Vec<&ExprRef> {
    use agenz_model::{Action, MatchOn};
    let mut vals: Vec<&ValueExpr> = vec![];
    match &step.action {
        Action::Tool(t) => vals.extend(t.with.iter()),
        Action::Run(r) => vals.extend(r.with.iter()),
        Action::Ready(r) => {
            vals.push(&r.from);
            if let agenz_model::Ready::Reply { using } = &r.kind {
                vals.extend(using.iter());
            }
        }
        Action::Return { value } => vals.push(value),
        Action::Prompt(_) | Action::Ask(_) | Action::Route => {}
    }
    match &step.match_on {
        Some(MatchOn::One(v)) => vals.push(v),
        Some(MatchOn::Tuple(vs)) => vals.extend(vs.iter()),
        None => {}
    }
    vals.into_iter().flat_map(|v| v.exprs()).collect()
}

/// The result of an ask: the answer, or with `need: all` a record keyed by person.
fn ask_result(decl: &AskDecl, got: Vec<(String, Value)>) -> Value {
    match decl.need {
        Need::All => Value::Object(got.into_iter().collect()),
        Need::Any => got.into_iter().next().map(|(_, v)| v).unwrap_or(Value::Null),
    }
}

/// Who declined a confirmation, if anyone did.
fn declined(got: &[(String, Value)]) -> Option<String> {
    got.iter().find(|(_, v)| !confirmed(v)).map(|(p, _)| p.clone())
}

fn input_locals(input: &Value) -> IndexMap<String, Value> {
    match input {
        Value::Object(o) => o.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        _ => IndexMap::new(),
    }
}

enum Turn {
    Final(Value),
    Calls(Message),
}

impl StepRun {
    fn p(&self) -> &agenz_model::Program {
        &self.sh.inner.program
    }

    fn scope<'a>(&'a self, locals: &'a IndexMap<String, Value>) -> ThreadScope<'a> {
        ThreadScope {
            sh: &self.sh,
            input: &self.job.input,
            state: &self.job.view,
            masked: &self.job.progress.masked,
            runs: &self.job.runs,
            steps: self.job.steps,
            locals,
            metas: &self.job.metas,
            input_meta: &self.job.input_meta,
            output: None,
        }
    }

    /// Set the step's own rating of its result.
    fn rate(&self, m: Meta) {
        *self.own.lock().unwrap_or_else(|p| p.into_inner()) = Some(m);
    }

    /// Lower the step's own rating to `c` (a step that asks the model several times is
    /// as sure as its least sure answer).
    fn rate_min(&self, c: f64) {
        let mut own = self.own.lock().unwrap_or_else(|p| p.into_inner());
        let c = own.as_ref().map_or(c, |m| m.confidence.min(c));
        *own = Some(Meta::with_confidence(c));
    }

    /// A token sink for a free-text reply: the closing rating line never shows.
    fn rated_sink(&self, filter: &Arc<Mutex<crate::rating::TrailerFilter>>) -> Option<TokenSink> {
        let base = self.token_sink()?;
        let filter = filter.clone();
        Some(Arc::new(move |t: &str| {
            let out = filter.lock().unwrap_or_else(|p| p.into_inner()).push(t);
            if !out.is_empty() {
                base(&out);
            }
        }))
    }

    /// The reply is in: show what the filter still held, unless it was the rating.
    fn flush_rated(&self, filter: &Arc<Mutex<crate::rating::TrailerFilter>>, full: &str) {
        let Some(sink) = self.token_sink() else { return };
        let f = std::mem::take(&mut *filter.lock().unwrap_or_else(|p| p.into_inner()));
        let rest = f.finish(full);
        if !rest.is_empty() {
            sink(&rest);
        }
    }

    /// A live final reply: the answer, checked, and the model's rating of it.
    fn rated_final(&self, returns: Option<&Ty>, text: &str) -> Result<(Value, f64), RunError> {
        match returns {
            Some(_) => {
                let (answer, c) = crate::rating::unwrap_rated(text)
                    .map_err(|e| RunError::new(e.kind, format!("the model's reply: {}", e.message)))?;
                Ok((self.final_value(returns, answer, "the model's reply")?, c))
            }
            None => {
                let (t, c) = crate::rating::split_rating(text);
                Ok((self.final_value(None, Value::String(t), "the model's reply")?, c.unwrap_or(0.5)))
            }
        }
    }

    /// The result's `_meta`: the step's own rating combined, as `meta.confidence` says,
    /// with the confidence of each value it read that holds something now; then the
    /// extra fields of its own rating and of `meta:`.
    fn result_meta(&self, result: &Value, locals: &IndexMap<String, Value>) -> Result<Meta, RunError> {
        let mut own = self.own.lock().unwrap_or_else(|p| p.into_inner()).clone();
        if let Some(c) = self.progress().ceiling {
            let m = own.get_or_insert_with(Meta::certain);
            m.confidence = m.confidence.min(c);
        }
        let scope = self.scope(locals);
        let reads: Vec<f64> =
            self.step.rated_reads.iter().filter(|r| scope.present(r)).map(|r| scope.meta_of(r).confidence).collect();
        let spec = &self.step.meta;
        let own_c = own.as_ref().map(|m| m.confidence);
        let base = crate::meta::combine(&spec.confidence, own_c, &reads);
        let mut meta = Meta { confidence: base, extra: own.map(|m| m.extra).unwrap_or_default() };
        if spec.is_default() {
            return Ok(meta);
        }
        // `meta:` may read the step's own result; its `_meta` there is the step's own
        // rating, before combining (1 when it has none).
        let mut view = self.view_with(Some(result));
        view.insert(self.step.id.to_string(), result.clone());
        let own_meta = Meta { confidence: own_c.unwrap_or(1.0), extra: meta.extra.clone() };
        let mut metas = self.job.metas.clone();
        for k in [Some(self.step.id.to_string()), self.step.save.clone()].into_iter().flatten() {
            metas.insert(k, own_meta.clone());
        }
        let scope =
            ThreadScope { state: &view, metas: &metas, output: Some((result, own_meta.clone())), ..self.scope(locals) };
        if let agenz_model::Combine::Expr(e) = &spec.confidence {
            let v = self.sh.inner.compiled.eval(*e, &scope).map_err(RunError::from)?;
            meta.confidence = crate::meta::checked(&v)?;
        }
        for (k, ve) in &spec.extra {
            let v = eval_value(&self.sh.inner.compiled, ve, &scope).map_err(RunError::from)?;
            meta.extra.insert(k.clone(), v);
        }
        Ok(meta)
    }

    fn eval(&self, v: &ValueExpr, locals: &IndexMap<String, Value>) -> Result<Value, RunError> {
        eval_value(&self.sh.inner.compiled, v, &self.scope(locals)).map_err(RunError::from)
    }

    fn left(&self) -> Duration {
        self.limit.saturating_sub(self.timer.elapsed())
    }

    fn cx(&self) -> Cx {
        let mut cx = Cx::new(self.sh.run_id, self.step.id.clone());
        cx.branch = self.job.branch;
        cx.cancel = self.cx_cancel.clone();
        let left = self.left();
        cx.deadline = Some(std::time::Instant::now() + left);
        cx.deadline_ms = Some(self.sh.now_ms() + left.as_millis() as u64);
        cx
    }

    fn token_sink(&self) -> Option<TokenSink> {
        if !self.sh.emitter.wants_tokens() {
            return None;
        }
        let sh = self.sh.clone();
        let step = self.step.id.clone();
        let branch = self.job.branch;
        Some(Arc::new(move |t: &str| {
            sh.emitter.emit(Event::Token { step: step.clone(), branch, text: t.to_string() });
        }))
    }

    fn log(&self) -> std::sync::MutexGuard<'_, AskLog> {
        self.log.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn progress(&self) -> std::sync::MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(|p| p.into_inner())
    }

    async fn body(&self) -> Result<Body, RunError> {
        use agenz_model::Action;
        let mut locals = IndexMap::new();
        for req in &self.job.carry {
            if !self.progress().said.contains(&req.key) {
                self.tell(req.clone()).await?;
                self.progress().said.push(req.key.clone());
            }
        }
        if !self.resolve_inline(&check_exprs(&self.step), &mut locals).await? {
            return Ok(Body::Paused);
        }
        self.checks(&locals)?;
        let step = self.step.clone();
        self.hooks(&step.say_before, Hook::Before, &locals, None).await?;
        if !self.resolve_inline(&value_exprs(&self.step), &mut locals).await? {
            return Ok(Body::Paused);
        }
        let (result, returned) = match &step.action {
            Action::Prompt(pa) => match self.prompt(pa, &locals).await? {
                Prompted::Answer(v) => (Some(v), false),
                Prompted::Waiting => return Ok(Body::Paused),
                Prompted::OutOfRounds(work) => return Ok(Body::RoundsOut { work }),
            },
            Action::Tool(ta) => match self.tool(ta, &locals).await? {
                Some(v) => (Some(v), false),
                None => return Ok(Body::Paused),
            },
            Action::Ready(ra) => match self.ready(ra, &locals).await? {
                Some(v) => (Some(v), false),
                None => return Ok(Body::Paused),
            },
            Action::Ask(aa) => {
                let decl = self.decl(&aa.ask)?;
                match self.ask(decl, aa.ask.as_str(), AskKind::Ask, &locals).await? {
                    Some(got) => (Some(ask_result(decl, got)), false),
                    None => return Ok(Body::Paused),
                }
            }
            Action::Run(ra) => (Some(self.run_handler(ra, &locals).await?), false),
            Action::Return { value } => (Some(self.eval(value, &locals)?), true),
            Action::Route => (None, false),
        };
        let mut result = result;
        if matches!(step.action, Action::Tool(_) | Action::Run(_))
            && let Some(v) = result.as_mut()
        {
            let what = match &step.action {
                Action::Tool(ta) => format!("tool `{}`", ta.tool),
                Action::Run(ra) => format!("handler `{}`", ra.handler),
                _ => unreachable!(),
            };
            match agenz_model::lift_meta(v) {
                Ok(Some(m)) => self.rate(m),
                Ok(None) => {}
                Err(e) => return Err(RunError::new(ErrorKind::Host, format!("{what} returned a bad `_meta`: {e}"))),
            }
        }
        if matches!(step.action, Action::Ask(_)) && self.own.lock().unwrap_or_else(|p| p.into_inner()).is_none() {
            self.rate(Meta::certain());
        }
        let meta = match &result {
            Some(v) => Some(self.result_meta(v, &locals)?),
            None => None,
        };
        *self.acted.lock().unwrap_or_else(|p| p.into_inner()) =
            Some((result.clone(), locals.clone(), returned, meta.clone()));
        // After the action: the step's `say:`, then the `say:` of the case it takes.
        // A delivery error no longer undoes the action: the driver applies `on_error`.
        let mut case = None;
        let mut hook_error = None;
        if let Err(e) = self.hooks(&step.say, Hook::After, &locals, result.as_ref()).await {
            hook_error = Some(e);
        }
        if let agenz_model::Next::Cases { cases } = &step.next
            && cases.iter().any(|c| !c.say.is_empty())
            && !returned
        {
            let view = self.view_with(result.as_ref());
            let metas = self.metas_after();
            let value = result.clone().unwrap_or(Value::Null);
            let scope = ThreadScope {
                state: &view,
                metas: &metas,
                output: Some((&value, self.own_meta())),
                ..self.scope(&locals)
            };
            if let Ok(i) = crate::flow::next_case(&self.sh.inner.compiled, &step, &value, &scope) {
                case = Some(i);
                if hook_error.is_none()
                    && let Err(e) = self.hooks(&cases[i].say, Hook::Edge, &locals, result.as_ref()).await
                {
                    hook_error = Some(e);
                }
            }
        }
        Ok(Body::Done { result, locals, returned, case, hook_error, meta })
    }

    /// The `next:` case a step skipped with `on_error: skip` takes for its null result,
    /// with that case's `say:` told (bounded by the grace period; not delivered: dropped).
    async fn skip_case(&self) -> Option<usize> {
        let agenz_model::Next::Cases { cases } = &self.step.next else { return None };
        let locals = IndexMap::new();
        let i = {
            let scope = ThreadScope {
                state: &self.job.view,
                output: Some((&Value::Null, Meta::empty())),
                ..self.scope(&locals)
            };
            crate::flow::next_case(&self.sh.inner.compiled, &self.step, &Value::Null, &scope).ok()?
        };
        if !cases[i].say.is_empty() {
            let grace = self.sh.inner.opts.abandon_after;
            let _ = tokio::time::timeout(grace, self.hooks(&cases[i].say, Hook::Edge, &locals, None)).await;
        }
        Some(i)
    }

    /// The state as the step's own `say:` and its edges see it: with its result saved.
    /// The state's `_meta` once this step's result is saved with its `_meta`, for what
    /// runs after the action (its `say:`, the case it takes).
    /// The `_meta` of the step's result, once the action is done (`$output._meta`).
    fn own_meta(&self) -> Meta {
        let acted = self.acted.lock().unwrap_or_else(|p| p.into_inner());
        acted.as_ref().and_then(|a| a.3.clone()).unwrap_or_else(Meta::certain)
    }

    fn metas_after(&self) -> IndexMap<String, Meta> {
        let mut metas = self.job.metas.clone();
        let acted = self.acted.lock().unwrap_or_else(|p| p.into_inner());
        if let (Some((Some(v), _, _, Some(m))), Some(f)) = (acted.as_ref(), &self.step.save) {
            let w = agenz_model::Write { field: f.clone(), value: v.clone(), meta: Some(m.clone()) };
            crate::state::apply_meta(self.p(), &mut metas, &w);
        }
        metas
    }

    fn view_with(&self, result: Option<&Value>) -> IndexMap<String, Value> {
        let mut view = self.job.view.clone();
        if let (Some(f), Some(v)) = (&self.step.save, result) {
            // A reducer that refuses it fails later, in the driver, with its own error.
            let _ = crate::state::apply(self.p(), &mut view, &agenz_model::Write::new(f.clone(), v.clone()));
        }
        view
    }

    /// Send `says` in order: render each message (with the step's result visible when
    /// given), hand it to the person's channel, then emit `said`. A message this step
    /// run already delivered (before a pause) is not sent again.
    async fn hooks(
        &self,
        says: &[SayHook],
        hook: Hook,
        locals: &IndexMap<String, Value>,
        result: Option<&Value>,
    ) -> Result<(), RunError> {
        if says.is_empty() {
            return Ok(());
        }
        let view = if hook == Hook::Before { self.job.view.clone() } else { self.view_with(result) };
        let metas = if hook == Hook::Before { self.job.metas.clone() } else { self.metas_after() };
        let output = if hook == Hook::Before { None } else { Some((result.unwrap_or(&Value::Null), self.own_meta())) };
        let scope = ThreadScope { state: &view, metas: &metas, output, ..self.scope(locals) };
        let runs = self.job.runs.get(self.step.id.as_str()).copied().unwrap_or(1);
        let at = match self.job.branch {
            Some(b) => format!("{}#{runs}.{b}", self.step.id),
            None => format!("{}#{runs}", self.step.id),
        };
        for h in says {
            let key = format!("{at}.{}.{}", hook.as_str(), h.to);
            if self.progress().said.contains(&key) {
                continue;
            }
            let message = self.sh.inner.compiled.render(h.message.id, &scope).map_err(RunError::from)?;
            let metadata = match &h.metadata {
                Some(m) => Some(eval_value(&self.sh.inner.compiled, m, &scope).map_err(RunError::from)?),
                None => None,
            };
            self.tell(SayRequest {
                key: key.clone(),
                run_id: self.sh.run_id,
                step: self.step.id.clone(),
                to: h.to.clone(),
                message,
                metadata,
                hook,
            })
            .await?;
            self.progress().said.push(key);
        }
        Ok(())
    }

    /// Hand one message to its person's channel; `said` once it is delivered.
    async fn tell(&self, req: SayRequest) -> Result<(), RunError> {
        let to = ask::person(self.p(), &req.to);
        let cx = self.cx();
        let span = tracing::info_span!("agenz.host", agenz.step = %self.step.id, callback = "say", to = %req.to);
        self.sh.inner.host.tell_person(&to, &req, &cx).instrument(span).await.map_err(|e| {
            let mut err = RunError::from(e);
            if err.kind == ErrorKind::Host {
                err.message = format!("telling `{}`: {}", req.to, err.message);
            }
            err
        })?;
        self.sh.emitter.emit(Event::Said {
            step: req.step.clone(),
            branch: self.job.branch,
            to: req.to,
            message: req.message,
            metadata: req.metadata,
            hook: req.hook,
        });
        Ok(())
    }

    fn decl(&self, id: &agenz_model::AskId) -> Result<&AskDecl, RunError> {
        self.p().asks.get(id).ok_or_else(|| RunError::new(ErrorKind::Internal, format!("unknown ask `{id}`")))
    }

    /// Ask the inline `ask.<person>(...)` calls in these expressions that have no
    /// answer yet, binding each answer to its placeholder. Every one is asked before
    /// the step pauses. Returns `false` when some person has not answered.
    async fn resolve_inline(&self, exprs: &[&ExprRef], locals: &mut IndexMap<String, Value>) -> Result<bool, RunError> {
        let mut ready = true;
        for e in exprs {
            for (ph, id) in &e.asks {
                if locals.contains_key(ph) {
                    continue;
                }
                let decl = self.decl(id)?;
                match self.ask(decl, id.as_str(), AskKind::Ask, locals).await? {
                    Some(got) => {
                        locals.insert(ph.clone(), ask_result(decl, got));
                    }
                    None => ready = false,
                }
            }
        }
        Ok(ready)
    }

    /// `check:` rules, in order: the value has the type and `cond` (with `$_`) holds.
    fn checks(&self, locals: &IndexMap<String, Value>) -> Result<(), RunError> {
        let c = &self.sh.inner.compiled;
        for chk in &self.step.checks {
            let fail = |m: String| {
                RunError::new(ErrorKind::Check, format!("check `{}: {}` failed: {m}", chk.value.src, chk.rule))
            };
            let v = match c.eval(chk.value.id, &self.scope(locals)) {
                Ok(v) => v,
                Err(EvalError::Missing(_)) => Value::Null,
                Err(e) => return Err(fail(e.to_string())),
            };
            let v = self.p().types.conform(&chk.ty, v).map_err(|e| fail(e.to_string()))?;
            if let Some(cond) = &chk.cond {
                let mut l = locals.clone();
                l.insert("_".into(), v.clone());
                match c.eval(cond.id, &self.scope(&l)) {
                    Ok(Value::Bool(true)) => {}
                    Ok(_) => return Err(fail(format!("{} does not satisfy it", agenz_model::json::compact(&v)))),
                    Err(e) => return Err(fail(e.to_string())),
                }
            }
        }
        Ok(())
    }

    // ---------------------------------------------------------------------------------
    // Asks

    fn known_answer(&self, key: &str) -> Option<Value> {
        self.log().answers.get(key).cloned().or_else(|| self.job.answers.get(key).cloned())
    }

    /// The ask timed out: its `default` is the answer (checked and normalized like an
    /// answer), else the step fails.
    fn expired(&self, decl: &AskDecl, req: &AskRequest) -> Result<Value, RunError> {
        let key = &req.key;
        match &decl.default {
            Some(v) => {
                let v = validate_answer(self.p(), decl, req, v.clone()).map_err(|m| {
                    RunError::new(ErrorKind::InvalidAnswer, format!("the default answer of `{key}`: {m}"))
                })?;
                self.log().answers.insert(key.clone(), v.clone());
                // Nobody answered: the default is a guess, whatever the step rates later.
                self.progress().ceiling = Some(0.0);
                self.rate(Meta::empty());
                Ok(v)
            }
            None => Err(RunError::new(ErrorKind::Timeout, format!("nobody answered `{key}` in time"))),
        }
    }

    /// Ask the people of `decl`, under `base` (`<base>@<person>` for several). Answers
    /// already given are used; requests already delivered are not delivered again.
    /// Returns the answers by person once `need:` is met, or `None` while waiting.
    async fn ask(
        &self,
        decl: &AskDecl,
        base: &str,
        kind: AskKind,
        locals: &IndexMap<String, Value>,
    ) -> Result<Option<Vec<(String, Value)>>, RunError> {
        let p = self.p();
        let keys = person_keys(decl, base);
        {
            let mut log = self.log();
            for (_, k) in &keys {
                log.use_key(k);
            }
        }
        let mut got: Vec<(String, Value)> = vec![];
        let mut waiting = false;
        for (person, key) in &keys {
            if decl.need == Need::Any && !got.is_empty() {
                break;
            }
            if let Some(v) = self.known_answer(key) {
                got.push((person.clone(), v));
                continue;
            }
            let now = self.sh.now_ms();
            let deadline = self.log().deadlines.get(key).or_else(|| self.job.deadlines.get(key)).copied();
            let delivered = self.job.pending.get(key).cloned().or_else(|| {
                let log = self.log();
                log.waiting.iter().find(|r| &r.key == key).cloned()
            });
            if let Some(req) = delivered {
                if deadline.is_some_and(|d| now >= d) {
                    got.push((person.clone(), self.expired(decl, &req)?));
                } else {
                    self.log().wait(req);
                    waiting = true;
                }
                continue;
            }
            // Deliver.
            let deadline = decl.timeout.map(|t| now + t.as_millis());
            let translated = self.progress().ready.as_ref().and_then(|r| r.translated.clone());
            let req = {
                let site = RequestSite {
                    key: key.clone(),
                    run_id: self.sh.run_id,
                    step: &self.step.id,
                    to: person,
                    kind: kind.clone(),
                    deadline_ms: deadline,
                    translated: translated.as_ref().filter(|_| decl.site == agenz_model::AskSite::Ready),
                };
                ask::build_request(p, &self.sh.inner.compiled, decl, site, &self.scope(locals))
                    .map_err(RunError::from)?
            };
            if let Some(d) = deadline {
                self.log().deadlines.insert(key.clone(), d);
            }
            self.save_before(&req).await?;
            let to = ask::person(p, person);
            let mut cx = Cx::new(self.sh.run_id, self.step.id.clone());
            cx.branch = self.job.branch;
            cx.cancel = self.cx_cancel.child_token();
            cx.deadline_ms = deadline;
            cx.deadline =
                deadline.map(|d| std::time::Instant::now() + Duration::from_millis(d.saturating_sub(self.sh.now_ms())));
            let reply = {
                let _held = AskGuard::new(&self.timer, &self.sh.clock);
                let span =
                    tracing::info_span!("agenz.host", agenz.step = %self.step.id, callback = "ask", to = %person);
                self.sh.inner.host.ask_person(&to, &req, &cx).instrument(span).await
            };
            match reply {
                Ok(HumanReply::Answer(v)) => {
                    let v = validate_answer(p, decl, &req, v)
                        .map_err(|m| RunError::new(ErrorKind::InvalidAnswer, format!("answer to `{key}`: {m}")))?;
                    self.log().answers.insert(key.clone(), v.clone());
                    got.push((person.clone(), v));
                }
                Ok(HumanReply::Defer) => {
                    self.sh.emitter.emit(Event::AskPending { request: req.clone() });
                    self.log().wait(req);
                    waiting = true;
                }
                Err(HostError::Timeout) => got.push((person.clone(), self.expired(decl, &req)?)),
                Err(HostError::Cancelled) if self.cx_cancel.is_cancelled() => {
                    return Err(RunError::new(ErrorKind::Cancelled, "cancelled"));
                }
                Err(e) => return Err(RunError::from(e)),
            }
        }
        let done = match decl.need {
            Need::Any => !got.is_empty(),
            Need::All => got.len() == keys.len(),
        };
        if done {
            // `need: any`: the first answer wins; the other requests are withdrawn.
            self.log().waiting.retain(|r| !keys.iter().any(|(_, k)| k == &r.key));
            Ok(Some(got))
        } else if waiting {
            Ok(None)
        } else {
            Err(RunError::new(ErrorKind::Internal, format!("ask `{base}` got no answer")))
        }
    }

    /// Save a checkpoint before a question is delivered.
    async fn save_before(&self, req: &AskRequest) -> Result<(), RunError> {
        let (tx, rx) = oneshot::channel();
        let msg = DriverMsg::SaveBeforeAsk {
            ticket: self.job.ticket,
            thread: self.job.thread,
            progress: self.progress().clone(),
            log: self.log().clone(),
            delivering: req.clone(),
            reply: tx,
        };
        if self.sh.to_driver.send(msg).is_err() {
            return Err(RunError::new(ErrorKind::Cancelled, "cancelled"));
        }
        rx.await.unwrap_or_else(|_| Err(RunError::new(ErrorKind::Cancelled, "cancelled")))
    }

    // ---------------------------------------------------------------------------------
    // Tools

    /// Call a tool through the host. For a tool the app provides (`{}`), with its
    /// `timeout` per attempt and its `retries`; a tool the agent file runs itself
    /// (`command`, `http`, `mcp`) applies them where it runs, knowing which failures are
    /// worth another attempt, so it gets one call here.
    async fn call_tool(&self, tool: &ToolDecl, input: Value, cx: &Cx) -> Result<Value, RunError> {
        let app = tool.runner == ToolRunner::App;
        let attempts = if app { tool.retries + 1 } else { 1 };
        let timeout = if app { tool.timeout } else { None };
        let mut attempt = 0;
        loop {
            attempt += 1;
            let span =
                tracing::info_span!("agenz.host", agenz.step = %cx.step, callback = "tool", tool = %tool.name, attempt);
            let fut = self.sh.inner.host.call_tool(&tool.name, input.clone(), cx).instrument(span);
            let r = match timeout {
                Some(t) => tokio::time::timeout(t.duration(), fut).await.unwrap_or(Err(HostError::Timeout)),
                None => fut.await,
            };
            match r {
                Ok(v) => return Ok(v),
                Err(e @ (HostError::Timeout | HostError::Failed { .. })) if attempt < attempts => {
                    tracing::debug!(error = %e, "tool call failed; retrying");
                    let wait = llm::backoff(attempt - 1).min(self.left());
                    tokio::select! {
                        _ = tokio::time::sleep(wait) => {}
                        _ = cx.cancel.cancelled() => return Err(RunError::new(ErrorKind::Cancelled, "cancelled")),
                    }
                }
                Err(e) => {
                    let mut err = RunError::from(e);
                    if err.kind == ErrorKind::Host || err.kind == ErrorKind::Timeout {
                        err.message = format!("tool `{}`: {}", tool.name, err.message);
                    }
                    return Err(err);
                }
            }
        }
    }

    fn emit_tool(&self, tool: &str, call_id: String, input: Value, res: &Result<Value, RunError>) {
        self.sh.emitter.emit(Event::ToolCalled {
            step: self.step.id.clone(),
            branch: self.job.branch,
            tool: tool.to_string(),
            call_id,
            input,
            output: res.as_ref().ok().cloned(),
            error: res.as_ref().err().map(|e| e.message.clone()),
        });
    }

    fn tool_decl(&self, name: &str) -> Result<&ToolDecl, RunError> {
        self.p().tools.get(name).ok_or_else(|| RunError::new(ErrorKind::Internal, format!("unknown tool `{name}`")))
    }

    /// Ask a tool's `confirm:` people. `Some(declined result)` when someone said no,
    /// `None` to make the call, `Err(None)`... while waiting: `Ok(Err(()))`.
    async fn confirm(&self, tool: &ToolDecl, key: &str, input: &Value) -> Result<Confirm, RunError> {
        let Some(id) = &tool.confirm else { return Ok(Confirm::Go) };
        let decl = self.decl(id)?;
        let kind = AskKind::Confirm { tool: tool.name.clone(), input: input.clone() };
        Ok(match self.ask(decl, key, kind, &input_locals(input)).await? {
            None => Confirm::Waiting,
            Some(got) => match declined(&got) {
                Some(by) => Confirm::Declined(json!({"declined": true, "by": by})),
                None => Confirm::Go,
            },
        })
    }

    async fn tool(&self, ta: &ToolAction, locals: &IndexMap<String, Value>) -> Result<Option<Value>, RunError> {
        let tool = self.tool_decl(&ta.tool)?;
        let input = match &ta.with {
            Some(v) => self.eval(v, locals)?,
            None => Value::Object(Map::new()),
        };
        let input = match &tool.input {
            Some(ty) => self
                .p()
                .types
                .conform(ty, input)
                .map_err(|e| RunError::new(ErrorKind::Eval, format!("input of tool `{}`: {e}", tool.name)))?,
            None => input,
        };
        match self.confirm(tool, &format!("{}.confirm", self.step.id), &input).await? {
            Confirm::Waiting => return Ok(None),
            Confirm::Declined(v) => return Ok(Some(v)),
            Confirm::Go => {}
        }
        let call_id = format!("{}-{}", self.step.id, self.job.runs.get(self.step.id.as_str()).copied().unwrap_or(1));
        let cx = self.cx();
        let res = self.call_tool(tool, input.clone(), &cx).await;
        self.emit_tool(&tool.name, call_id, input, &res);
        res.map(Some)
    }

    // ---------------------------------------------------------------------------------
    // Handlers

    async fn run_handler(&self, ra: &RunAction, locals: &IndexMap<String, Value>) -> Result<Value, RunError> {
        let with = match &ra.with {
            Some(v) => self.eval(v, locals)?,
            None => Value::Object(Map::new()),
        };
        let masked = &self.job.progress.masked;
        let view = StateView {
            state: self
                .job
                .view
                .iter()
                .filter(|(k, _)| !masked.contains(*k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            input: self.sh.input.as_str().unwrap_or_default().to_string(),
            context: self.sh.context.as_object().cloned().unwrap_or_default(),
            run_id: Some(self.sh.run_id),
        };
        let cx = self.cx();
        let span =
            tracing::info_span!("agenz.host", agenz.step = %self.step.id, callback = "handler", handler = %ra.handler);
        self.sh.inner.host.run_handler(&ra.handler, with, view, &cx).instrument(span).await.map_err(|e| {
            let mut err = RunError::from(e);
            if err.kind == ErrorKind::Host {
                err.message = format!("handler `{}`: {}", ra.handler, err.message);
            }
            err
        })
    }

    // ---------------------------------------------------------------------------------
    // Models

    /// The mocked answer for this step's run, if mocks are configured.
    fn mock(&self) -> Result<Option<MockReply>, RunError> {
        let Some(m) = &self.sh.inner.opts.mocks else { return Ok(None) };
        let run = self.job.runs.get(self.step.id.as_str()).copied().unwrap_or(1);
        match m.reply(self.step.id.as_str(), run) {
            Some(r) => Ok(Some(r)),
            None if m.strict() => Err(RunError::new(
                ErrorKind::Internal,
                format!("step `{}` has no mock (mock it, or set `live: true` to call the model)", self.step.id),
            )),
            None => Ok(None),
        }
    }

    /// The final answer, checked against `returns:` (JSON text is parsed leniently),
    /// or text.
    fn final_value(&self, returns: Option<&Ty>, v: Value, what: &str) -> Result<Value, RunError> {
        match returns {
            Some(ty) => {
                let v = match v {
                    Value::String(s) if !matches!(ty, Ty::String) => llm::parse_json(&s).unwrap_or(Value::String(s)),
                    v => v,
                };
                self.p()
                    .types
                    .conform(ty, v)
                    .map_err(|e| RunError::new(ErrorKind::InvalidOutput, format!("{what}: {e}")))
            }
            None => match v {
                Value::String(_) => Ok(v),
                other => Err(RunError::new(
                    ErrorKind::InvalidOutput,
                    format!("{what}: expected text, found {}", agenz_model::json::kind_name(&other)),
                )),
            },
        }
    }

    async fn model_turn(
        &self,
        pa: &PromptAction,
        pp: &PromptProgress,
        mock: Option<&MockReply>,
    ) -> Result<Turn, RunError> {
        if let Some(m) = mock {
            let round = pp.rounds as usize;
            if let Some(calls) = m.calls.get(round).filter(|c| !c.is_empty()) {
                // Call ids count on across rounds.
                let before: usize = m.calls[..round].iter().map(Vec::len).sum();
                let parts = calls
                    .iter()
                    .enumerate()
                    .map(|(i, (name, arguments))| Part::ToolCall {
                        id: format!("call_{}", before + i),
                        name: name.clone(),
                        arguments: arguments.clone(),
                    })
                    .collect();
                return Ok(Turn::Calls(Message { role: agenz_model::Role::Assistant, parts }));
            }
            let v = m.value.clone().map_err(|e| RunError::new(ErrorKind::Gateway, e))?;
            let v = self.final_value(pa.returns.as_ref(), v, "mocked answer")?;
            self.rate(Meta::with_confidence(m.confidence_at(0)));
            return Ok(Turn::Final(v));
        }
        let p = self.p();
        // A final answer that does not fit `returns:` is shown back to the model with
        // what is wrong, up to `REPAIRS` times; the repair turns stay out of `progress`.
        let mut messages = pp.messages.clone();
        let mut repairs = 0;
        loop {
            let req = ChatRequest {
                model: String::new(),
                messages: messages.clone(),
                tools: [llm::tool_specs(p, &pa.tools, &self.sh.inner.registry), llm::people_tool_specs(p, pa)].concat(),
                response_format: pa.returns.as_ref().map(|t| llm::response_format(p, t)),
                params: Default::default(),
                stream: false,
            };
            let cx = self.cx();
            let left = || self.left();
            // A free-text reply's closing rating line is held back from the tokens.
            let filter = Arc::new(Mutex::new(crate::rating::TrailerFilter::default()));
            let sink = if pa.returns.is_none() { self.rated_sink(&filter) } else { self.token_sink() };
            let resp = llm::call_model(&self.sh, &pa.model, req, &cx, sink, &left).await?;
            let text = resp.message.joined_text();
            if pa.returns.is_none() {
                self.flush_rated(&filter, &text);
            }
            let has_tools = !(pa.tools.is_empty() && pa.asks.is_empty() && pa.says.is_empty());
            if has_tools && !resp.message.tool_calls().is_empty() {
                return Ok(Turn::Calls(resp.message));
            }
            match self.rated_final(pa.returns.as_ref(), &text) {
                Ok((v, c)) => {
                    self.rate(Meta::with_confidence(c));
                    return Ok(Turn::Final(v));
                }
                Err(e) if e.kind == ErrorKind::InvalidOutput && repairs < llm::REPAIRS => {
                    repairs += 1;
                    messages.push(Message::assistant(text));
                    messages.push(Message::user(llm::repair_prompt(&e.message)));
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// `prompt`: the model, with the tools it may call (each through its `confirm:`),
    /// up to `max_tool_rounds` rounds. `Waiting` while a confirmation waits; the
    /// conversation is kept in `progress` so a resumed step does not repeat it. A model
    /// that asks for calls past the limit fails the step, or with `on_max_tool_rounds:`
    /// ends it with its work so far (those calls not made).
    async fn prompt(&self, pa: &PromptAction, locals: &IndexMap<String, Value>) -> Result<Prompted, RunError> {
        let c = &self.sh.inner.compiled;
        let mock = self.mock()?;
        let saved = self.progress().prompt.clone();
        let mut pp = match saved {
            Some(pp) => pp,
            None => {
                let scope = self.scope(locals);
                let mut messages = vec![];
                let system = match &pa.system {
                    Some(t) => c.render(t.id, &scope).map_err(RunError::from)?,
                    None => String::new(),
                };
                // The model rates its answer in the same call.
                messages.push(Message::system(agenz_model::ready::with_rating(&system, pa.returns.is_some())));
                messages.push(Message::user(c.render(pa.prompt.id, &scope).map_err(RunError::from)?));
                if let Some(d) = mock.as_ref().and_then(|m| m.delay) {
                    tokio::time::sleep(d).await;
                }
                PromptProgress { messages, ..Default::default() }
            }
        };
        loop {
            if pp.calls.is_empty() {
                match self.model_turn(pa, &pp, mock.as_ref()).await? {
                    Turn::Final(v) => return Ok(Prompted::Answer(v)),
                    Turn::Calls(msg) => {
                        pp.rounds += 1;
                        if pp.rounds > pa.max_tool_rounds && self.step.on_max_tool_rounds.is_some() {
                            return Ok(Prompted::OutOfRounds(tool_work(&self.job.input, &pp.messages)));
                        }
                        if pp.rounds > pa.max_tool_rounds {
                            return Err(RunError::new(
                                ErrorKind::Limit,
                                format!(
                                    "the model kept calling tools after {} rounds (max_tool_rounds)",
                                    pa.max_tool_rounds
                                ),
                            ));
                        }
                        pp.calls = msg
                            .tool_calls()
                            .into_iter()
                            .map(|(id, name, args)| CallProgress {
                                id: id.to_string(),
                                name: name.to_string(),
                                args: args.clone(),
                                confirm: None,
                                result: None,
                                is_error: false,
                            })
                            .collect();
                        pp.messages.push(msg);
                    }
                }
            }
            let mut waiting = false;
            for i in 0..pp.calls.len() {
                if pp.calls[i].result.is_some() {
                    continue;
                }
                if !self.model_tool_call(pa, &mut pp, i).await? {
                    waiting = true;
                }
            }
            self.progress().prompt = Some(pp.clone());
            if waiting {
                return Ok(Prompted::Waiting);
            }
            let parts = pp
                .calls
                .drain(..)
                .map(|c| Part::ToolResult {
                    call_id: c.id,
                    content: c.result.unwrap_or(Value::Null),
                    is_error: c.is_error,
                })
                .collect();
            pp.messages.push(Message { role: agenz_model::Role::Tool, parts });
        }
    }

    /// A call of the step's ask or say tool; `None` when the call is for another tool.
    /// An ask waits for its answer (`Some(false)` while it does); the answer, as checked,
    /// is the call's result. A say tells the person and gives `delivered`. Bad arguments
    /// go back to the model as an error result.
    async fn people_tool_call(
        &self,
        pa: &PromptAction,
        pp: &mut PromptProgress,
        i: usize,
    ) -> Result<Option<bool>, RunError> {
        let call = pp.calls[i].clone();
        let ask = pa.asks.iter().find(|t| t.name("ask") == call.name);
        let say = pa.says.iter().find(|t| t.name("say") == call.name);
        let set = |pp: &mut PromptProgress, v: Value, is_error: bool| {
            pp.calls[i].result = Some(v);
            pp.calls[i].is_error = is_error;
        };
        let p = self.p();
        if let Some(t) = ask {
            let c = match ask_call(p, t, &call.args) {
                Ok(c) => c,
                Err(m) => {
                    set(pp, json!({"error": format!("invalid arguments: {m}")}), true);
                    return Ok(Some(true));
                }
            };
            let key = match &pp.calls[i].confirm {
                Some(k) => k.clone(),
                None => {
                    pp.asks += 1;
                    let k = format!("{}.ask.{}", self.step.id, pp.asks);
                    pp.calls[i].confirm = Some(k.clone());
                    k
                }
            };
            self.progress().prompt = Some(pp.clone());
            let mut decl = ask::for_call(
                self.decl(&agenz_model::ask_tool_id(self.step.id.as_str()))?,
                c.pick,
                c.allow_other,
                c.choices.is_some(),
            );
            decl.people = vec![c.who];
            let mut locals = IndexMap::new();
            locals.insert("question".to_string(), Value::String(c.question));
            locals.insert("choices".to_string(), Value::Array(c.choices.unwrap_or_default()));
            return Ok(Some(match self.ask(&decl, &key, AskKind::Ask, &locals).await? {
                None => false,
                Some(got) => {
                    set(pp, got.into_iter().next().map(|(_, v)| v).unwrap_or(Value::Null), false);
                    true
                }
            }));
        }
        let Some(t) = say else { return Ok(None) };
        let empty = Map::new();
        let args = call.args.as_object().unwrap_or(&empty);
        let parsed = call_person(p, t, args).and_then(|who| match args.get("message") {
            Some(Value::String(m)) => Ok((who, m.clone())),
            _ => Err("`message` is required text".to_string()),
        });
        let (who, message) = match parsed {
            Ok(x) => x,
            Err(m) => {
                set(pp, json!({"error": format!("invalid arguments: {m}")}), true);
                return Ok(Some(true));
            }
        };
        pp.says += 1;
        let runs = self.job.runs.get(self.step.id.as_str()).copied().unwrap_or(1);
        let at = match self.job.branch {
            Some(b) => format!("{}#{runs}.{b}", self.step.id),
            None => format!("{}#{runs}", self.step.id),
        };
        let req = SayRequest {
            key: format!("{at}.tool.{}.{who}", pp.says),
            run_id: self.sh.run_id,
            step: self.step.id.clone(),
            to: who,
            message,
            metadata: args.get("metadata").filter(|m| !m.is_null()).cloned(),
            hook: Hook::Tool,
        };
        match self.tell(req).await {
            Ok(()) => set(pp, json!("delivered"), false),
            Err(e) if e.kind == ErrorKind::Cancelled => return Err(e),
            Err(e) => set(pp, json!({"error": e.message}), true),
        }
        Ok(Some(true))
    }

    /// One tool call the model asked for. A tool error, an unknown tool or invalid
    /// arguments go back to the model as an error result. Returns `false` while the
    /// call's confirmation waits for a person.
    async fn model_tool_call(&self, pa: &PromptAction, pp: &mut PromptProgress, i: usize) -> Result<bool, RunError> {
        if let Some(done) = self.people_tool_call(pa, pp, i).await? {
            return Ok(done);
        }
        let call = pp.calls[i].clone();
        let set = |pp: &mut PromptProgress, v: Value, is_error: bool| {
            pp.calls[i].result = Some(v);
            pp.calls[i].is_error = is_error;
        };
        let tool = if pa.tools.contains(&call.name) { self.p().tools.get(&call.name) } else { None };
        let Some(tool) = tool else {
            let e = RunError::new(ErrorKind::Host, format!("unknown tool `{}`", call.name));
            self.emit_tool(&call.name, call.id.clone(), call.args.clone(), &Err(e.clone()));
            set(pp, json!({"error": e.message}), true);
            return Ok(true);
        };
        let input = match &tool.input {
            Some(ty) => match self.p().types.conform(ty, call.args.clone()) {
                Ok(v) => v,
                Err(e) => {
                    let e = RunError::new(ErrorKind::Eval, format!("invalid arguments: {e}"));
                    self.emit_tool(&call.name, call.id.clone(), call.args.clone(), &Err(e.clone()));
                    set(pp, json!({"error": e.message}), true);
                    return Ok(true);
                }
            },
            None => call.args.clone(),
        };
        if tool.confirm.is_some() {
            let key = match &pp.calls[i].confirm {
                Some(k) => k.clone(),
                None => {
                    pp.confirms += 1;
                    let k = format!("{}.confirm.{}", self.step.id, pp.confirms);
                    pp.calls[i].confirm = Some(k.clone());
                    k
                }
            };
            self.progress().prompt = Some(pp.clone());
            match self.confirm(tool, &key, &input).await? {
                Confirm::Waiting => return Ok(false),
                Confirm::Declined(v) => {
                    set(pp, v, false);
                    return Ok(true);
                }
                Confirm::Go => {}
            }
        }
        let cx = self.cx();
        let res = self.call_tool(tool, input.clone(), &cx).await;
        self.emit_tool(&tool.name, call.id.clone(), input, &res);
        match res {
            Ok(v) => set(pp, v, false),
            Err(e) if e.kind == ErrorKind::Cancelled => return Err(e),
            Err(e) => set(pp, json!({"error": e.message}), true),
        }
        Ok(true)
    }
}

/// An ask tool call's arguments.
struct AskCall {
    who: String,
    question: String,
    choices: Option<Vec<Value>>,
    pick: Pick,
    allow_other: bool,
}

/// `who`: the tool's own person, else the call's, which must be declared.
fn call_person(p: &agenz_model::Program, tool: &PersonTool, args: &Map<String, Value>) -> Result<String, String> {
    match &tool.who {
        Some(w) => Ok(w.clone()),
        None => match args.get("who").and_then(Value::as_str) {
            Some(w) if p.people.contains_key(w) => Ok(w.to_string()),
            Some(w) => Err(format!("no person named `{w}`")),
            None => Err("`who` is required".into()),
        },
    }
}

fn ask_call(p: &agenz_model::Program, tool: &PersonTool, args: &Value) -> Result<AskCall, String> {
    let empty = Map::new();
    let args = args.as_object().unwrap_or(&empty);
    let who = call_person(p, tool, args)?;
    let question = match args.get("question") {
        Some(Value::String(q)) if !q.trim().is_empty() => q.clone(),
        _ => return Err("`question` is required text".into()),
    };
    let choices = match args.get("choices") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) if items.iter().all(Value::is_string) => {
            if items.is_empty() {
                None
            } else {
                Some(items.clone())
            }
        }
        Some(_) => return Err("`choices` is a list of text".into()),
    };
    let pick = match args.get("pick").filter(|v| !v.is_null()) {
        None => Pick::One,
        Some(v) => match v.as_str() {
            Some("one") => Pick::One,
            Some("many") => Pick::Many,
            _ => return Err("`pick` is `one` or `many`".into()),
        },
    };
    let allow_other = match args.get("allow_other") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err("`allow_other` is true or false".into()),
    };
    Ok(AskCall { who, question, choices, pick, allow_other })
}

enum Confirm {
    Go,
    Declined(Value),
    Waiting,
}
