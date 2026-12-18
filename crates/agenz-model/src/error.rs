//! Error types shared across crates.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::ids::StepId;
use crate::types::TypeErr;

/// The kind of a run failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// Expression or template evaluation failed.
    Eval,
    /// A host callback failed.
    Host,
    /// A model call failed after retries and fallbacks.
    Gateway,
    /// A step, tool, ask or run timeout.
    Timeout,
    /// `max_steps` or `timeout` with `on_limit: fail`, or `max_runs` with `on_max: fail`.
    Limit,
    /// A `check:` rule failed before the step ran.
    Check,
    Cancelled,
    /// A host or model result did not match its declared type.
    InvalidOutput,
    InvalidAnswer,
    /// A write did not type-check.
    State,
    Store,
    Internal,
}

/// Why a run failed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("{kind:?}{}: {message}", step.as_ref().map(|s| format!(" in step `{s}`")).unwrap_or_default())]
pub struct RunError {
    pub kind: ErrorKind,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<StepId>,
}

impl RunError {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        RunError { kind, message: message.into(), step: None }
    }
    pub fn in_step(mut self, step: &StepId) -> Self {
        if self.step.is_none() {
            self.step = Some(step.clone());
        }
        self
    }
}

/// Evaluation errors.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum EvalError {
    /// Reading an unset field, a missing key or a missing variable.
    #[error("missing value: {0}")]
    Missing(String),
    #[error("type error: {0}")]
    Type(String),
    #[error("division by zero")]
    DivisionByZero,
    #[error("integer overflow")]
    Overflow,
    #[error("index {index} out of range (size {size})")]
    Index { index: i64, size: usize },
    #[error("{name}: {message}")]
    Function { name: String, message: String },
    #[error("template: {0}")]
    Template(String),
}

impl From<EvalError> for RunError {
    fn from(e: EvalError) -> Self {
        RunError::new(ErrorKind::Eval, e.to_string())
    }
}

/// Failures of host callbacks.
#[derive(Clone, Debug, PartialEq, thiserror::Error, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostError {
    #[error("{what} `{name}` is not registered")]
    NotRegistered { what: String, name: String },
    #[error("invalid output from {what} `{name}`: {error}")]
    InvalidOutput { what: String, name: String, error: TypeErr },
    #[error("{message}")]
    Failed { message: String },
    #[error("cancelled")]
    Cancelled,
    #[error("timed out")]
    Timeout,
}

impl HostError {
    pub fn failed(message: impl Into<String>) -> Self {
        HostError::Failed { message: message.into() }
    }
}

impl From<HostError> for RunError {
    fn from(e: HostError) -> Self {
        let kind = match &e {
            HostError::InvalidOutput { .. } => ErrorKind::InvalidOutput,
            HostError::Cancelled => ErrorKind::Cancelled,
            HostError::Timeout => ErrorKind::Timeout,
            _ => ErrorKind::Host,
        };
        RunError::new(kind, e.to_string())
    }
}

/// Failures of model calls.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum GatewayError {
    #[error("model call timed out")]
    Timeout,
    #[error("rate limited (429){}: {message}", retry_after.map(|d| format!(", retry after {}ms", d.as_millis())).unwrap_or_default())]
    RateLimited { retry_after: Option<Duration>, message: String },
    #[error("server error {status}: {message}")]
    Server { status: u16, retry_after: Option<Duration>, message: String },
    #[error("request rejected {status}: {message}")]
    Client { status: u16, message: String },
    #[error("connection error: {0}")]
    Connection(String),
    #[error("could not decode the response: {0}")]
    Decode(String),
    #[error("unsupported: {0}")]
    Unsupported(String),
    #[error("configuration: {0}")]
    Config(String),
    #[error("cancelled")]
    Cancelled,
}

impl GatewayError {
    /// Retry on timeout, 429, 5xx and connection errors; never on other 4xx.
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            GatewayError::Timeout
                | GatewayError::RateLimited { .. }
                | GatewayError::Server { .. }
                | GatewayError::Connection(_)
        )
    }
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            GatewayError::RateLimited { retry_after, .. } | GatewayError::Server { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
    /// Map an HTTP status to an error.
    pub fn from_status(status: u16, retry_after: Option<Duration>, message: impl Into<String>) -> Self {
        let message = message.into();
        match status {
            429 => GatewayError::RateLimited { retry_after, message },
            500..=599 => GatewayError::Server { status, retry_after, message },
            408 => GatewayError::Timeout,
            _ => GatewayError::Client { status, message },
        }
    }
}

impl From<GatewayError> for RunError {
    fn from(e: GatewayError) -> Self {
        let kind = match e {
            GatewayError::Cancelled => ErrorKind::Cancelled,
            _ => ErrorKind::Gateway,
        };
        RunError::new(kind, e.to_string())
    }
}

/// Checkpoint store failures.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum StoreError {
    /// Compare-and-set failed: another worker saved first.
    #[error("checkpoint conflict: expected version {expected:?}, found {actual:?}")]
    Conflict { expected: Option<u64>, actual: Option<u64> },
    #[error("store I/O: {0}")]
    Io(String),
    #[error("corrupt checkpoint: {0}")]
    Corrupt(String),
}

impl From<StoreError> for RunError {
    fn from(e: StoreError) -> Self {
        RunError::new(ErrorKind::Store, e.to_string())
    }
}
