//! Checkpoints: what is saved when, and resuming in a fresh engine from the store.

use std::sync::atomic::Ordering;
use std::time::Duration;

use agenz_engine::EngineError;
use agenz_model::{RunStatus, ThreadStatus};
use agenz_testkit::{FnHost, MemStore};
use rstest::rstest;
use serde_json::{Value, json};

use crate::common::*;

fn host() -> FnHost {
    FnHost::new().tool("echo", Ok).slow_tool("slow", Duration::from_millis(100), Ok)
}

/// Saves: after every step when the store is not `memory`, and at the end.
#[rstest]
#[case::every_step(true, 4)]
#[case::memory_store(false, 1)]
#[tokio::test]
async fn checkpoint_saves(#[case] persist: bool, #[case] saves: u64) {
    let agent = Agent::new(vec![
        S::tool("a", "echo").with(lit(json!(1))),
        S::tool("b", "echo").with(lit(json!(2))),
        S::tool("c", "echo").with(lit(json!(3))),
    ]);
    let h = H::with(agent, host(), Setup { persist, ..Default::default() });
    let r = h.run("").await;
    assert_eq!(r.status, RunStatus::Completed);
    assert_eq!(h.store.saves.load(Ordering::SeqCst), saves);
    let cp = h.store.get(r.run_id).unwrap();
    assert_eq!(cp.version, saves);
    assert_eq!(cp.result.as_ref().map(|r| r.status), Some(RunStatus::Completed));
}

/// Agents whose runs pause, and the answers that finish them.
fn pausing(name: &str) -> (Agent, Value, Value) {
    match name {
        "linear" => (
            Agent::new(vec![
                S::tool("a", "echo").with(lit(json!(1))),
                S::ask("q", AskSpec::new("Go?")),
                S::ret("r", obj([("a", ex("$a")), ("q", ex("$q"))])),
            ]),
            json!({"q": "yes"}),
            json!({"a": 1, "q": true}),
        ),
        "branches" => (
            Agent::new(vec![
                S::tool("seed", "echo").with(lit(json!(["s"]))).save("log").next(par(&["a", "b"], "j")),
                S::ask("a", AskSpec::new("Go?")).save("ok").next(to("a2")),
                S::tool("a2", "echo").with(lit(json!(["a"]))).save("log").next(to("j")),
                S::tool("b", "slow").with(lit(json!(["b"]))).save("log").next(to("j")),
                S::ret("j", obj([("log", ex("$log")), ("ok", ex("$ok"))])),
            ])
            .list("log"),
            json!({"a": "no"}),
            json!({"log": ["s", "a", "b"], "ok": false}),
        ),
        "need_all" => (
            Agent::new(vec![S::ask("q", AskSpec::new("Go?").to(&["alice", "bob"]).all()), S::ret("r", ex("$q"))])
                .people(&["alice", "bob"]),
            json!({"q@alice": "yes", "q@bob": "no"}),
            json!({"alice": true, "bob": false}),
        ),
        "loop" => (
            Agent::new(vec![
                // After the third `n`, the run leaves the cycle without asking again.
                S::tool("n", "echo")
                    .with(ex("$run.runs.n"))
                    .save("count")
                    .cases(vec![(P::Value(json!(3)), to("done")), (P::Any, to("again"))]),
                S::ask("again", AskSpec::new("Again?"))
                    .cases(vec![(P::Value(json!(true)), to("n")), (P::Any, to("done"))]),
                S::ret("done", ex("$count")),
            ])
            .field("count", agenz_model::FieldType::Sum { of: agenz_model::NumTy::Int }),
            json!({"again": "yes"}),
            // `n` ran three times: 1 + 2 + 3.
            json!(6),
        ),
        _ => unreachable!(),
    }
}

/// A run paused by one engine is resumed by a fresh engine over the same store (the
/// way a server restart or another worker would), with the same result.
#[rstest]
#[case::linear("linear", 1)]
#[case::branches("branches", 1)]
#[case::need_all("need_all", 1)]
#[case::loop_pauses_each_time("loop", 2)]
#[tokio::test(start_paused = true)]
async fn resume_in_a_fresh_engine(#[case] name: &str, #[case] pauses: usize) {
    let store = MemStore::new();
    let (agent, answers, output) = pausing(name);
    let first = H::on_store(agent.clone(), host(), Setup::default(), store.clone());
    let mut r = first.run("").await;
    for _ in 0..pauses {
        assert_eq!(r.status, RunStatus::Paused, "{r:?}");
        let cp = store.get(r.run_id).unwrap();
        assert_eq!(cp.status, RunStatus::Paused);
        assert!(cp.threads.iter().any(|t| t.status == ThreadStatus::Paused && t.progress.is_some()));
        // A new engine, sharing nothing but the store.
        let fresh = H::on_store(agent.clone(), host(), Setup::default(), store.clone());
        r = fresh.resume(&r, answers.clone()).await;
    }
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(r.output, Some(output));
    // The fresh engine sees the same result through the store.
    let fresh = H::on_store(agent, host(), Setup::default(), store.clone());
    assert_eq!(fresh.engine.get(r.run_id).await.unwrap().unwrap(), r);
}

/// A checkpoint written by another version of the agent resumes only with
/// `allow_upgrade`, and only when it fits the new version.
#[rstest]
#[case::same_agent_new_step(true, true)]
#[case::without_allow_upgrade(false, false)]
#[tokio::test]
async fn upgrade(#[case] allow: bool, #[case] ok: bool) {
    let store = MemStore::new();
    let v1 = Agent::new(vec![S::ask("q", AskSpec::new("Go?")), S::ret("r", ex("$q"))]);
    let v2 = Agent::new(vec![
        S::ask("q", AskSpec::new("Go?")),
        S::tool("extra", "echo").with(lit(json!("x"))),
        S::ret("r", obj([("q", ex("$q")), ("extra", ex("$extra"))])),
    ]);
    let h1 = H::on_store(v1, host(), Setup::default(), store.clone());
    let r = h1.run("").await;
    let h2 = H::on_store(v2, host(), Setup::default(), store.clone());
    let mut opts = h2.opts();
    opts.allow_upgrade = allow;
    let Value::Object(m) = json!({"q": "yes"}) else { unreachable!() };
    let res = h2.engine.resume(r.run_id, m, opts).await;
    if ok {
        assert_eq!(res.unwrap().output, Some(json!({"q": true, "extra": "x"})));
    } else {
        assert!(matches!(res, Err(EngineError::IncompatibleCheckpoint(_))), "{res:?}");
        assert_eq!(store.get(r.run_id).unwrap().status, RunStatus::Paused);
    }
}

/// A checkpoint whose paused step no longer exists cannot be upgraded.
#[tokio::test]
async fn upgrade_refuses_a_missing_step() {
    let store = MemStore::new();
    let v1 = Agent::new(vec![S::ask("q", AskSpec::new("Go?"))]);
    let v2 = Agent::new(vec![S::ask("other", AskSpec::new("Go?"))]);
    let r = H::on_store(v1, host(), Setup::default(), store.clone()).run("").await;
    let h2 = H::on_store(v2, host(), Setup::default(), store.clone());
    let mut opts = h2.opts();
    opts.allow_upgrade = true;
    let Value::Object(m) = json!({}) else { unreachable!() };
    let res = h2.engine.resume(r.run_id, m, opts).await;
    assert!(matches!(res, Err(EngineError::IncompatibleCheckpoint(_))), "{res:?}");
}
