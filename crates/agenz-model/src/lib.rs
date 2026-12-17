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
pub mod patch;
pub mod program;
pub mod reducer;
pub mod result;
pub mod schema;
pub mod types;

pub use ask::{AskRequest, Choice};
pub use chat::{Caps, ChatRequest, ChatResponse, Finish, Message, Part, ResponseFormat, Role, ToolSpec, Usage};
pub use checkpoint::{AgentRef, BranchState, BranchStatus, Checkpoint, Cursor, ForkState, Frame};
pub use diag::{DiagCode, Diagnostic, Level, LoadErrors, Span};
pub use duration::Dur;
pub use error::{ErrorKind, EvalError, GatewayError, HostError, RunError, StoreError};
pub use event::{Event, EventEnvelope};
pub use ids::{AskId, AskKey, Digest, RunId, StepId};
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
pub const RESERVED_NAMES: &[&str] = &["input", "run", "env"];

/// The spec version this model implements.
pub const SPEC_VERSION: u32 = 1;
