//! The fixed texts of ready-made steps.

use agenz_model::ReadyKind;
use agenz_model::ready;
use rstest::rstest;
use sha2::{Digest, Sha256};

fn hex_sha256(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

#[rstest]
#[case::two_words("charged_twice", "charged twice")]
#[case::one_word("damaged", "damaged")]
fn words_of_a_name(#[case] name: &str, #[case] want: &str) {
    assert_eq!(ready::words(name), want);
}

#[rstest]
#[case::two_words("order_id", "What is the order id?")]
#[case::one_word("email", "What is the email?")]
fn field_questions(#[case] field: &str, #[case] want: &str) {
    assert_eq!(ready::field_question(field), want);
}

#[test]
fn kinds_round_trip() {
    for k in ReadyKind::ALL {
        assert_eq!(ReadyKind::parse(k.as_str()), Some(k));
    }
    assert_eq!(ReadyKind::parse("clasify"), None);
}

/// A fixed prompt changes only on purpose: changing one means updating its hash here.
#[rstest]
#[case::classify(
    ready::system_prompt(ReadyKind::Classify),
    "7999fd54945670469bde01e8d6f0b7ca0a8fcb2311762c26cc7c47d3bc6df082"
)]
#[case::extract(
    ready::system_prompt(ReadyKind::Extract),
    "d05152272ab17e93c5aa53241161444f02d2be9ba1215e6b87765497dcd2e6ef"
)]
#[case::guard(
    ready::system_prompt(ReadyKind::Guard),
    "0a8b60522c8f58e6f102fc592450685fcb2c4b1ae02d77da4d122fd4f4f09ff2"
)]
#[case::reply(
    ready::system_prompt(ReadyKind::Reply),
    "858afac1963dca603f168703708b64e575b1ef97fd4cb677073e5d976eeae30b"
)]
#[case::summarize(
    ready::system_prompt(ReadyKind::Summarize),
    "09cddb0845345a2b28413702f51891ca7461cca8377e20fd2b760c7df0223809"
)]
#[case::extract_field(ready::EXTRACT_FIELD_PROMPT, "7e385eddc3c78c3732874959fb1731aaccf4f42990b4c0ef16d926da6f6a313d")]
#[case::translate(ready::TRANSLATE_PROMPT, "33f7250f31a8001ac01ec7a85b8334184d77d8930121ad3b5c2c67adde14158e")]
fn fixed_prompts_are_pinned(#[case] prompt: &str, #[case] sha: &str) {
    assert_eq!(hex_sha256(prompt), sha, "prompt changed:\n{prompt}");
}

/// Every gateway accepts the rating wrapper: Anthropic's structured output refuses
/// numeric constraints (`minimum`, `maximum`, …) with a 400, so the schema has none; the
/// engine checks the range itself. The answer's `$defs` move to the root.
#[test]
fn rated_schema_works_everywhere() {
    let answer = serde_json::json!({ "$ref": "#/$defs/A", "$defs": { "A": { "type": "object" } } });
    let s = ready::rated_schema(answer);
    let text = s.to_string();
    for k in ["minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum", "multipleOf"] {
        assert!(!text.contains(k), "{k} in {text}");
    }
    assert_eq!(s["properties"]["confidence"], serde_json::json!({ "type": "number" }));
    assert_eq!(s["$defs"]["A"]["type"], "object");
    assert!(s["properties"]["answer"].get("$defs").is_none());
}
