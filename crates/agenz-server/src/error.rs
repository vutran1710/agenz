//! Errors that stop the server from starting or serving.

use std::fmt;
use std::path::PathBuf;

/// One agent file the server cannot serve.
#[derive(Clone, Debug, PartialEq)]
pub struct AgentProblem {
    /// The agent file, or the `agents[].path` pattern when nothing matched it.
    pub path: PathBuf,
    pub message: String,
}

impl fmt::Display for AgentProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let msg = self.message.trim_end();
        if msg.contains('\n') {
            write!(f, "{}:\n  {}", self.path.display(), msg.replace('\n', "\n  "))
        } else {
            write!(f, "{}: {}", self.path.display(), msg)
        }
    }
}

/// Why the server could not start or stopped with an error.
#[derive(Debug, thiserror::Error)]
pub enum ServerError {
    /// The server config is invalid (YAML, unknown keys, `$env` references, values).
    #[error("server config: {0}")]
    Config(String),
    /// One or more agents cannot be served; every problem is listed.
    #[error("{}", list_agents(.0))]
    Agents(Vec<AgentProblem>),
    /// The checkpoint store could not be opened.
    #[error("checkpoint store: {0}")]
    Store(String),
    /// Reading the config, binding the listener or serving failed.
    #[error("{0}")]
    Io(String),
}

fn list_agents(problems: &[AgentProblem]) -> String {
    let mut s = format!("{} agent problem(s) prevent the server from starting:", problems.len());
    for p in problems {
        s.push_str("\n- ");
        s.push_str(&p.to_string());
    }
    s
}
