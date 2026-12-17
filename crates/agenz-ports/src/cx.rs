use std::time::Instant;

use agenz_model::{RunId, StepId};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

/// W3C trace context of the span a callback runs in.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceContext {
    /// 32 lowercase hex chars, or empty when tracing is off.
    pub trace_id: String,
    /// 16 lowercase hex chars, or empty when tracing is off.
    pub span_id: String,
}

impl TraceContext {
    /// The `traceparent` header value, if tracing is on.
    pub fn traceparent(&self) -> Option<String> {
        if self.trace_id.is_empty() || self.span_id.is_empty() {
            None
        } else {
            Some(format!("00-{}-{}-01", self.trace_id, self.span_id))
        }
    }
}

/// The context every host callback and adapter call receives.
#[derive(Clone, Debug)]
pub struct Cx {
    pub run_id: RunId,
    pub step: StepId,
    /// Branch index inside a `parallel` or `map`.
    pub branch: Option<u32>,
    /// Model attempt number (1-based) for adapter calls; 1 elsewhere.
    pub attempt: u32,
    /// When the operation must finish (monotonic).
    pub deadline: Option<Instant>,
    /// The same deadline as unix milliseconds, for bindings.
    pub deadline_ms: Option<u64>,
    /// Cancelled on timeout, run cancellation or a sibling failure.
    pub cancel: CancellationToken,
    pub trace: TraceContext,
}

impl Cx {
    pub fn new(run_id: RunId, step: StepId) -> Self {
        Cx {
            run_id,
            step,
            branch: None,
            attempt: 1,
            deadline: None,
            deadline_ms: None,
            cancel: CancellationToken::new(),
            trace: TraceContext::default(),
        }
    }

    /// Time left until the deadline (`None` = no deadline).
    pub fn remaining(&self) -> Option<std::time::Duration> {
        self.deadline.map(|d| d.saturating_duration_since(Instant::now()))
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }
}
