//! The `agenz` command-line interface.
//!
//! `cmd` holds one module per subcommand; `terminal` answers asks in the terminal;
//! `codegen` generates host types; `output` renders diagnostics and results.

pub mod cmd;
pub mod codegen;
pub mod explain;
pub mod output;
pub mod telemetry;
pub mod terminal;
