//! A typed answer is checked by the engine, never trusted to the prompt: when the
//! model's reply does not fit (`returns:`, a classify category, a guard verdict), the
//! engine shows the model its reply and what is wrong, and asks again, up to twice.
//! There is no setting for it. Mocked answers are never repaired.

use std::sync::Arc;

use agenz::model::ErrorKind;
use agenz::{AgentBuilder, RunStatus};
use agenz_testkit::{Reply, ScriptedLlm};
use rstest::rstest;
use serde_json::{Value, json};

const HEADER: &str = r#"
gateways:
  local: { type: openai, url: "http://localhost:9/v1" }
models:
  main: { use: m1, via: local }
"#;

const REVIEW: &str = r#"
name: review
types:
  Review: { score: number }
steps:
  rate:
    prompt: "Rate {{ $input }}"
    returns: Review
"#;

const SORT: &str = r#"
name: sort
steps:
  topic:
    type: classify
    next:
      refund: take
      other: leave
  take:
    return: refund
  leave:
    return: other
"#;

const GUARD: &str = r#"
name: guard
steps:
  screen:
    type: guard
    next:
      safe: ok
      unsafe: end
  ok:
    return: passed
"#;

fn agent(body: &str, llm: &Arc<ScriptedLlm>) -> agenz::Agent {
    AgentBuilder::from_source(format!("{HEADER}\n{body}"), None)
        .env_map(std::iter::empty())
        .adapter("local", llm.clone())
        .build()
        .unwrap()
}

/// A reply that does not fit is shown back to the model with what is wrong; the
/// corrected reply is the result.
#[rstest]
#[case::returns(REVIEW, &[r#"{"answer": {"score": "high"}, "confidence": 0.9}"#, r#"{"answer": {"score": 4}, "confidence": 0.9}"#], json!({"score": 4}), "score")]
#[case::classify(SORT, &[r#"{"class": "nope", "confidence": 0.9}"#, r#"{"class": "refund", "confidence": 0.9}"#], json!("refund"), "nope")]
#[case::guard(GUARD, &[r#"{"answer": {"verdict": "maybe", "kind": null}, "confidence": 0.9}"#, r#"{"answer": {"verdict": "safe", "kind": null}, "confidence": 0.9}"#], json!("passed"), "maybe")]
#[tokio::test]
async fn a_reply_that_does_not_fit_is_asked_again(
    #[case] body: &str,
    #[case] replies: &[&str],
    #[case] output: Value,
    #[case] named: &str,
) {
    let llm = ScriptedLlm::new(replies.iter().map(|r| Reply::text(*r)));
    let r = agent(body, &llm).run("my order").await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(r.output, Some(output));
    let reqs = llm.requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let second = serde_json::to_string(&reqs[1].messages).unwrap();
    assert!(second.contains(replies[0].replace('"', "\\\"").as_str()), "the bad reply is shown back: {second}");
    assert!(second.contains(named) && second.contains("Reply again"), "{second}");
}

/// After two corrections that still do not fit, the step fails with the last problem.
#[tokio::test]
async fn three_bad_replies_fail_the_step() {
    let llm = ScriptedLlm::new([
        Reply::text(r#"{"score": "a"}"#),
        Reply::text(r#"{"score": "b"}"#),
        Reply::text(r#"{"score": "c"}"#),
        Reply::text(r#"{"score": 1}"#),
    ]);
    let r = agent(REVIEW, &llm).run("x").await.unwrap();
    assert_eq!(r.status, RunStatus::Failed, "{r:?}");
    assert_eq!(r.error.as_ref().map(|e| e.kind), Some(ErrorKind::InvalidOutput));
    assert_eq!(llm.requests.lock().unwrap().len(), 3);
}

/// Repairing has no setting.
#[test]
fn there_is_no_repairs_setting() {
    let src = format!("{}\n{REVIEW}", HEADER.replace("via: local }", "via: local, repairs: 5 }"));
    match AgentBuilder::from_source(src, None).env_map(std::iter::empty()).build() {
        Ok(_) => panic!("loaded with a `repairs` setting"),
        Err(e) => assert!(e.to_string().contains("repairs"), "{e}"),
    }
}
