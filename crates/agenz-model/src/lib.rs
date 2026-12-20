//! Agenz domain model: plain data shared by every crate.
//!
//! Ids and durations, value types and reducer laws, the compiled `Program`, the
//! normalized chat shapes, human-input requests, events, results, checkpoints, errors
//! and diagnostics. No I/O, no async.

pub mod ask;
pub mod chat;
pub mod checkpoint;
pub mod diag;
pub mod duration;
pub mod error;
pub mod event;
pub mod ids;
pub mod json;
pub mod meta;
pub mod patch;
pub mod program;
pub mod ready;
pub mod reducer;
pub mod result;
pub mod schema;
pub mod types;

pub use ask::{AskKind, AskRequest, Choice, Hook, SayRequest};
pub use chat::{Caps, ChatRequest, ChatResponse, Finish, Message, Part, ResponseFormat, Role, ToolSpec, Usage};
pub use checkpoint::{AgentRef, Branch, Checkpoint, MAIN_THREAD, Thread, ThreadStatus};
pub use diag::{DiagCode, Diagnostic, Level, LoadErrors, Span};
pub use duration::Dur;
pub use error::{ErrorKind, EvalError, GatewayError, HostError, RunError, StoreError};
pub use event::{Event, EventEnvelope};
pub use ids::{AskId, Digest, RunId, StepId};
pub use meta::{Combine, Meta, MetaSpec, lift_meta};
pub use patch::{StatePatch, Write};
pub use program::*;
pub use reducer::{FieldType, NumTy};
pub use result::{RunMeta, RunResult, RunStatus};
pub use types::{RecordTy, SumTy, Ty, TypeDef, TypeErr, TypeTable};

/// Re-exported so crates can name JSON values through the model.
pub use serde_json::{Map, Value, json};

/// Re-exported: `Program` and friends expose ordered maps.
pub use indexmap::{IndexMap, IndexSet};

/// Reserved names a state field may not use.
pub const RESERVED_NAMES: &[&str] = &["input", "output", "context", "run", "env", "result", "end"];

/// The spec version this model implements.
pub const SPEC_VERSION: u32 = 1;

/// What a run is started with: the text `$input` and the app's facts, `$context`.
#[derive(Clone, Debug, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct RunInput {
    pub input: String,
    #[serde(default)]
    pub context: Map<String, Value>,
}

impl RunInput {
    /// A run of `input` with no context.
    pub fn new(input: impl Into<String>) -> Self {
        RunInput { input: input.into(), context: Map::new() }
    }

    /// The same run with `context` as `$context`.
    pub fn with_context(mut self, context: Map<String, Value>) -> Self {
        self.context = context;
        self
    }
}

impl From<&str> for RunInput {
    fn from(s: &str) -> Self {
        RunInput::new(s)
    }
}

impl From<String> for RunInput {
    fn from(s: String) -> Self {
        RunInput::new(s)
    }
}
