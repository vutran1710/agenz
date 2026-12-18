//! Asks put to the person at the terminal: `agenz run` answers, in the terminal, every
//! ask that no mocked answer or `http` channel answers. When stdin is not a terminal,
//! or the user enters an empty line, the ask defers and the run pauses.

use std::io::{BufRead, IsTerminal, Write};

use agenz::model::{AskRequest, ChatRequest, ChatResponse, GatewayError, HostError, SelectMode, StatePatch};
use agenz::ports::{Registry, async_trait};
use agenz::{Cx, Host, HumanReply, StateView};
use serde_json::{Map, Value, json};

/// Terminal prompts for asks.
#[derive(Clone, Copy, Debug, Default)]
pub struct Terminal;

#[async_trait]
impl Host for Terminal {
    fn registry(&self) -> Registry {
        Registry::default()
    }
    async fn call_tool(&self, name: &str, _: Value, _: &Cx) -> Result<Value, HostError> {
        Err(HostError::NotRegistered { what: "tool".into(), name: name.into() })
    }
    async fn run_custom(&self, handler: &str, _: StateView, _: &Cx) -> Result<StatePatch, HostError> {
        Err(HostError::NotRegistered { what: "handler".into(), name: handler.into() })
    }
    async fn ask_human(&self, request: &AskRequest, _cx: &Cx) -> Result<HumanReply, HostError> {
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
    async fn custom_llm(&self, handler: &str, _: ChatRequest, _: &Cx) -> Result<ChatResponse, GatewayError> {
        Err(GatewayError::Config(format!("custom adapter `{handler}` is not available in the CLI")))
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

/// Ask for the payload fields of a variant using its form schema.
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

/// Prompt for one ask. Exposed for tests.
pub fn prompt(req: &AskRequest, input: &mut dyn BufRead, out: &mut dyn Write) -> Result<HumanReply, HostError> {
    if req.to == agenz::model::CALLER {
        let _ = writeln!(out, "\n? {}", req.question);
    } else {
        let _ = writeln!(out, "\n? {}  (for {})", req.question, req.to);
    }
    for (i, c) in req.choices.iter().enumerate() {
        let form = if c.form.is_some() { " …" } else { "" };
        let _ = writeln!(out, "  {}) {}{form}", i + 1, c.label);
    }
    let many = req.select == SelectMode::Many;
    let hint = match (many, req.custom) {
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
        let mut picked = vec![];
        let mut custom: Option<String> = None;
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
                                Some(payload) => json!({ c.label.clone(): payload }),
                                None => return Ok(HumanReply::Defer),
                            }
                        }
                        None => c.value.clone(),
                    };
                    picked.push(v);
                }
                _ if req.custom && custom.is_none() => custom = Some(p.to_string()),
                _ => bad = true,
            }
        }
        if bad {
            let _ = writeln!(out, "  please enter {hint}");
            continue;
        }
        let answer = if many {
            if req.custom { json!({ "picked": picked, "custom": custom }) } else { Value::Array(picked) }
        } else {
            match (picked.pop(), custom) {
                (Some(v), _) => v,
                (None, Some(c)) => json!({ "custom": c }),
                (None, None) => continue,
            }
        };
        return Ok(HumanReply::Answer(answer));
    }
}
