//! Python exception types and the mapping from facade errors.
//!
//! Every exception derives from `AgentError`. Structured details (missing names, load
//! diagnostics, the ask key of an invalid answer) are set as attributes on the instance,
//! so they are built while attached to the interpreter: on the calling thread for sync
//! methods, and in the result conversion of an awaitable for async ones.

use agenz::model::LoadErrors;
use agenz::{AgentError as CoreError, EngineError, RegistrationError as CoreRegistration};
use pyo3::create_exception;
use pyo3::exceptions::PyException;
use pyo3::prelude::*;
use pyo3::types::PyList;

create_exception!(agenz, AgentError, PyException, "Base class of every Agenz error.");
create_exception!(
    agenz,
    LoadError,
    AgentError,
    "The agent file could not be read or failed to load. `diagnostics` lists every problem."
);
create_exception!(
    agenz,
    RegistrationError,
    AgentError,
    "The host does not provide what the agent needs, or answers for people the agent does not \
     declare: see `missing_tools`, `missing_handlers`, `missing_adapters`, `missing_channels`, \
     `unknown_humans` and `signature_conflicts`."
);
create_exception!(agenz, ConfigError, AgentError, "Invalid configuration (checkpoint store, environment).");
create_exception!(agenz, InvalidInputError, AgentError, "The run input does not match the agent's declared inputs.");
create_exception!(
    agenz,
    InvalidAnswerError,
    AgentError,
    "An answer passed to `resume` was rejected; `key` names the ask. The run stays paused."
);
create_exception!(agenz, RunNotFoundError, AgentError, "No run with this id is known to this agent's store.");
create_exception!(agenz, NotPausedError, AgentError, "The run cannot be resumed because it is not paused.");
create_exception!(
    agenz,
    IncompatibleCheckpointError,
    AgentError,
    "The checkpoint was written by a different version of the agent."
);
create_exception!(agenz, CheckpointStoreError, AgentError, "The checkpoint store failed.");

/// Registration failures found by the binding itself, on top of the facade's check.
#[derive(Clone, Debug, Default)]
pub(crate) struct Registration {
    pub core: CoreRegistration,
    /// Tool signatures that cannot accept the contract's input.
    pub signature_conflicts: Vec<String>,
}

impl Registration {
    fn message(&self) -> String {
        let mut m = self.core.to_string();
        if !self.signature_conflicts.is_empty() {
            m.push_str("\n  tool signatures that conflict with their contract:");
            for c in &self.signature_conflicts {
                m.push_str("\n    ");
                m.push_str(c);
            }
        }
        m
    }
}

/// Anything a native method can fail with, convertible once attached.
pub(crate) enum Failure {
    Core(CoreError),
    Registration(Registration),
    Py(PyErr),
}

impl From<CoreError> for Failure {
    fn from(e: CoreError) -> Self {
        match e {
            CoreError::Registration(r) => Failure::Registration(Registration { core: *r, signature_conflicts: vec![] }),
            other => Failure::Core(other),
        }
    }
}

impl From<PyErr> for Failure {
    fn from(e: PyErr) -> Self {
        Failure::Py(e)
    }
}

impl Failure {
    pub fn into_pyerr(self, py: Python<'_>) -> PyErr {
        match self {
            Failure::Core(e) => core_error(py, e),
            Failure::Registration(r) => registration_error(py, &r),
            Failure::Py(e) => e,
        }
    }
}

fn with_attrs(py: Python<'_>, err: PyErr, attrs: &[(&str, Bound<'_, PyAny>)]) -> PyErr {
    let value = err.value(py);
    for (k, v) in attrs {
        if let Err(e) = value.setattr(*k, v) {
            return e;
        }
    }
    err
}

fn strings<'py>(py: Python<'py>, v: &[String]) -> Bound<'py, PyAny> {
    match PyList::new(py, v) {
        Ok(l) => l.into_any(),
        Err(_) => PyList::empty(py).into_any(),
    }
}

fn load_error(py: Python<'_>, e: &LoadErrors) -> PyErr {
    let diags = pythonize::pythonize(py, &e.diagnostics).unwrap_or_else(|_| PyList::empty(py).into_any());
    with_attrs(py, LoadError::new_err(e.to_string()), &[("diagnostics", diags)])
}

pub(crate) fn registration_error(py: Python<'_>, r: &Registration) -> PyErr {
    let c = &r.core;
    let attrs = [
        ("agent", c.agent.clone().into_pyobject(py).map(|s| s.into_any()).unwrap_or_else(|_| py.None().into_bound(py))),
        ("missing_tools", strings(py, &c.missing_tools)),
        ("missing_handlers", strings(py, &c.missing_handlers)),
        ("missing_adapters", strings(py, &c.missing_adapters)),
        ("missing_channels", strings(py, &c.missing_channels)),
        ("unknown_humans", strings(py, &c.unknown_humans)),
        ("signature_conflicts", strings(py, &r.signature_conflicts)),
    ];
    with_attrs(py, RegistrationError::new_err(r.message()), &attrs)
}

fn str_attr<'py>(py: Python<'py>, s: String) -> Bound<'py, PyAny> {
    s.into_pyobject(py).map(|s| s.into_any()).unwrap_or_else(|_| py.None().into_bound(py))
}

pub(crate) fn core_error(py: Python<'_>, e: CoreError) -> PyErr {
    match e {
        CoreError::Io(m) => with_attrs(py, LoadError::new_err(m), &[("diagnostics", PyList::empty(py).into_any())]),
        CoreError::Load(errs) => load_error(py, &errs),
        CoreError::Registration(r) => registration_error(py, &Registration { core: *r, signature_conflicts: vec![] }),
        CoreError::Config(m) => ConfigError::new_err(m),
        CoreError::Engine(e) => engine_error(py, e),
    }
}

fn engine_error(py: Python<'_>, e: EngineError) -> PyErr {
    let msg = e.to_string();
    match e {
        EngineError::InvalidInput(_) => InvalidInputError::new_err(msg),
        EngineError::UnknownRun(id) => {
            with_attrs(py, RunNotFoundError::new_err(msg), &[("run_id", str_attr(py, id.to_string()))])
        }
        EngineError::WrongAgent(id, _) => {
            with_attrs(py, RunNotFoundError::new_err(msg), &[("run_id", str_attr(py, id.to_string()))])
        }
        EngineError::NotPaused { run_id, status } => with_attrs(
            py,
            NotPausedError::new_err(msg),
            &[("run_id", str_attr(py, run_id.to_string())), ("status", str_attr(py, status))],
        ),
        EngineError::InvalidAnswer { key, .. } => {
            with_attrs(py, InvalidAnswerError::new_err(msg), &[("key", str_attr(py, key))])
        }
        EngineError::IncompatibleCheckpoint(_) => IncompatibleCheckpointError::new_err(msg),
        EngineError::Store(_) => CheckpointStoreError::new_err(msg),
    }
}

pub(crate) fn add_to_module(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    m.add("AgentError", py.get_type::<AgentError>())?;
    m.add("LoadError", py.get_type::<LoadError>())?;
    m.add("RegistrationError", py.get_type::<RegistrationError>())?;
    m.add("ConfigError", py.get_type::<ConfigError>())?;
    m.add("InvalidInputError", py.get_type::<InvalidInputError>())?;
    m.add("InvalidAnswerError", py.get_type::<InvalidAnswerError>())?;
    m.add("RunNotFoundError", py.get_type::<RunNotFoundError>())?;
    m.add("NotPausedError", py.get_type::<NotPausedError>())?;
    m.add("IncompatibleCheckpointError", py.get_type::<IncompatibleCheckpointError>())?;
    m.add("CheckpointStoreError", py.get_type::<CheckpointStoreError>())?;
    Ok(())
}
