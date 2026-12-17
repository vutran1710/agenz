//! `NativeRunStream`: a run's events as a pull iterator for the wrapper's async
//! generator.
//!
//! The stream sits behind a short-lived lock taken per poll, never across an await, so
//! `cancel` works while a `next` is pending.

use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::Poll;

use agenz::RunStream;
use futures::Stream;
use napi_derive::napi;

use crate::errors::{agent_error, internal, to_json};

#[napi]
pub struct NativeRunStream {
    run_id: String,
    inner: Arc<Mutex<Option<RunStream>>>,
}

impl NativeRunStream {
    pub fn new(s: RunStream) -> Self {
        NativeRunStream { run_id: s.run_id().to_string(), inner: Arc::new(Mutex::new(Some(s))) }
    }
}

#[napi]
impl NativeRunStream {
    #[napi(getter)]
    pub fn run_id(&self) -> String {
        self.run_id.clone()
    }

    /// The next event (JSON), or null after the last one (`run_ended`).
    #[napi]
    pub async fn next(&self) -> napi::Result<Option<String>> {
        let inner = self.inner.clone();
        let ev = futures::future::poll_fn(move |cx| {
            let Ok(mut g) = inner.lock() else { return Poll::Ready(None) };
            match g.as_mut() {
                Some(s) => Pin::new(s).poll_next(cx),
                None => Poll::Ready(None),
            }
        })
        .await;
        ev.map(|e| to_json(&e)).transpose()
    }

    /// Cancel the run.
    #[napi]
    pub fn cancel(&self) {
        if let Ok(g) = self.inner.lock()
            && let Some(s) = g.as_ref()
        {
            s.cancel();
        }
    }

    /// Drain the remaining events and return the RunResult (JSON); throws when the run
    /// could not start.
    #[napi]
    pub async fn result(&self) -> napi::Result<String> {
        let s = self.inner.lock().map_err(|_| internal("stream lock poisoned"))?.take();
        let Some(s) = s else { return Err(internal("the stream's result was already taken")) };
        let r = s.result().await.map_err(agent_error)?;
        to_json(&r)
    }
}
