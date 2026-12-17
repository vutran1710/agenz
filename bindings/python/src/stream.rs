//! `EventStream`: the events of one run (the facade's `RunStream`), read one awaitable
//! at a time.

use std::sync::Arc;

use agenz::model::Event;
use agenz::{CancellationToken, EventEnvelope, RunId, RunStream};
use futures::StreamExt;
use pyo3::prelude::*;
use tokio::sync::Mutex;

use crate::agent::{CancelOnDrop, Out};
use crate::errors::Failure;

struct Inner {
    stream: Option<RunStream>,
    done: bool,
}

/// Events of a run, in order; the last is `run_ended`.
///
/// `next()` resolves to the next event dict, or None after the last. Cancelling the task
/// awaiting `next()` cancels the run; dropping the stream does not.
#[pyclass(module = "agenz._native", name = "EventStream")]
pub(crate) struct EventStream {
    run_id: RunId,
    cancel: CancellationToken,
    inner: Arc<Mutex<Inner>>,
}

impl EventStream {
    /// `cancel` is the run's token (the one given in its `RunOptions`).
    pub fn new(stream: RunStream, cancel: CancellationToken) -> Self {
        let run_id = stream.run_id();
        EventStream { run_id, cancel, inner: Arc::new(Mutex::new(Inner { stream: Some(stream), done: false })) }
    }
}

async fn next_event(g: &mut Inner) -> Result<Option<EventEnvelope>, Failure> {
    if g.done {
        return Ok(None);
    }
    let Some(stream) = g.stream.as_mut() else { return Ok(None) };
    match stream.next().await {
        Some(ev) => {
            if matches!(ev.event, Event::RunEnded { .. }) {
                g.done = true;
            }
            Ok(Some(ev))
        }
        None => {
            // The run ended without `run_ended`: it could not start (or resume).
            g.done = true;
            match g.stream.take() {
                None => Ok(None),
                Some(s) => s.result().await.map(|_| None).map_err(Failure::from),
            }
        }
    }
}

#[pymethods]
impl EventStream {
    #[getter]
    fn run_id(&self) -> String {
        self.run_id.to_string()
    }

    /// Resolves to the next event dict, or None after `run_ended`.
    fn next<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let inner = self.inner.clone();
        let token = self.cancel.clone();
        pyo3_async_runtimes::tokio::future_into_py(py, async move {
            let guard = CancelOnDrop::new(token);
            let r = {
                let mut g = inner.lock().await;
                next_event(&mut g).await
            };
            guard.disarm();
            Ok(Out(r))
        })
    }

    /// Cancel the run. It stops at its next await point and ends `stopped`.
    fn cancel(&self) {
        self.cancel.cancel();
    }

    fn __repr__(&self) -> String {
        format!("EventStream(run_id={:?})", self.run_id.to_string())
    }
}
