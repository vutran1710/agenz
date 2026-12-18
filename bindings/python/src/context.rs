//! `CallContext`: what a host callback is told about the call it serves (spec, "Host
//! interface": run id, step, deadline, cancellation and trace context).
//!
//! Every callback runs with the context set in the `agenz.current_call` contextvar
//! (read with `agenz.current_call()`); a callback that declares a parameter named `ctx`
//! also receives it as that keyword argument. Both are the same object.

use agenz::CancellationToken;
use agenz::model::RunId;
use agenz::ports::Cx;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::PyDict;

use crate::host::Kind;

#[pyclass(frozen, module = "agenz", name = "CallContext")]
pub(crate) struct CallContext {
    kind: Kind,
    name: String,
    run_id: RunId,
    step: String,
    branch: Option<u32>,
    attempt: u32,
    deadline_ms: Option<u64>,
    traceparent: Option<String>,
    cancel: CancellationToken,
}

impl CallContext {
    pub fn new(kind: Kind, name: &str, cx: &Cx) -> Self {
        CallContext {
            kind,
            name: name.to_string(),
            run_id: cx.run_id,
            step: cx.step.to_string(),
            branch: cx.branch,
            attempt: cx.attempt,
            deadline_ms: cx.deadline_ms,
            traceparent: cx.trace.traceparent(),
            cancel: cx.cancel.clone(),
        }
    }

    pub fn token(&self) -> &CancellationToken {
        &self.cancel
    }
}

static CURRENT: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static FROM_TIMESTAMP: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static UTC: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

/// The `agenz.current_call` contextvar.
pub(crate) fn current_var(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    CURRENT
        .get_or_try_init(py, || {
            let kw = PyDict::new(py);
            kw.set_item("default", py.None())?;
            let var = py.import("contextvars")?.getattr("ContextVar")?.call(("agenz.current_call",), Some(&kw))?;
            Ok::<_, PyErr>(var.unbind())
        })
        .map(|v| v.bind(py))
}

/// The context of the host callback running in the current context, or None outside one.
#[pyfunction]
pub(crate) fn current_call(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    current_var(py)?.call_method0("get")
}

#[pymethods]
impl CallContext {
    /// `"tool"`, `"handler"`, `"person"`, `"llm"` or `"channel"`.
    #[getter]
    fn kind(&self) -> &'static str {
        match self.kind {
            Kind::Tool => "tool",
            Kind::Handler => "handler",
            Kind::Person => "person",
            Kind::Llm => "llm",
            Kind::Channel => "channel",
        }
    }

    /// The registered name of the callback: the tool, handler, person or custom gateway,
    /// or a channel plugin's kind.
    #[getter]
    fn name(&self) -> &str {
        &self.name
    }

    #[getter]
    fn run_id(&self) -> String {
        self.run_id.to_string()
    }

    /// The step the call belongs to.
    #[getter]
    fn step(&self) -> &str {
        &self.step
    }

    /// Inside parallel branches (`next: [a, b]`), the branch's thread id (distinct per
    /// branch, as in the `branch` of events); else None.
    #[getter]
    fn branch(&self) -> Option<u32> {
        self.branch
    }

    /// The model attempt (1-based) for custom gateways; 1 elsewhere.
    #[getter]
    fn attempt(&self) -> u32 {
        self.attempt
    }

    /// When the call must finish (timezone-aware UTC datetime), or None.
    #[getter]
    fn deadline<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyAny>>> {
        let Some(ms) = self.deadline_ms else { return Ok(None) };
        let utc = UTC.import(py, "datetime", "timezone")?.getattr("utc")?;
        let from_ts = FROM_TIMESTAMP.import(py, "datetime", "datetime")?.getattr("fromtimestamp")?;
        from_ts.call1((ms as f64 / 1000.0, utc)).map(Some)
    }

    /// The deadline as unix milliseconds, or None.
    #[getter]
    fn deadline_ms(&self) -> Option<u64> {
        self.deadline_ms
    }

    /// The W3C `traceparent` of the span the call runs in, or None when tracing is off.
    #[getter]
    fn traceparent(&self) -> Option<&str> {
        self.traceparent.as_deref()
    }

    /// Whether the engine has cancelled the call (step timeout, run cancellation, a
    /// failing sibling branch). Sync callbacks cannot be interrupted, so long ones should
    /// poll this; async callbacks are cancelled (`task.cancel()`) as well.
    #[getter]
    fn cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        d.set_item("kind", self.kind())?;
        d.set_item("name", &self.name)?;
        d.set_item("run_id", self.run_id())?;
        d.set_item("step", &self.step)?;
        d.set_item("branch", self.branch)?;
        d.set_item("attempt", self.attempt)?;
        d.set_item("deadline_ms", self.deadline_ms)?;
        d.set_item("traceparent", &self.traceparent)?;
        d.set_item("cancelled", self.cancelled())?;
        Ok(d)
    }

    fn __repr__(&self) -> String {
        let branch = self.branch.map(|b| format!(", branch={b}")).unwrap_or_default();
        format!(
            "CallContext(kind={:?}, name={:?}, run_id={:?}, step={:?}{branch}, attempt={})",
            self.kind(),
            self.name,
            self.run_id.to_string(),
            self.step,
            self.attempt
        )
    }
}
