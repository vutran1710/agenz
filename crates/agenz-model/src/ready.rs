//! The fixed texts of ready-made steps (`type: classify`, ...): their system prompts
//! and the questions people are asked. They live in one place so a change to any of
//! them is a visible, reviewed change; tests pin each prompt's exact text.

use crate::program::{Length, ReadyKind};

/// The system prompt of a ready-made step. `summarize`'s holds `{length}`, filled with
/// [`length_words`].
pub fn system_prompt(kind: ReadyKind) -> &'static str {
    match kind {
        ReadyKind::Classify => include_str!("ready/classify.md"),
        ReadyKind::Extract => include_str!("ready/extract.md"),
        ReadyKind::Guard => include_str!("ready/guard.md"),
        ReadyKind::Reply => include_str!("ready/reply.md"),
        ReadyKind::Summarize => include_str!("ready/summarize.md"),
    }
}

/// Reads one field from a person's answer to an `extract` field question.
pub const EXTRACT_FIELD_PROMPT: &str = include_str!("ready/extract_field.md");

/// Translates `{"question", "labels"}` into the step's `language:`.
pub const TRANSLATE_PROMPT: &str = include_str!("ready/translate.md");

/// What each `length:` asks `summarize` for.
pub fn length_words(l: Length) -> &'static str {
    match l {
        Length::Short => "one or two sentences",
        Length::Medium => "one paragraph",
        Length::Long => "a few paragraphs",
    }
}

/// The question `extract` asks for a missing required field: `What is the order id?`.
pub fn field_question(field: &str) -> String {
    format!("What is the {}?", words(field))
}

/// A name in words, as people see it: `charged_twice` is `charged twice`.
pub fn words(name: &str) -> String {
    name.replace('_', " ")
}

/// The kinds of unsafe message `guard` reports.
pub const GUARD_KINDS: [&str; 3] = ["injection", "abuse", "private_data"];
/// `guard`'s result type: `safe`, or `unsafe { kind: guard.kind }`.
pub const GUARD_TYPE: &str = "guard.verdict";
/// The type of `unsafe.kind`: one of [`GUARD_KINDS`].
pub const GUARD_KIND_TYPE: &str = "guard.kind";

/// `classify`'s `min_confidence` when the step doesn't set it.
pub const DEFAULT_MIN_CONFIDENCE: f64 = 0.6;
/// How many times a ready-made step asks (per field, for `extract`) before giving up.
pub const MAX_ASKS: u32 = 2;

/// Added to the system text of a model step that answers in free text: its last line
/// rates the answer, and the engine strips it.
pub const RATE_TEXT: &str =
    "End your reply with one last line `confidence: <a number from 0 to 1>` for how sure you are of the answer.";

/// Added to the system text of a model step whose answer has a type.
pub const RATE_TYPED: &str = "Also give `confidence`: a number from 0 to 1 for how sure you are of the answer.";

/// A typed answer's response schema, wrapped with the model's rating. The answer's
/// `$defs` move to the root, where its `$ref`s resolve.
pub fn rated_schema(mut answer: serde_json::Value) -> serde_json::Value {
    let defs = answer.as_object_mut().and_then(|o| o.remove("$defs"));
    let mut wrapped = serde_json::json!({
        "type": "object",
        "properties": {
            "answer": answer,
            // No `minimum`/`maximum`: some gateways refuse numeric constraints; the engine
            // checks the range.
            "confidence": { "type": "number" }
        },
        "required": ["answer", "confidence"],
        "additionalProperties": false
    });
    if let Some(d) = defs {
        wrapped["$defs"] = d;
    }
    wrapped
}

/// A system text with the rating instruction after it.
pub fn with_rating(system: &str, typed: bool) -> String {
    let rate = if typed { RATE_TYPED } else { RATE_TEXT };
    if system.trim().is_empty() { rate.to_string() } else { format!("{}\n\n{rate}", system.trim_end()) }
}
