//! Unit tests for engine helpers. End-to-end behaviour is tested through the facade
//! (`crates/agenz/tests`) and the conformance suite, which need the loader.

use rstest::rstest;
use serde_json::{Value, json};

use crate::llm::parse_json;

#[rstest]
#[case::plain_object(r#"{"a": 1}"#, json!({"a": 1}))]
#[case::json_fence("```json\n{\"a\": 1}\n```", json!({"a": 1}))]
#[case::bare_fence("```\n[1, 2]\n```", json!([1, 2]))]
#[case::embedded_in_prose("Here you go: {\"pass\": true} — done", json!({"pass": true}))]
fn parses_plain_and_fenced_json(#[case] src: &str, #[case] expected: Value) {
    assert_eq!(parse_json(src).unwrap(), expected);
}

#[test]
fn rejects_text_without_json() {
    assert!(parse_json("no json here").is_err());
}

#[rstest]
#[case::no_branch(None, "judge.on.ask")]
#[case::with_branch(Some(2), "judge.on.ask#2")]
fn ask_keys_carry_the_branch(#[case] branch: Option<u32>, #[case] expected: &str) {
    let id = agenz_model::AskId::new("judge.on.ask");
    assert_eq!(crate::ask_key(&id, branch), expected);
}
