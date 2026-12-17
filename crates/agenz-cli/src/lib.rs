//! The `agenz` command-line interface.
//!
//! `cmd` holds one module per subcommand; `cli_hook` is the terminal `ask` hook;
//! `codegen` generates host types; `output` renders diagnostics and results.

pub mod cli_hook;
pub mod cmd;
pub mod codegen;
pub mod output;
pub mod telemetry;
