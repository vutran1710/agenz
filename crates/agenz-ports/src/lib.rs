//! Ports: the traits through which the engine reaches the outside world.
//!
//! Gateways implement [`LlmAdapter`], the host (or `agenz-tools` in server mode)
//! implements [`Host`], stores implement [`CheckpointStore`]. Every callback receives a
//! [`Cx`] with the run id, step, deadline, a cancellation token and trace context.

mod clock;
mod cx;
mod host;
mod llm;
mod store;

pub use clock::{Clock, SystemClock};
pub use cx::{Cx, TraceContext};
pub use host::{Host, HumanReply, NoHost, Registry, StateView, ToolSignature};
pub use llm::{LlmAdapter, TokenSink};
pub use store::{CheckpointStore, RunFilter, RunSummary};

pub use async_trait::async_trait;
pub use tokio_util::sync::CancellationToken;
