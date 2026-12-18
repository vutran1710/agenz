//! Local programs: `command` tools and MCP servers started with `command`.
//!
//! A program is started with no shell, from an argv list. Paths are relative to the
//! agent's folder: the program when it has a `/` in it (a bare name is looked up on
//! `PATH`), and `cwd` (default: the folder itself). The environment is cleared; the
//! program gets `PATH` and the variables listed in `env`, nothing else. `PATH` is the
//! agent environment's, or the process's when that has none.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use agenz_model::{HostError, Map, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};

use crate::retry::Failure;

/// Looks up an environment variable (the process environment by default).
pub type EnvLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The process environment.
pub(crate) fn process_env() -> EnvLookup {
    Arc::new(|k| std::env::var(k).ok())
}

/// Variables every program gets, besides the listed ones: `PATH`, so programs are found
/// by name and `#!/usr/bin/env` scripts run (and on Windows `SYSTEMROOT`, without which
/// many programs cannot start). They say how programs start, not how the agent is
/// configured: when the agent's environment does not set one (an app passed only its
/// own variables), the process's value is used.
pub const ALWAYS_PASSED: &[&str] = if cfg!(windows) { &["PATH", "SYSTEMROOT"] } else { &["PATH"] };

/// The most a `command` tool may print on stdout.
pub const MAX_OUTPUT: usize = 16 * 1024 * 1024;
/// How much of stderr is kept for error messages (the end of it).
const STDERR_KEPT: usize = 8 * 1024;

/// A program to start: argv, working directory and the variables passed to it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct CommandSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<String>,
}

impl CommandSpec {
    /// Read `command`, `cwd` and `env` from `o`. `folder` is absolute. Every problem goes
    /// to `errors`.
    pub fn parse(o: &Map<String, Value>, folder: &Path, errors: &mut Vec<String>) -> Option<CommandSpec> {
        let before = errors.len();
        let argv: Vec<String> = match o.get("command") {
            Some(Value::Array(items)) if !items.is_empty() => {
                let strings: Vec<String> = items.iter().filter_map(|v| v.as_str().map(str::to_string)).collect();
                if strings.len() != items.len() {
                    errors.push("`command` must be a list of strings: [program, arg, ...]".into());
                }
                strings
            }
            Some(Value::String(s)) if !s.trim().is_empty() && !s.contains(char::is_whitespace) => vec![s.clone()],
            Some(Value::String(s)) if !s.trim().is_empty() => {
                errors.push(format!("`command` runs no shell: write `{s}` as a list, [program, arg, ...]",));
                vec![]
            }
            Some(_) => {
                errors.push("`command` must be a non-empty list: [program, arg, ...]".into());
                vec![]
            }
            None => {
                errors.push("`command` is required".into());
                vec![]
            }
        };
        let cwd = match o.get("cwd") {
            None => folder.to_path_buf(),
            Some(Value::String(c)) => {
                let p = folder.join(c);
                if !p.is_dir() {
                    errors.push(format!("`cwd`: `{c}` is not a directory (paths are relative to the agent's folder)"));
                }
                p
            }
            Some(_) => {
                errors.push("`cwd` must be a path".into());
                folder.to_path_buf()
            }
        };
        let env = match o.get("env") {
            None => vec![],
            Some(Value::Array(items)) => {
                let mut names = vec![];
                for v in items {
                    match v.as_str() {
                        Some(n) if !n.is_empty() && !n.contains('=') => names.push(n.to_string()),
                        _ => errors.push(format!("`env` lists variable names; `{v}` is not one")),
                    }
                }
                names
            }
            Some(_) => {
                errors.push("`env` must be a list of variable names".into());
                vec![]
            }
        };
        let (first, rest) = argv.split_first()?;
        // A path is the agent folder's; a bare name is looked up on PATH.
        let program = if first.contains('/') || first.contains(std::path::MAIN_SEPARATOR) {
            let p = folder.join(first);
            if !p.is_file() {
                errors.push(format!("`{first}` does not exist (paths are relative to the agent's folder)"));
            }
            p
        } else {
            PathBuf::from(first)
        };
        if errors.len() > before {
            return None;
        }
        Some(CommandSpec { program, args: rest.to_vec(), cwd, env })
    }

    /// How the program is named in messages.
    pub fn label(&self) -> String {
        self.program.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// The command, with stdin, stdout and stderr piped. The process is killed when the
    /// returned child is dropped.
    pub fn command(&self, env: &EnvLookup) -> tokio::process::Command {
        let mut c = tokio::process::Command::new(&self.program);
        c.args(&self.args)
            .current_dir(&self.cwd)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let always = ALWAYS_PASSED.iter().map(|&name| (name, env(name).or_else(|| std::env::var(name).ok())));
        let listed = self.env.iter().map(|name| (name.as_str(), env(name)));
        for (name, value) in always.chain(listed) {
            match value {
                Some(v) => {
                    c.env(name, v);
                }
                None => tracing::debug!(program = %self.label(), var = name, "variable not set; not passed"),
            }
        }
        c
    }

    /// Run the program once: `input` as JSON on stdin, stdout as the result.
    ///
    /// A start failure or oversized output is final; a non-zero exit is worth another
    /// attempt (the tool's `retries` opt in). Dropping the future kills the program.
    pub async fn run(&self, env: &EnvLookup, input: &Value, what: &str) -> Result<Value, Failure> {
        let mut child = self.command(env).spawn().map_err(|e| {
            Failure::Final(HostError::failed(format!("{what}: cannot start `{}`: {e}", self.program.display())))
        })?;
        let (Some(mut stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(Failure::Final(HostError::failed(format!("{what}: no pipes to the program"))));
        };
        let bytes = serde_json::to_vec(input).unwrap_or_default();
        let write = async move {
            // A program that does not read its input closes the pipe early: not an error.
            if let Err(e) = stdin.write_all(&bytes).await {
                tracing::debug!(error = %e, "the program did not read its input");
            }
            drop(stdin);
        };
        let (_, out, err) = tokio::join!(write, read_capped(stdout, MAX_OUTPUT), read_tail(stderr, STDERR_KEPT));
        let status = child.wait().await.map_err(|e| Failure::Retry(HostError::failed(format!("{what}: {e}"))))?;
        let out = out.map_err(|e| Failure::Final(HostError::failed(format!("{what}: {e}"))))?;
        let err = String::from_utf8_lossy(&err.unwrap_or_default()).trim().to_string();
        if !status.success() {
            let how = match status.code() {
                Some(code) => format!("exited with status {code}"),
                None => "was killed by a signal".to_string(),
            };
            let msg = if err.is_empty() { format!("{what}: {how}") } else { format!("{what}: {how}: {err}") };
            return Err(Failure::Retry(HostError::failed(msg)));
        }
        if !err.is_empty() {
            tracing::debug!(what, stderr = %err, "the program wrote to stderr");
        }
        Ok(output_value(&out))
    }
}

/// stdout as a result: JSON when it parses, else the text without its final newline;
/// nothing (or only whitespace) is `null`.
pub(crate) fn output_value(out: &[u8]) -> Value {
    let text = String::from_utf8_lossy(out);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Value::Null;
    }
    serde_json::from_str(trimmed).unwrap_or_else(|_| Value::String(text.trim_end_matches(['\n', '\r']).to_string()))
}

/// Read everything, failing past `limit` bytes.
async fn read_capped(r: impl AsyncRead + Unpin, limit: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    r.take(limit as u64 + 1).read_to_end(&mut out).await.map_err(|e| format!("reading the output: {e}"))?;
    if out.len() > limit {
        return Err(format!("the output is larger than {} MiB", limit / (1024 * 1024)));
    }
    Ok(out)
}

/// Read everything, keeping the last `keep` bytes.
async fn read_tail(mut r: impl AsyncRead + Unpin, keep: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = r.read(&mut buf).await.map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n]);
        if out.len() > 2 * keep {
            out.drain(..out.len() - keep);
        }
    }
    if out.len() > keep {
        out.drain(..out.len() - keep);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::json_object(b"{\"a\": 1}\n", serde_json::json!({"a": 1}))]
    #[case::json_number(b"42", serde_json::json!(42))]
    #[case::text_without_final_newline(b"hello world\n", serde_json::json!("hello world"))]
    #[case::text_keeps_inner_lines(b"a\nb\r\n", serde_json::json!("a\nb"))]
    #[case::empty_is_null(b"", Value::Null)]
    #[case::blank_is_null(b" \n", Value::Null)]
    fn outputs(#[case] out: &[u8], #[case] want: Value) {
        assert_eq!(output_value(out), want);
    }
}
