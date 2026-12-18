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

/// The question `classify` asks when it is unsure.
pub const CLASSIFY_QUESTION: &str = "Which of these fits best?";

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
