//! `agenz explain`: what one step does, in text. For a ready-made step: its settings
//! (a default marked `(default)`), its fixed prompt and the questions it may ask.

use std::fmt::Write as _;

use agenz::model::ready::{
    DEFAULT_MIN_CONFIDENCE, EXTRACT_FIELD_PROMPT, RATE_TEXT, RATE_TYPED, length_words, system_prompt, with_rating,
};
use agenz::model::{
    Action, AskId, Length, Next, OnError, Program, Ready, ReadyAction, SayHook, Step, Target, ValueExpr,
};

/// The explanation of `s`, ending in a newline.
pub fn step(p: &Program, s: &Step) -> String {
    let mut out = String::new();
    match &s.action {
        Action::Ready(r) => ready(p, s, r, &mut out),
        a => plain(s, a, &mut out),
    }
    setting(&mut out, "max_runs", s.max_runs.unwrap_or(p.limits.max_runs), s.max_runs.is_none());
    setting(&mut out, "on_max", s.on_max_step().map_or("end", |t| t.as_str()), s.on_max.is_none());
    hooks(s, &mut out);
    out
}

/// Each hook's message, as its person gets it, under `say_before <person>:`,
/// `say <person>:`, `case <label> → <target>, says to <person>:`.
fn hooks(s: &Step, out: &mut String) {
    let each = |out: &mut String, heading: &str, says: &[SayHook]| {
        for h in says {
            block(out, &format!("{heading}{}:", h.to), &h.message.src);
            if let Some(m) = &h.metadata {
                setting(out, "metadata", src(m), false);
            }
        }
    };
    each(out, "say_before ", &s.say_before);
    each(out, "say ", &s.say);
    if let Next::Cases { cases } = &s.next {
        for c in cases {
            each(out, &format!("case {} → {}, says to ", c.label, target(&c.target)), &c.say);
        }
    }
    if let OnError::Goto(t) = &s.on_error {
        each(out, &format!("on_error → {t}, says to "), &s.on_error_say);
    }
    let to = s.on_max_step().map_or("end", |t| t.as_str());
    each(out, &format!("on_max → {to}, says to "), &s.on_max_say);
    let to = s.on_max_tool_rounds_step().map_or("end", |t| t.as_str());
    each(out, &format!("on_max_tool_rounds → {to}, says to "), &s.on_max_tool_rounds_say);
}

fn target(t: &Target) -> String {
    match t {
        Target::End => "end".into(),
        Target::Step { step } => step.to_string(),
        Target::Parallel { branches, .. } => {
            format!("[{}]", branches.iter().map(|b| b.as_str()).collect::<Vec<_>>().join(", "))
        }
    }
}

/// A value as written: an expression's or template's text, a literal as JSON.
fn src(v: &ValueExpr) -> String {
    match v {
        ValueExpr::Literal { value } => value.to_string(),
        ValueExpr::Expr(e) => e.src.clone(),
        ValueExpr::Template(t) => t.src.clone(),
        ValueExpr::Object { fields } => {
            let f: Vec<String> = fields.iter().map(|(k, v)| format!("{k}: {}", src(v))).collect();
            format!("{{ {} }}", f.join(", "))
        }
        ValueExpr::Array { items } => format!("[{}]", items.iter().map(src).collect::<Vec<_>>().join(", ")),
    }
}

fn setting(out: &mut String, key: &str, value: impl std::fmt::Display, default: bool) {
    let mark = if default { "(default) " } else { "" };
    let _ = writeln!(out, "  {key}: {mark}{value}");
}

/// `text` under its heading, exactly as the model or the person gets it.
fn block(out: &mut String, heading: &str, text: &str) {
    let _ = writeln!(out, "\n{heading}\n{}", text.trim_end());
}

fn ready(p: &Program, s: &Step, r: &ReadyAction, out: &mut String) {
    let kind = r.kind.kind();
    let _ = writeln!(out, "step {}: type {}", s.id, kind.as_str());
    let from = src(&r.from);
    setting(out, "from", &from, from == "$input");
    let model_default = p.models.keys().next().is_some_and(|m| *m == r.model);
    setting(out, "model", &r.model, model_default);
    let mut asks: Vec<&AskId> = vec![];
    let mut prompt = system_prompt(kind).to_string();
    match &r.kind {
        Ready::Classify { categories, min_confidence } => {
            setting(out, "categories", categories.join(", "), false);
            setting(out, "min_confidence", min_confidence, *min_confidence == DEFAULT_MIN_CONFIDENCE);
            let _ = writeln!(
                out,
                "  when unsure: the last case, {} (classify never asks)",
                categories.last().map_or("", String::as_str)
            );
        }
        Ready::Extract { returns, asks: by_field, language } => {
            setting(out, "returns", returns, false);
            if by_field.is_empty() {
                setting(out, "ask", "nobody: a missing required field fails the step", true);
            }
            if let Some(l) = language {
                setting(out, "language", l, false);
            }
            asks.extend(by_field.values());
        }
        Ready::Guard => {}
        Ready::Reply { using } => {
            let u: Vec<String> = using.iter().map(src).collect();
            setting(out, "using", format!("[{}]", u.join(", ")), u.is_empty());
        }
        Ready::Summarize { length } => {
            let name = match length {
                Length::Short => "short",
                Length::Medium => "medium",
                Length::Long => "long",
            };
            setting(out, "length", name, *length == Length::default());
            prompt = prompt.replace("{length}", length_words(*length));
        }
    }
    // Every ready-made step but classify (which gives its own confidence) rates its answer.
    if !matches!(r.kind, Ready::Classify { .. }) {
        prompt = with_rating(&prompt, matches!(r.kind, Ready::Extract { .. } | Ready::Guard));
    }
    block(out, "prompt:", &prompt);
    if matches!(r.kind, Ready::Extract { .. }) && !asks.is_empty() {
        block(out, "prompt for an answer:", EXTRACT_FIELD_PROMPT);
    }
    for id in asks {
        let Some(a) = p.asks.get(id) else { continue };
        block(out, &format!("asks {}: (answer key `{id}`)", a.people.join(", ")), &a.question.src);
    }
}

fn plain(s: &Step, a: &Action, out: &mut String) {
    let _ = writeln!(out, "step {}: {}", s.id, a.kind_name());
    match a {
        Action::Prompt(pa) => {
            setting(out, "model", &pa.model, false);
            let n = pa.max_tool_rounds;
            setting(out, "max_tool_rounds", n, n == agenz::model::program::DEFAULT_MAX_TOOL_ROUNDS);
            let way_out = match &s.on_max_tool_rounds {
                None => "fail",
                Some(Target::Step { step }) => step.as_str(),
                Some(_) => "end",
            };
            setting(out, "on_max_tool_rounds", way_out, s.on_max_tool_rounds.is_none());
            block(out, "prompt:", &pa.prompt.src);
            let rate = if pa.returns.is_some() { RATE_TYPED } else { RATE_TEXT };
            block(out, "added to the system text:", rate);
            if pa.returns.is_some() {
                setting(out, "the model answers as", "{ answer: <the result>, confidence: <0 to 1> }", false);
            }
        }
        Action::Tool(t) => {
            setting(out, "tool", &t.tool, false);
            if let Some(w) = &t.with {
                setting(out, "with", src(w), false);
            }
        }
        Action::Run(r) => {
            setting(out, "handler", &r.handler, false);
            if let Some(w) = &r.with {
                setting(out, "with", src(w), false);
            }
        }
        Action::Ask(ask) => setting(out, "asks", &ask.ask, false),
        Action::Return { value } => setting(out, "return", src(value), false),
        _ => {}
    }
}
