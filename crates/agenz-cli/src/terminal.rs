//! Asks put to the person at the terminal: `agenz run` answers, in the terminal, every
//! ask that no mocked answer or person's channel answers. When stdin is not a terminal,
//! or the user enters an empty line, the ask defers and the run pauses.

use std::io::{BufRead, IsTerminal, Write};

use agenz::model::program::Pick;
use agenz::model::{AskKind, AskRequest, ChatRequest, ChatResponse, GatewayError, HostError, PersonDecl, USER};
use agenz::ports::{NoHost, Registry, StateView, async_trait};
use agenz::{Cx, Host, HumanReply};
use serde_json::{Map, Value, json};

/// Terminal prompts for asks.
#[derive(Clone, Copy, Debug, Default)]
pub struct Terminal;

#[async_trait]
impl Host for Terminal {
    fn registry(&self) -> Registry {
        Registry::default()
    }
    async fn call_tool(&self, name: &str, input: Value, cx: &Cx) -> Result<Value, HostError> {
        NoHost.call_tool(name, input, cx).await
    }
    async fn run_handler(&self, name: &str, input: Value, state: StateView, cx: &Cx) -> Result<Value, HostError> {
        NoHost.run_handler(name, input, state, cx).await
    }
    async fn custom_llm(&self, gateway: &str, request: ChatRequest, cx: &Cx) -> Result<ChatResponse, GatewayError> {
        NoHost.custom_llm(gateway, request, cx).await
    }
    async fn ask_person(&self, _: &PersonDecl, request: &AskRequest, _cx: &Cx) -> Result<HumanReply, HostError> {
        if !std::io::stdin().is_terminal() {
            return Ok(HumanReply::Defer);
        }
        let req = request.clone();
        tokio::task::spawn_blocking(move || {
            let stdin = std::io::stdin();
            let mut lines = stdin.lock();
            prompt(&req, &mut lines, &mut std::io::stderr())
        })
        .await
        .map_err(|e| HostError::failed(format!("terminal prompt failed: {e}")))?
    }
}

fn read_line(input: &mut dyn BufRead) -> Option<String> {
    let mut s = String::new();
    match input.read_line(&mut s) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(s.trim().to_string()),
    }
}

fn parse_scalar(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or_else(|_| Value::String(s.to_string()))
}

/// Ask for the fields of a choice that carries them, using its form schema.
fn fill_form(form: &Value, input: &mut dyn BufRead, out: &mut dyn Write) -> Option<Value> {
    let props = form.get("properties").and_then(Value::as_object)?;
    let required: Vec<&str> = form
        .get("required")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut m = Map::new();
    for (k, schema) in props {
        let ty = schema.get("type").map(agenz::model::json::compact).unwrap_or_else(|| "json".into());
        let opt = if required.contains(&k.as_str()) { "" } else { ", optional" };
        let _ = write!(out, "    {k} ({ty}{opt}): ");
        let _ = out.flush();
        let line = read_line(input)?;
        if line.is_empty() && !required.contains(&k.as_str()) {
            continue;
        }
        let v = match schema.get("type").and_then(Value::as_str) {
            Some("string") => Value::String(line),
            _ => parse_scalar(&line),
        };
        m.insert(k.clone(), v);
    }
    Some(Value::Object(m))
}

/// The key a choice that carries fields is answered by: `{ "<name>": { ...fields } }`.
fn choice_name(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => agenz::model::json::compact(other),
    }
}

/// Prompt for one ask. Exposed for tests.
pub fn prompt(req: &AskRequest, input: &mut dyn BufRead, out: &mut dyn Write) -> Result<HumanReply, HostError> {
    let question = match &req.kind {
        AskKind::Ask => req.question.clone(),
        AskKind::Confirm { tool, input } => {
            format!("{} (calls `{tool}` with {})", req.question, agenz::model::json::compact(input))
        }
    };
    if req.to == USER {
        let _ = writeln!(out, "\n? {question}");
    } else {
        let _ = writeln!(out, "\n? {question}  (for {})", req.to);
    }
    for (i, c) in req.choices.iter().enumerate() {
        let form = if c.form.is_some() { " …" } else { "" };
        let about = c.description.as_deref().map(|d| format!(": {d}")).unwrap_or_default();
        let _ = writeln!(out, "  {}) {}{form}{about}", i + 1, c.label);
    }
    let many = req.pick == Pick::Many;
    let free_only = req.choices.is_empty();
    let hint = match (many, req.allow_other || free_only) {
        _ if free_only => "your answer",
        (true, true) => "numbers separated by commas, or your own text",
        (true, false) => "numbers separated by commas",
        (false, true) => "a number, or your own text",
        (false, false) => "a number",
    };
    loop {
        let _ = write!(out, "> ({hint}; empty to defer) ");
        let _ = out.flush();
        let Some(line) = read_line(input) else { return Ok(HumanReply::Defer) };
        if line.is_empty() {
            let _ = writeln!(out, "  deferred: resume later with `agenz resume`");
            return Ok(HumanReply::Defer);
        }
        if free_only {
            return Ok(HumanReply::Answer(Value::String(line)));
        }
        let mut picked = vec![];
        let mut other: Option<String> = None;
        let mut bad = false;
        let parts: Vec<&str> = if many { line.split(',').map(str::trim).collect() } else { vec![line.as_str()] };
        for p in parts {
            match p.parse::<usize>() {
                Ok(n) if n >= 1 && n <= req.choices.len() => {
                    let c = &req.choices[n - 1];
                    let v = match &c.form {
                        Some(form) => {
                            let _ = writeln!(out, "  {}:", c.label);
                            match fill_form(form, input, out) {
                                Some(fields) => json!({ choice_name(&c.value): fields }),
                                None => return Ok(HumanReply::Defer),
                            }
                        }
                        None => c.value.clone(),
                    };
                    picked.push(v);
                }
                _ if req.allow_other && other.is_none() => other = Some(p.to_string()),
                _ => bad = true,
            }
        }
        if bad {
            let _ = writeln!(out, "  please enter {hint}");
            continue;
        }
        let answer = if many {
            let mut o = Map::new();
            o.insert("picked".into(), Value::Array(picked));
            if let Some(t) = other {
                o.insert(agenz::model::ask::OTHER.into(), Value::String(t));
            }
            Value::Object(o)
        } else {
            match (picked.pop(), other) {
                (Some(v), _) => v,
                (None, Some(t)) => json!({ agenz::model::ask::OTHER: t }),
                (None, None) => continue,
            }
        };
        return Ok(HumanReply::Answer(answer));
    }
}
