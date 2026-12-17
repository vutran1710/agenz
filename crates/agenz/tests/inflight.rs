//! Runs executing in this process are visible to `wait` and `cancel` before their
//! first checkpoint, and host hooks may not take a built-in hook name.

use std::time::Duration;

use agenz::model::HostError;
use agenz::{AgentBuilder, AgentError, HumanReply, RunStatus};
use rstest::rstest;
use serde_json::{Value, json};

/// One slow tool step on the memory store: nothing is checkpointed until it ends.
const SLOW: &str = r#"
agenz: 1
name: slow
outputs: { out: string }
state: { out: string }
checkpoints: { store: memory }
requires:
  tools:
    slow: { input: {}, output: string }
entry: wait
steps:
  wait:
    type: tool
    tool: slow
    input: {}
    output: $out
"#;

fn slow_agent(sleep: Duration) -> agenz::Agent {
    AgentBuilder::from_source(SLOW, None)
        .env_map(std::iter::empty())
        .tool("slow", move |_, cx| async move {
            tokio::select! {
                _ = tokio::time::sleep(sleep) => Ok(json!("done")),
                _ = cx.cancel.cancelled() => Err(HostError::Cancelled),
            }
        })
        .build()
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn wait_sees_a_run_before_its_first_checkpoint() {
    let agent = slow_agent(Duration::from_secs(2));
    let s = agent.stream(Value::Null).unwrap();
    let run_id = s.run_id();
    tokio::task::yield_now().await;
    assert_eq!(agent.get(run_id).await.unwrap(), None, "nothing stored yet");
    let r = agent.wait(run_id, Duration::from_secs(10)).await.unwrap().expect("a result");
    assert_eq!(r.status, RunStatus::Completed);
    assert_eq!(r.output, Some(json!({"out": "done"}).as_object().unwrap().clone()));
    let _ = s.result().await;
}

#[tokio::test(start_paused = true)]
async fn wait_times_out_on_a_run_still_running() {
    let agent = slow_agent(Duration::from_secs(60));
    let s = agent.stream(Value::Null).unwrap();
    let run_id = s.run_id();
    tokio::task::yield_now().await;
    let started = tokio::time::Instant::now();
    let r = agent.wait(run_id, Duration::from_secs(1)).await.unwrap();
    assert_eq!(started.elapsed(), Duration::from_secs(1));
    assert_eq!(r, None, "no checkpoint yet on the memory store");
    s.cancel();
    let _ = s.result().await;
}

#[tokio::test(start_paused = true)]
async fn cancel_returns_the_final_result_of_a_run_in_flight() {
    let agent = slow_agent(Duration::from_secs(3600));
    let s = agent.stream(Value::Null).unwrap();
    let run_id = s.run_id();
    tokio::task::yield_now().await;
    let r = agent.cancel(run_id).await.unwrap().expect("the final result");
    assert_eq!(r.status, RunStatus::Stopped);
    assert_eq!(r.meta.stopped_by.as_deref(), Some("cancelled"));
    assert_eq!(s.result().await.unwrap().status, RunStatus::Stopped);
}

/// Hosts (the bindings, the server) drive these futures on multi-threaded runtimes.
#[test]
fn agent_futures_are_send() {
    fn send<T: Send>(_: &T) {}
    let agent = slow_agent(Duration::from_millis(1));
    let id = agenz::model::RunId::new();
    send(&agent.run(Value::Null));
    send(&agent.resume(id, Default::default()));
    send(&agent.wait(id, Duration::from_millis(1)));
    send(&agent.cancel(id));
    send(&agent.get(id));
    send(&agent.purge_expired());
}

#[tokio::test]
async fn unknown_runs_are_none() {
    let agent = slow_agent(Duration::from_millis(1));
    let id = agenz::model::RunId::new();
    assert_eq!(agent.wait(id, Duration::from_millis(10)).await.unwrap(), None);
    assert_eq!(agent.get(id).await.unwrap(), None);
}

const ASKS: &str = r#"
agenz: 1
name: asks
outputs: { ok: bool }
state: { ok: bool }
human_hook: review
entry: confirm
steps:
  confirm:
    type: match
    on: 'ask("Proceed?", [true, false])'
    output: $ok
    cases: { true: done, false: done }
  done:
    type: end
    output: { ok: $ok }
"#;

#[rstest]
#[case::cli("cli")]
#[case::mock("mock")]
#[case::defer("defer")]
#[case::webhook("webhook")]
fn host_hooks_may_not_use_builtin_names(#[case] name: &str) {
    let err = AgentBuilder::from_source(ASKS, None)
        .env_map(std::iter::empty())
        .hook("review", |_, _| async { Ok(HumanReply::Defer) })
        .hook(name, |_, _| async { Ok(HumanReply::Defer) })
        .build()
        .unwrap_err();
    match err {
        AgentError::Registration(r) => assert_eq!(r.reserved_hooks, vec![name.to_string()]),
        other => panic!("{other:?}"),
    }
}
