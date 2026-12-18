//! Agenz TypeScript binding: the napi-rs addon behind the `agenz` npm package.
//!
//! The addon is internal. The public API is the TypeScript wrapper in `src-ts/`
//! (`index.d.ts` documents it). Everything crossing the boundary is a JSON string, so
//! the wrapper owns the JavaScript-side shapes (camelCase, `Defer`, `AbortSignal`) and
//! this crate owns the runtime:
//!
//! - [`agent::NativeAgent`] wraps [`agenz::Agent`]. It loads the file when created
//!   and builds the registered agent when the wrapper seals it (D-20).
//! - [`bridge::JsHost`] implements [`agenz::Host`] as a callback table: each call goes
//!   to one JavaScript dispatcher through a napi `ThreadsafeFunction`, and the answer
//!   comes back through [`complete_call`].
//! - [`channel::NodeChannel`] implements [`agenz::HumanChannel`] for each channel kind
//!   a JavaScript plugin serves, through the same dispatcher.
//! - [`stream::NativeRunStream`] exposes [`agenz::RunStream`] as a pull iterator.
//! - [`testing::run_tests`] runs the conformance format through [`agenz::testing`].
//!
//! The core runs on napi's Tokio runtime (`tokio_rt`), a multi-threaded runtime owned by
//! the addon.

mod agent;
mod bridge;
mod channel;
mod errors;
mod stream;
mod testing;

use napi_derive::napi;

pub use agent::{CancelToken, NativeAgent};
pub use stream::NativeRunStream;
pub use testing::run_tests;

/// Deliver the answer of a host callback (`response` is the wrapper's JSON envelope).
/// Answers for calls that were cancelled or abandoned are ignored.
#[napi]
pub fn complete_call(id: i64, response: String) {
    bridge::complete(id, response);
}

/// `agentSwarm` is reserved for v2.
#[napi]
pub fn agent_swarm() -> napi::Result<()> {
    match agenz::agent_swarm() {
        Ok(()) => Ok(()),
        Err(m) => Err(errors::raise("NotImplemented", m, serde_json::Map::new())),
    }
}
