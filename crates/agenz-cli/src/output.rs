//! Human and JSON output.

use std::io::IsTerminal;

use agenz::model::Level;
use agenz::{Diagnostic, Event, EventEnvelope, RunResult, RunStatus};
use serde_json::Value;

/// Whether to use ANSI colors on stderr.
pub fn color() -> bool {
    std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none()
}

fn paint(s: &str, code: &str) -> String {
    if color() { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() }
}

pub fn red(s: &str) -> String {
    paint(s, "31")
}
pub fn yellow(s: &str) -> String {
    paint(s, "33")
}
pub fn green(s: &str) -> String {
    paint(s, "32")
}
pub fn dim(s: &str) -> String {
    paint(s, "2")
}
pub fn bold(s: &str) -> String {
    paint(s, "1")
}

/// Render a diagnostic with a source excerpt:
///
/// ```text
/// support.agent.yaml:12:7: error[UnknownStep] steps.route.next.tech: ...
///    12 |       tech: tech_support
///       |             ^^^^^^^^^^^^
/// ```
pub fn render_diagnostic(file: &str, src: &str, d: &Diagnostic) -> String {
    let level = match d.level {
        Level::Error => red("error"),
        Level::Warning => yellow("warning"),
    };
    let mut out = String::new();
    let loc = match &d.span {
        Some(s) if s.is_known() => format!("{file}:{}:{}", s.line, s.col),
        _ => file.to_string(),
    };
    let at = if d.path.is_empty() { String::new() } else { format!(" {}", bold(&d.path)) };
    out.push_str(&format!("{loc}: {level}[{}]{at}: {}\n", d.code.as_str(), d.message));
    if let Some(s) = &d.span
        && s.is_known()
        && let Some(line) = src.lines().nth(s.line as usize - 1)
    {
        let n = s.line.to_string();
        let pad = " ".repeat(n.len());
        out.push_str(&dim(&format!(" {n} | ")));
        out.push_str(line);
        out.push('\n');
        let col = (s.col as usize).saturating_sub(1);
        let width = (s.len as usize).clamp(1, line.chars().count().saturating_sub(col).max(1));
        let caret = format!("{}{}", " ".repeat(col), "^".repeat(width));
        out.push_str(&dim(&format!(" {pad} | ")));
        out.push_str(&if d.level == Level::Error { red(&caret) } else { yellow(&caret) });
        out.push('\n');
    }
    out
}

/// One line per event for `agenz run` (stderr). Tokens are printed inline.
pub fn render_event(e: &EventEnvelope) -> Option<String> {
    let br = |b: &Option<u32>| b.map(|b| format!(" #{b}")).unwrap_or_default();
    Some(match &e.event {
        Event::RunStarted { run_id, agent } => dim(&format!("run {run_id} ({agent})")),
        Event::StepStarted { step, branch } => format!("{} {}{}", dim("▸"), bold(step.as_str()), br(branch)),
        Event::Token { text, .. } => return Some(format!("\x00{text}")),
        Event::ToolCalled { tool, error, .. } => match error {
            Some(err) => format!("  {} {tool}: {}", red("✗"), err),
            None => format!("  {} {tool}", dim("⚙")),
        },
        Event::StateUpdated { field, value } => {
            let v = agenz::model::json::compact(value);
            let v = if v.chars().count() > 80 { format!("{}…", v.chars().take(80).collect::<String>()) } else { v };
            dim(&format!("  ${field} = {v}"))
        }
        Event::AskPending { request } => format!("  {} {} {}", yellow("?"), request.key, dim("(pending)")),
        Event::Said { to, message, .. } => format!("  {} {}: {message}", dim("→"), bold(to)),
        Event::StepEnded { .. } => return None,
        Event::RunEnded { result } => {
            format!("{} {}", status_word(result.status), dim(&format!("({} steps)", result.meta.steps)))
        }
    })
}

pub fn status_word(s: RunStatus) -> String {
    match s {
        RunStatus::Completed => green("completed"),
        RunStatus::Paused => yellow("paused"),
        RunStatus::Failed => red("failed"),
        RunStatus::Stopped => yellow("stopped"),
        RunStatus::Running => "running".into(),
    }
}

/// The result as pretty JSON (stdout).
pub fn result_json(r: &RunResult) -> String {
    serde_json::to_string_pretty(&serde_json::to_value(r).unwrap_or(Value::Null)).unwrap_or_default()
}
