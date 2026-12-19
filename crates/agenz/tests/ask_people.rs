//! `ask:` names each person with their own question: `ask: { person: question }`
//! (spec "Asking in a step"). A tool's `confirm:` long form is the same map.

use agenz::model::AskRequest;
use agenz::{AgentBuilder, AgentError, RunStatus};
use rstest::rstest;

const BOTH: &str = r#"
name: both
types:
  Verdict: one of [go, stop]
ask:
  a: pause
  b: pause
steps:
  decide:
    ask: { a: "Q1 {{ $input }}", b: "Q2" }
    need: all
    choices: Verdict
"#;

const CONFIRM: &str = r#"
name: confirmed
ask:
  admin: pause
types:
  Refund: { amount: number }
tools:
  refund:
    input: Refund
    confirm: { admin: "Refund {{ $amount }}?" }
steps:
  pay:
    tool: refund
    with: { amount: 5 }
"#;

fn questions(pending: &[AskRequest]) -> Vec<(String, String)> {
    pending.iter().map(|r| (r.to.clone(), r.question.clone())).collect()
}

#[rstest]
#[case::each_person_their_own_words(BOTH, &[("a", "Q1 hi"), ("b", "Q2")])]
#[case::confirm_long_form(CONFIRM, &[("admin", "Refund 5?")])]
#[tokio::test]
async fn asks_go_out_with_each_persons_question(#[case] src: &str, #[case] want: &[(&str, &str)]) {
    let mut b = AgentBuilder::from_source(src.to_string(), None);
    if src.contains("tools:") {
        b = b.tool("refund", |_, _| async { Ok(serde_json::json!({"ok": true})) });
    }
    let agent = b.build().unwrap();
    let r = agent.run("hi").await.unwrap();
    assert_eq!(r.status, RunStatus::Paused, "{r:?}");
    let want: Vec<(String, String)> = want.iter().map(|(p, q)| (p.to_string(), q.to_string())).collect();
    assert_eq!(questions(&r.pending), want);
}

/// The removed forms fail to load and show the new one.
#[rstest]
#[case::question_key("ask: { a: \"x\" }\n    question: \"y\"", "ask: { a: \"")]
#[case::name_only("ask: a", "ask: { a: \"")]
#[tokio::test]
async fn old_forms_show_the_new_one(#[case] ask: &str, #[case] hint: &str) {
    let src = BOTH.replace("ask: { a: \"Q1 {{ $input }}\", b: \"Q2\" }\n    need: all", ask);
    let Err(AgentError::Load(e)) = AgentBuilder::from_source(src, None).build() else { panic!("loaded") };
    assert!(e.to_string().contains(hint), "{e}");
}
