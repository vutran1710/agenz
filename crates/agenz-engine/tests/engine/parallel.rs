//! Branch threads: forks, joins, `wait:`, merge order, detached branches, failures and
//! the end of the run.

use std::time::Duration;

use agenz_model::{ErrorKind, Event, FieldType, HostError, RunStatus, Ty};
use agenz_testkit::FnHost;
use rstest::rstest;
use serde_json::{Value, json};

use crate::common::*;

fn host() -> FnHost {
    FnHost::new()
        .tool("echo", Ok)
        .tool("boom", |_| Err(HostError::failed("boom")))
        .slow_tool("slow100", Duration::from_millis(100), Ok)
        .slow_tool("slow200", Duration::from_millis(200), Ok)
        .slow_tool("slow300", Duration::from_millis(300), Ok)
}

/// A branch step: `tool` with `value`, saved to `field`, then to `next`.
fn leg(id: &str, tool: &str, value: Value, field: &str, next: &str) -> S {
    S::tool(id, tool).with(lit(value)).save(field).next(to(next))
}

fn fork(branches: &[&str], join: &str) -> S {
    S::route("f").next(par(branches, join))
}

struct Case {
    agent: Agent,
    status: RunStatus,
    output: Option<Value>,
    error: Option<ErrorKind>,
    /// Virtual time the run takes, in ms (from, to).
    took: (u64, u64),
}

fn done(agent: Agent, output: Value, took: (u64, u64)) -> Case {
    Case { agent, status: RunStatus::Completed, output: Some(output), error: None, took }
}

fn failed(agent: Agent, kind: ErrorKind) -> Case {
    Case { agent, status: RunStatus::Failed, output: None, error: Some(kind), took: (0, 1000) }
}

#[rstest]
#[case::wait_all(done(
    Agent::new(vec![
        fork(&["a", "b"], "j"),
        leg("a", "slow100", json!("A"), "x", "j"),
        leg("b", "slow200", json!("B"), "y", "j"),
        S::ret("j", obj([("x", ex("$x")), ("y", ex("$y"))])),
    ]),
    json!({"x": "A", "y": "B"}), (200, 201)))]
#[case::merge_in_branch_order_not_delivery_order(done(
    Agent::new(vec![
        fork(&["a", "b", "c"], "j"),
        leg("a", "slow200", json!("A"), "log", "j"),
        leg("b", "echo", json!("B"), "log", "j"),
        leg("c", "slow100", json!(["C1", "C2"]), "log", "j"),
        S::ret("j", ex("$log")),
    ]).list("log"),
    json!(["A", "B", "C1", "C2"]), (200, 201)))]
#[case::wait_first_masks_the_others_and_cancels_them(done(
    Agent::new(vec![
        fork(&["a", "b"], "j"),
        leg("a", "slow300", json!("A"), "x", "j"),
        leg("b", "slow100", json!("B"), "y", "j"),
        S::ret("j", obj([("x", ex("$x")), ("y", ex("$y"))])).wait(W::First),
    ]),
    json!({"x": null, "y": "B"}), (100, 101)))]
#[case::wait_list_waits_for_the_listed_steps(done(
    Agent::new(vec![
        fork(&["a", "b"], "j"),
        leg("a", "slow100", json!("A"), "x", "a2"),
        leg("a2", "slow100", json!("A2"), "x2", "j"),
        leg("b", "slow300", json!("B"), "y", "j"),
        S::ret("j", obj([("x", ex("$x2")), ("y", ex("$y"))])).wait(W::Steps(vec!["a2".into()])),
    ]),
    json!({"x": "A2", "y": null}), (200, 201)))]
#[case::wait_list_still_merges_delivered_others(done(
    Agent::new(vec![
        fork(&["a", "b"], "j"),
        leg("a", "slow200", json!("A"), "x", "j"),
        leg("b", "slow100", json!("B"), "y", "j"),
        S::ret("j", obj([("x", ex("$x")), ("y", ex("$y"))])).wait(W::Steps(vec!["a".into()])),
    ]),
    json!({"x": "A", "y": "B"}), (200, 201)))]
#[case::a_join_reading_nothing_does_not_wait(done(
    Agent::new(vec![
        fork(&["a", "b"], "j"),
        leg("a", "slow100", json!("A"), "x", "j"),
        leg("b", "slow200", json!("B"), "y", "j"),
        S::tool("j", "echo").with(lit(json!("j"))),
        S::ret("k", obj([("x", ex("$x")), ("y", ex("$y"))])),
    ]),
    json!({"x": "A", "y": "B"}), (200, 201)))]
#[case::the_run_waits_for_unread_branches(done(
    Agent::new(vec![
        fork(&["a", "b"], "j"),
        leg("a", "slow100", json!("A"), "x", "j"),
        leg("b", "slow300", json!("B"), "y", "j"),
        S::tool("j", "echo").with(lit(json!("done"))).end(),
    ]),
    json!("done"), (300, 301)))]
#[case::skip_inside_a_branch_carries_on(done(
    Agent::new(vec![
        fork(&["a", "b"], "j"),
        S::tool("a", "boom").save("x").on_error(OE::Skip).next(to("j")),
        leg("b", "echo", json!("B"), "y", "j"),
        S::ret("j", obj([("x", ex("$x")), ("y", ex("$y"))])),
    ]),
    json!({"x": null, "y": "B"}), (0, 1)))]
#[case::skip_at_the_join_consumes_the_failure(done(
    Agent::new(vec![
        fork(&["a", "b"], "j"),
        S::tool("a", "boom").save("x").next(to("j")),
        leg("b", "echo", json!("B"), "y", "j"),
        S::tool("j", "echo").with(ex("$x")).on_error(OE::Skip),
        S::ret("k", obj([("j", ex("$j")), ("y", ex("$y"))])),
    ]),
    json!({"j": null, "y": "B"}), (0, 1)))]
#[case::a_failed_branch_fails_the_step_that_reads_it(failed(
    Agent::new(vec![
        fork(&["a", "b"], "j"),
        S::tool("a", "boom").save("x").next(to("j")),
        leg("b", "slow100", json!("B"), "y", "j"),
        S::ret("j", obj([("x", ex("$x")), ("y", ex("$y"))])),
    ]),
    ErrorKind::Host))]
#[case::a_failed_unread_branch_fails_the_run_at_the_end(failed(
    Agent::new(vec![
        fork(&["a", "b"], "j"),
        S::tool("a", "boom").save("x").next(to("j")),
        leg("b", "echo", json!("B"), "y", "j"),
        S::tool("j", "echo").with(lit(json!("done"))).end(),
    ]),
    ErrorKind::Host))]
#[case::a_fork_in_a_cycle_starts_a_new_group(done(
    Agent::new(vec![
        S::route("f").next(par(&["a", "b"], "j")).max_runs(3, OM::Fail),
        leg("a", "echo", json!(1), "n", "j"),
        leg("b", "slow100", json!(10), "n", "j"),
        S::tool("j", "echo").with(ex("$n")).cases(vec![(P::Value(json!(11)), to("f")), (P::Any, T::End)]),
    ]).field("n", FieldType::Sum { of: agenz_model::NumTy::Int }),
    json!(22), (200, 201)))]
#[case::a_branch_may_fork_again(done(
    Agent::new(vec![
        fork(&["a", "b"], "j"),
        S::route("a").next(par(&["a1", "a2"], "aj")),
        leg("a1", "slow100", json!("A1"), "log", "aj"),
        leg("a2", "echo", json!("A2"), "log", "aj"),
        S::tool("aj", "echo").with(ex("$log")).save("inner").next(to("j")),
        leg("b", "echo", json!("B"), "log", "j"),
        S::ret("j", obj([("log", ex("$log")), ("inner", ex("$inner"))])),
    ]).list("log"),
    json!({"log": ["A1", "A2", "B"], "inner": ["A1", "A2"]}), (100, 101)))]
#[tokio::test(start_paused = true)]
async fn parallel(#[case] c: Case) {
    let h = H::new(c.agent, host(), Mocks::new());
    let t0 = tokio::time::Instant::now();
    let r = h.run("").await;
    let took = t0.elapsed().as_millis() as u64;
    assert_eq!(r.status, c.status, "{r:?}");
    assert_eq!(r.output, c.output);
    assert_eq!(r.error.as_ref().map(|e| e.kind), c.error, "{:?}", r.error);
    assert!(took >= c.took.0 && took < c.took.1, "took {took}ms, expected {:?}", c.took);
    let cp = h.store.get(r.run_id).unwrap();
    assert!(cp.threads.is_empty() && cp.pending.is_empty());
}

/// Branch steps carry their thread id in events; the main thread's do not.
#[tokio::test(start_paused = true)]
async fn branch_events_carry_the_thread_id() {
    let agent = Agent::new(vec![
        fork(&["a", "b"], "j"),
        leg("a", "slow100", json!("A"), "x", "j"),
        leg("b", "slow200", json!("B"), "y", "j"),
        S::ret("j", obj([("x", ex("$x")), ("y", ex("$y"))])),
    ]);
    let h = H::new(agent, host(), Mocks::new());
    let r = h.run("").await;
    assert_eq!(r.status, RunStatus::Completed);
    assert_eq!(h.started(), ["f", "a@1", "b@2", "j"]);
    let ended: Vec<String> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match &e.event {
            Event::StepEnded { step, branch, .. } => {
                Some(format!("{step}{}", branch.map(|b| format!("@{b}")).unwrap_or_default()))
            }
            Event::ToolCalled { step, branch: Some(b), .. } => Some(format!("tool:{step}@{b}")),
            _ => None,
        })
        .collect();
    assert_eq!(ended, ["f", "tool:a@1", "a@1", "tool:b@2", "b@2", "j"]);
    // Branch writes reach the main state only through the merge.
    let updated: Vec<String> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match &e.event {
            Event::StateUpdated { field, .. } => Some(field.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(updated, ["x", "y"]);
}

/// A branch's own view: the snapshot at the fork plus its own writes, never a sibling's.
#[tokio::test(start_paused = true)]
async fn branches_see_their_snapshot() {
    let agent = Agent::new(vec![
        S::tool("seed", "echo").with(lit(json!(1))).save("n").next(par(&["a", "b"], "j")),
        S::tool("a", "echo").with(ex("$n + 10")).save("n").next(to("a2")),
        S::tool("a2", "echo").with(ex("$n")).save("seen_a").next(to("j")),
        S::tool("b", "slow100").with(ex("$n")).save("seen_b").next(to("j")),
        S::ret("j", obj([("a", ex("$seen_a")), ("b", ex("$seen_b")), ("n", ex("$n"))])),
    ])
    .field("n", FieldType::Last { of: Ty::Int });
    let h = H::new(agent, host(), Mocks::new());
    let r = h.run("").await;
    assert_eq!(r.output, Some(json!({"a": 11, "b": 1, "n": 11})), "{r:?}");
}
