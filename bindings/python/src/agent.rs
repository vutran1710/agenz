//! `NativeAgent`: one agent file, its callback table and its runs.
//!
//! The agent is loaded when it is created (so load errors surface at `agent(...)`), and
//! *sealed* — built by the facade with the registration check and the channel plugins'
//! checks — on the first `run`/`stream`/`resume` or on `check()` (D-20). Registration is
//! closed once sealed.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz::model::{Map, RunId, Value};
use agenz::{
    Agent, AgentBuilder, AgentError as CoreError, CancellationToken, CheckpointStore, Checkpoints, EventEnvelope, Host,
    HumanChannel, RegistrationError as CoreRegistration, RunOptions, RunResult, RunStream,
};
use pyo3::exceptions::{PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use serde::Serialize;
use tokio::task::JoinHandle;

use crate::errors::{AgentError, Failure, Registration, core_error};
use crate::host::{Kind, LoopBinding, PyHost, ToolSig};
use crate::runtime;
use crate::store::PyStore;
use crate::stream::EventStream;
use pyo3_async_runtimes::TaskLocals;

/// The value of an awaitable: converted to Python (or raised) once attached.
pub(crate) struct Out<T>(pub Result<T, Failure>);

impl<'py, T: Serialize> IntoPyObject<'py> for Out<T> {
    type Target = PyAny;
    type Output = Bound<'py, PyAny>;
    type Error = PyErr;

    fn into_pyobject(self, py: Python<'py>) -> Result<Self::Output, Self::Error> {
        match self.0 {
            Ok(v) => Ok(pythonize::pythonize(py, &v)?),
            Err(f) => Err(f.into_pyerr(py)),
        }
    }
}

/// Cancels a run when the awaiting Python task is cancelled (its Rust future is dropped
/// before it finished).
pub(crate) struct CancelOnDrop(Option<CancellationToken>);

impl CancelOnDrop {
    pub fn new(t: CancellationToken) -> Self {
        CancelOnDrop(Some(t))
    }
    pub fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(t) = self.0.take() {
            t.cancel();
        }
    }
}

enum State {
    /// Loaded, accepting registrations. The probe is built without the registration
    /// check and serves `get`/`wait`/`cancel` until the agent is sealed.
    Open(Agent),
    Sealed(Agent),
}

/// How to build the agent (once to probe, once to seal).
struct Config {
    path: PathBuf,
    checkpoints: Checkpoints,
    env: Option<Arc<HashMap<String, String>>>,
    poll: Option<Duration>,
    host: Arc<PyHost>,
}

impl Config {
    fn builder(&self) -> AgentBuilder {
        let mut b = AgentBuilder::from_file(&self.path)
            .checkpoints(self.checkpoints.clone())
            .host(self.host.clone() as Arc<dyn Host>);
        if let Some(env) = &self.env {
            let env = env.clone();
            b = b.env(Arc::new(move |k: &str| env.get(k).cloned()));
        }
        if let Some(p) = self.poll {
            b = b.poll_interval(p);
        }
        for c in self.host.channels() {
            b = b.channel(Arc::new(c) as Arc<dyn HumanChannel>);
        }
        b
    }
}

#[pyclass(frozen, module = "agenz._native", name = "NativeAgent")]
pub(crate) struct NativeAgent {
    cfg: Config,
    host: Arc<PyHost>,
    state: Mutex<State>,
}

pub(crate) fn to_value(v: Option<&Bound<'_, PyAny>>) -> PyResult<Value> {
    match v {
        None => Ok(Value::Null),
        Some(o) if o.is_none() => Ok(Value::Null),
        Some(o) => pythonize::depythonize::<Value>(o)
            .map_err(|e| PyTypeError::new_err(format!("expected JSON-compatible values: {e}"))),
    }
}

fn to_answers(v: &Bound<'_, PyAny>) -> PyResult<Map<String, Value>> {
    pythonize::depythonize(v)
        .map_err(|e| PyTypeError::new_err(format!("answers must be a dict of ask key -> answer: {e}")))
}

fn parse_run_id(s: &str) -> PyResult<RunId> {
    RunId::parse(s).map_err(|e| PyValueError::new_err(format!("invalid run id `{s}`: {e}")))
}

/// Await a spawned run; when the awaiting task is cancelled, cancel the run instead of
/// abandoning it, so it stops cleanly (`stopped`, `stopped_by: cancelled`) and is saved.
async fn join<T>(task: JoinHandle<Result<T, CoreError>>, token: CancellationToken) -> PyResult<Out<T>> {
    let guard = CancelOnDrop::new(token);
    let r = task.await;
    guard.disarm();
    Ok(Out(match r {
        Ok(r) => r.map_err(Failure::from),
        Err(e) => Err(Failure::Py(PyRuntimeError::new_err(format!("run task failed: {e}")))),
    }))
}

impl NativeAgent {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The sealed agent, sealing it now if needed.
    ///
    /// The agent is built without holding the state lock: building runs the channel
    /// plugins' `check`, which is Python code that may release the GIL to a thread that
    /// then waits for this lock (or call back into this agent). A registration made
    /// meanwhile is caught by the table's version, and the agent is built again.
    fn seal(&self, py: Python<'_>) -> PyResult<Agent> {
        loop {
            let probe = match &*self.lock() {
                State::Sealed(a) => return Ok(a.clone()),
                State::Open(p) => p.clone(),
            };
            let version = self.host.version();
            let conflicts = self.host.signature_conflicts(probe.program());
            let built = {
                let _rt = runtime().enter();
                self.cfg.builder().build()
            };
            let mut st = self.lock();
            if let State::Sealed(a) = &*st {
                return Ok(a.clone());
            }
            if self.host.version() != version {
                continue;
            }
            let reg = |core: CoreRegistration| Registration { core, signature_conflicts: conflicts.clone() };
            return match built {
                Ok(agent) => {
                    if !conflicts.is_empty() {
                        let core = CoreRegistration { agent: agent.program().name.clone(), ..Default::default() };
                        return Err(Failure::Registration(reg(core)).into_pyerr(py));
                    }
                    *st = State::Sealed(agent.clone());
                    Ok(agent)
                }
                Err(CoreError::Registration(r)) => Err(Failure::Registration(reg(*r)).into_pyerr(py)),
                Err(e) => Err(core_error(py, e)),
            };
        }
    }

    /// The agent for store-only operations: sealed, or the probe.
    fn current(&self) -> Agent {
        match &*self.lock() {
            State::Open(a) | State::Sealed(a) => a.clone(),
        }
    }

    fn register(
        &self,
        kind: Kind,
        name: String,
        func: Bound<'_, PyAny>,
        ctx: bool,
        sig: Option<ToolSig>,
    ) -> PyResult<()> {
        if !func.is_callable() {
            return Err(PyTypeError::new_err(format!("{} `{name}` must be callable", kind.noun())));
        }
        let _open = self.open(kind, &name)?;
        self.host.register(kind, name, func.unbind(), ctx, sig);
        Ok(())
    }

    /// The state lock, if registration is still open; hold it while registering.
    fn open(&self, kind: Kind, name: &str) -> PyResult<std::sync::MutexGuard<'_, State>> {
        let st = self.lock();
        if matches!(&*st, State::Sealed(_)) {
            return Err(AgentError::new_err(format!(
                "cannot register {} `{name}`: the agent is sealed (it has run, or check() was called); \
                 register everything before the first run",
                kind.noun()
            )));
        }
        Ok(st)
    }

    fn bind(&self, py: Python<'_>, run_id: RunId, run: bool) -> PyResult<(TaskLocals, LoopBinding)> {
        let locals = pyo3_async_runtimes::tokio::get_current_locals(py)?;
        let binding = self.host.bind(run_id, locals.clone(), run);
        Ok((locals, binding))
    }
}

/// Spawn a run (start or resume) on the runtime; its event loop stays bound until it ends.
fn spawn_run<Fut>(binding: LoopBinding, fut: Fut) -> JoinHandle<Result<RunResult, CoreError>>
where
    Fut: Future<Output = Result<RunResult, CoreError>> + Send + 'static,
{
    runtime().spawn(async move {
        let _binding = binding;
        fut.await
    })
}

/// Options for a streamed run. The loop binding moves into the event sink, which the run
/// owns until it ends, so the binding lasts exactly as long as the run (also when the
/// Python stream object is dropped early).
fn stream_options(binding: LoopBinding, cancel: CancellationToken, allow_upgrade: bool) -> RunOptions {
    let sink = move |_: EventEnvelope| {
        let _ = &binding;
    };
    RunOptions { cancel: Some(cancel), events: Some(Arc::new(sink)), allow_upgrade, ..Default::default() }
}

#[pymethods]
impl NativeAgent {
    #[new]
    #[pyo3(signature = (path, *, checkpoints = None, env = None, poll_interval = None))]
    fn new(
        py: Python<'_>,
        path: PathBuf,
        checkpoints: Option<Bound<'_, PyAny>>,
        env: Option<HashMap<String, String>>,
        poll_interval: Option<f64>,
    ) -> PyResult<Self> {
        let host = Arc::new(PyHost::default());
        let checkpoints = match checkpoints {
            None => Checkpoints::Default,
            Some(c) if c.is_none() => Checkpoints::Default,
            Some(c) => match c.extract::<String>() {
                Ok(uri) => Checkpoints::Uri(uri),
                Err(_) => Checkpoints::Store(Arc::new(PyStore::new(&c, host.clone())?) as Arc<dyn CheckpointStore>),
            },
        };
        let poll = match poll_interval {
            Some(s) if !(s.is_finite() && s > 0.0) => {
                return Err(PyValueError::new_err("poll_interval must be a positive number of seconds"));
            }
            Some(s) => Some(Duration::from_secs_f64(s)),
            None => None,
        };
        let cfg = Config { path, checkpoints, env: env.map(Arc::new), poll, host: host.clone() };
        // Without the registration check the facade checks no channel config either: that
        // waits for the seal, when the plugins (which may replace `http`) are registered.
        let probe = {
            let _rt = runtime().enter();
            cfg.builder().skip_registration_check().build()
        }
        .map_err(|e| core_error(py, e))?;
        Ok(NativeAgent { cfg, host, state: Mutex::new(State::Open(probe)) })
    }

    /// The agent's `name`.
    #[getter]
    fn name(&self) -> String {
        self.current().program().name.clone()
    }

    /// The agent's `version`, if declared.
    #[getter]
    fn version(&self) -> Option<String> {
        self.current().program().version.clone()
    }

    #[getter]
    fn path(&self) -> PathBuf {
        self.cfg.path.clone()
    }

    /// Load warnings, as diagnostics dicts.
    #[getter]
    fn warnings<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        Ok(pythonize::pythonize(py, self.current().warnings())?)
    }

    /// What the agent needs from the host: `{tools, handlers, adapters}`, plus `humans`:
    /// the people it declares under `humans:` (in file order), whom the host may answer for.
    #[getter]
    fn requirements<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let a = self.current();
        let p = a.program();
        let r = &p.requirements;
        let humans: Vec<String> = p.humans.keys().cloned().collect();
        let m: HashMap<&str, &Vec<String>> =
            [("tools", &r.tools), ("handlers", &r.handlers), ("humans", &humans), ("adapters", &r.adapters)].into();
        Ok(pythonize::pythonize(py, &m)?)
    }

    #[getter]
    fn sealed(&self) -> bool {
        matches!(&*self.lock(), State::Sealed(_))
    }

    /// Register a tool. `params`.. describe its signature for the registration check
    /// (`params=None`: unknown); `ctx`: pass the call context as `ctx=`.
    #[pyo3(signature = (name, func, *, params = None, required = Vec::new(), positional_only = Vec::new(), var_kw = false, ctx = false))]
    #[allow(clippy::too_many_arguments)]
    fn register_tool(
        &self,
        name: String,
        func: Bound<'_, PyAny>,
        params: Option<Vec<String>>,
        required: Vec<String>,
        positional_only: Vec<String>,
        var_kw: bool,
        ctx: bool,
    ) -> PyResult<()> {
        let sig = params.map(|params| ToolSig { params, required, positional_only, var_kw, ctx });
        self.register(Kind::Tool, name, func, ctx, sig)
    }

    #[pyo3(signature = (name, func, *, ctx = false))]
    fn register_handler(&self, name: String, func: Bound<'_, PyAny>, ctx: bool) -> PyResult<()> {
        self.register(Kind::Handler, name, func, ctx, None)
    }

    /// Register an ask handler: it answers the asks to `name`, a person declared under
    /// `humans:` (whose channel it then replaces), or `caller` for a plain `ask(...)`. Any
    /// other name fails the registration check (`unknown_humans`).
    #[pyo3(signature = (name, func, *, ctx = false))]
    fn register_ask(&self, name: String, func: Bound<'_, PyAny>, ctx: bool) -> PyResult<()> {
        self.register(Kind::Ask, name, func, ctx, None)
    }

    #[pyo3(signature = (name, func, *, ctx = false))]
    fn register_llm(&self, name: String, func: Bound<'_, PyAny>, ctx: bool) -> PyResult<()> {
        self.register(Kind::Llm, name, func, ctx, None)
    }

    /// Register the channel plugin for `kind` (replacing an earlier one, or the built-in
    /// `http`): `ask(person, request)` puts a question to a person declared with
    /// `humans.<name>.<kind>`; `check(person)`, synchronous, runs once per such person
    /// when the agent is sealed and raises to reject their config.
    #[pyo3(signature = (kind, ask, check = None, *, ctx = false))]
    fn register_channel(
        &self,
        py: Python<'_>,
        kind: String,
        ask: Bound<'_, PyAny>,
        check: Option<Bound<'_, PyAny>>,
        ctx: bool,
    ) -> PyResult<()> {
        if !agenz::model::ids::is_ident(&kind) {
            return Err(PyValueError::new_err(format!(
                "`{kind}` is not a valid channel kind: use letters, digits and `_`, not starting with a digit"
            )));
        }
        if !ask.is_callable() {
            return Err(PyTypeError::new_err(format!("channel `{kind}`: `ask` must be callable")));
        }
        let check = check.filter(|c| !c.is_none());
        if let Some(c) = &check {
            if !c.is_callable() {
                return Err(PyTypeError::new_err(format!("channel `{kind}`: `check` must be callable")));
            }
            let is_async = py.import("inspect")?.getattr("iscoroutinefunction")?.call1((c,))?.is_truthy()?;
            if is_async {
                return Err(PyTypeError::new_err(format!(
                    "channel `{kind}`: `check` must be synchronous (it runs when the agent is sealed)"
                )));
            }
        }
        let _open = self.open(Kind::Channel, &kind)?;
        self.host.register_channel(kind, ask.unbind(), ctx, check.map(Bound::unbind));
        Ok(())
    }

    /// Seal the agent: run the registration check now. Idempotent once it passes.
    fn check(&self, py: Python<'_>) -> PyResult<()> {
        self.seal(py).map(|_| ())
    }

    /// Start a run; resolves to the RunResult dict.
    #[pyo3(signature = (input = None))]
    fn run<'py>(&self, py: Python<'py>, input: Option<Bound<'py, PyAny>>) -> PyResult<Bound<'py, PyAny>> {
        let agent = self.seal(py)?;
        let input = to_value(input.as_ref())?;
        let run_id = RunId::new();
        let (locals, binding) = self.bind(py, run_id, true)?;
        let token = CancellationToken::new();
        let opts = RunOptions { run_id: Some(run_id), cancel: Some(token.clone()), ..Default::default() };
        let task = spawn_run(binding, async move { agent.run_with(input, opts).await });
        pyo3_async_runtimes::tokio::future_into_py_with_locals(py, locals, join(task, token))
    }

    /// Answer pending asks of a paused run and continue it.
    #[pyo3(signature = (run_id, answers, *, allow_upgrade = false))]
    fn resume<'py>(
        &self,
        py: Python<'py>,
        run_id: &str,
        answers: Bound<'py, PyAny>,
        allow_upgrade: bool,
    ) -> PyResult<Bound<'py, PyAny>> {
        let agent = self.seal(py)?;
        let run_id = parse_run_id(run_id)?;
        let answers = to_answers(&answers)?;
        let (locals, binding) = self.bind(py, run_id, true)?;
        let token = CancellationToken::new();
        let opts = RunOptions { cancel: Some(token.clone()), allow_upgrade, ..Default::default() };
        let task = spawn_run(binding, async move { agent.resume_with(run_id, answers, opts).await });
        pyo3_async_runtimes::tokio::future_into_py_with_locals(py, locals, join(task, token))
    }

    /// Start a run and stream its events. Needs a running event loop.
    #[pyo3(signature = (input = None))]
    fn stream(&self, py: Python<'_>, input: Option<Bound<'_, PyAny>>) -> PyResult<EventStream> {
        let agent = self.seal(py)?;
        let input = to_value(input.as_ref())?;
        let run_id = RunId::new();
        let (_, binding) = self.bind(py, run_id, true)?;
        let token = CancellationToken::new();
        let opts = RunOptions { run_id: Some(run_id), ..stream_options(binding, token.clone(), false) };
        // `stream_with` validates the input first, so a bad input raises here.
        let s: RunStream = {
            let _rt = runtime().enter();
            agent.stream_with(input, opts)
        }
        .map_err(|e| core_error(py, e))?;
        Ok(EventStream::new(s, token))
    }

    /// Answer pending asks and stream the continued run's events.
    #[pyo3(signature = (run_id, answers, *, allow_upgrade = false))]
    fn stream_resume(
        &self,
        py: Python<'_>,
        run_id: &str,
        answers: Bound<'_, PyAny>,
        allow_upgrade: bool,
    ) -> PyResult<EventStream> {
        let agent = self.seal(py)?;
        let run_id = parse_run_id(run_id)?;
        let answers = to_answers(&answers)?;
        let (_, binding) = self.bind(py, run_id, true)?;
        let token = CancellationToken::new();
        let opts = stream_options(binding, token.clone(), allow_upgrade);
        let s = {
            let _rt = runtime().enter();
            agent.stream_resume_with(run_id, answers, opts)
        };
        Ok(EventStream::new(s, token))
    }

    /// Cancel a run (running in this process, or paused in the store).
    fn cancel<'py>(&self, py: Python<'py>, run_id: &str) -> PyResult<Bound<'py, PyAny>> {
        let agent = self.current();
        let run_id = parse_run_id(run_id)?;
        let (locals, binding) = self.bind(py, run_id, false)?;
        pyo3_async_runtimes::tokio::future_into_py_with_locals(py, locals, async move {
            let r = agent.cancel(run_id).await;
            drop(binding);
            Ok(Out(r.map_err(Failure::from)))
        })
    }

    /// The latest stored result of a run, or None.
    fn get<'py>(&self, py: Python<'py>, run_id: &str) -> PyResult<Bound<'py, PyAny>> {
        let agent = self.current();
        let run_id = parse_run_id(run_id)?;
        let (locals, binding) = self.bind(py, run_id, false)?;
        pyo3_async_runtimes::tokio::future_into_py_with_locals(py, locals, async move {
            let r = agent.get(run_id).await;
            drop(binding);
            Ok(Out(r.map_err(Failure::from)))
        })
    }

    /// Wait until the run is terminal (or `timeout` seconds pass; None = no limit).
    #[pyo3(signature = (run_id, timeout = None))]
    fn wait<'py>(&self, py: Python<'py>, run_id: &str, timeout: Option<f64>) -> PyResult<Bound<'py, PyAny>> {
        let agent = self.current();
        let run_id = parse_run_id(run_id)?;
        let timeout = match timeout {
            Some(t) if !(t.is_finite() && t >= 0.0) => {
                return Err(PyValueError::new_err("timeout must be a non-negative number of seconds"));
            }
            Some(t) => Some(Duration::from_secs_f64(t)),
            None => None,
        };
        let (locals, binding) = self.bind(py, run_id, false)?;
        pyo3_async_runtimes::tokio::future_into_py_with_locals(py, locals, async move {
            let r = wait_for(&agent, run_id, timeout).await;
            drop(binding);
            Ok(Out(r.map_err(Failure::from)))
        })
    }

    fn __repr__(&self) -> String {
        format!(
            "NativeAgent(name={:?}, path={:?}, sealed={})",
            self.name(),
            self.cfg.path.display().to_string(),
            self.sealed()
        )
    }
}

/// `Agent::wait` with an optional timeout (None: until the run is terminal).
async fn wait_for(agent: &Agent, run_id: RunId, timeout: Option<Duration>) -> Result<Option<RunResult>, CoreError> {
    const CHUNK: Duration = Duration::from_secs(24 * 3600);
    match timeout {
        Some(t) => agent.wait(run_id, t).await,
        None => loop {
            let r = agent.wait(run_id, CHUNK).await?;
            match &r {
                Some(res) if !res.status.is_terminal() => continue,
                _ => return Ok(r),
            }
        },
    }
}
