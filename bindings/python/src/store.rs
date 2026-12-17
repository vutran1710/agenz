//! `PyStore`: a checkpoint store implemented by a Python object
//! (`agent(..., checkpoints=MyStore())`).
//!
//! Protocol (each method may be sync or `async`):
//! - `load(run_id: str) -> dict | None`: the latest checkpoint.
//! - `save(checkpoint: dict, expected: int | None) -> bool | None`: compare-and-set on
//!   `checkpoint["version"]`; store it only if the stored version equals `expected`
//!   (`None`: the run must not exist yet). Return `False` on a version mismatch.
//! - `purge(before_ms: int) -> int` (optional): delete terminal runs last updated
//!   before `before_ms`; return how many.
//! - `list(filter: dict) -> list[dict]` (optional): run summaries, newest first.
//!
//! Async methods run on the event loop of the run they are about (or, for `purge` and
//! `list`, the most recently bound loop).

use std::sync::Arc;

use agenz::model::{Checkpoint, RunId, StoreError, Value};
use agenz::ports::{CheckpointStore, RunFilter, RunSummary, async_trait};
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;

use crate::host::PyHost;
use crate::invoke::{Args, CallError, Callback, call};

pub(crate) struct PyStore {
    load: Arc<Py<PyAny>>,
    save: Arc<Py<PyAny>>,
    purge: Option<Arc<Py<PyAny>>>,
    list: Option<Arc<Py<PyAny>>>,
    host: Arc<PyHost>,
}

fn method(obj: &Bound<'_, PyAny>, name: &str) -> PyResult<Option<Arc<Py<PyAny>>>> {
    match obj.getattr_opt(name)? {
        Some(m) if m.is_callable() => Ok(Some(Arc::new(m.unbind()))),
        _ => Ok(None),
    }
}

impl PyStore {
    pub fn new(obj: &Bound<'_, PyAny>, host: Arc<PyHost>) -> PyResult<Self> {
        let need = |n: &str| -> PyResult<Arc<Py<PyAny>>> {
            method(obj, n)?.ok_or_else(|| {
                PyTypeError::new_err(format!(
                    "checkpoints must be a store URI (str) or an object with load() and save() methods; \
                     {} has no `{n}`",
                    obj.get_type().name().map(|n| n.to_string()).unwrap_or_default()
                ))
            })
        };
        Ok(PyStore {
            load: need("load")?,
            save: need("save")?,
            purge: method(obj, "purge")?,
            list: method(obj, "list")?,
            host,
        })
    }
}

fn store_error(what: &str, e: CallError) -> StoreError {
    match e {
        CallError::Cancelled => StoreError::Io(format!("store {what} was cancelled")),
        CallError::Raised(r) => StoreError::Io(format!("store {what} raised {}", r.message)),
        CallError::Invalid(m) => StoreError::Corrupt(format!("store {what} returned {m}")),
        CallError::Internal(m) => StoreError::Io(format!("store {what}: {m}")),
    }
}

fn to_json(v: &Bound<'_, PyAny>) -> Result<Value, String> {
    pythonize::depythonize::<Value>(v).map_err(|e| format!("a value that is not JSON: {e}"))
}

fn to_checkpoint(v: &Bound<'_, PyAny>) -> Result<Option<Checkpoint>, String> {
    match to_json(v)? {
        Value::Null => Ok(None),
        j => serde_json::from_value(j).map(Some).map_err(|e| format!("an invalid checkpoint: {e}")),
    }
}

/// `False` means a version conflict; anything else (None, True) is success.
fn to_saved(v: &Bound<'_, PyAny>) -> Result<bool, String> {
    if v.is_none() {
        return Ok(true);
    }
    v.extract::<bool>().map_err(|_| "something other than a bool or None".to_string())
}

fn to_count(v: &Bound<'_, PyAny>) -> Result<u64, String> {
    if v.is_none() {
        return Ok(0);
    }
    v.extract::<u64>().map_err(|_| "something other than a non-negative int".to_string())
}

fn to_summaries(v: &Bound<'_, PyAny>) -> Result<Vec<RunSummary>, String> {
    pythonize::depythonize::<Vec<RunSummary>>(v).map_err(|e| format!("invalid run summaries: {e}"))
}

#[async_trait]
impl CheckpointStore for PyStore {
    async fn load(&self, run: RunId) -> Result<Option<Checkpoint>, StoreError> {
        let args = Args::One(Value::String(run.to_string()));
        call(Callback::plain(self.load.clone()), args, self.host.store_locals(Some(run)), None, to_checkpoint)
            .await
            .map_err(|e| store_error("load", e))
    }

    async fn save(&self, cp: &Checkpoint, expected: Option<u64>) -> Result<(), StoreError> {
        let doc = serde_json::to_value(cp).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        let args = Args::Many(vec![doc, expected.map(Value::from).unwrap_or(Value::Null)]);
        let ok =
            call(Callback::plain(self.save.clone()), args, self.host.store_locals(Some(cp.run_id)), None, to_saved)
                .await
                .map_err(|e| store_error("save", e))?;
        if ok { Ok(()) } else { Err(StoreError::Conflict { expected, actual: None }) }
    }

    async fn purge(&self, before_ms: u64) -> Result<u64, StoreError> {
        let Some(f) = &self.purge else { return Ok(0) };
        call(
            Callback::plain(f.clone()),
            Args::One(Value::from(before_ms)),
            self.host.store_locals(None),
            None,
            to_count,
        )
        .await
        .map_err(|e| store_error("purge", e))
    }

    async fn list(&self, filter: &RunFilter) -> Result<Vec<RunSummary>, StoreError> {
        let Some(f) = &self.list else { return Ok(vec![]) };
        let arg = serde_json::to_value(filter).map_err(|e| StoreError::Corrupt(e.to_string()))?;
        call(Callback::plain(f.clone()), Args::One(arg), self.host.store_locals(None), None, to_summaries)
            .await
            .map_err(|e| store_error("list", e))
    }
}
