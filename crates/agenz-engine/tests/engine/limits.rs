//! Limits, `on_limit`, timeouts, cancellation and `stopped_by`.

use std::time::Duration;

use agenz_model::{ErrorKind, Limits, OnLimit, RunStatus};
use agenz_testkit::{FakeClock, FnHost};
use rstest::rstest;
use serde_json::{Value, json};

use crate::common::*;

fn host() -> FnHost {
    FnHost::new().tool("echo", Ok).slow_tool("slow", Duration::from_millis(100), Ok)
}

/// A step that loops on itself, counting its runs; with `out`, it leaves after that
/// many runs.
fn looping(out: Option<i64>) -> Vec<S> {
    let mut cases = vec![(P::Any, to("loop"))];
    if let Some(n) = out {
        cases.insert(0, (P::Value(json!(n)), to("after")));
    }
    let s = S::tool("loop", "echo").with(ex("$run.runs.loop")).cases(cases);
    vec![s, S::ret("after", obj([("loops", ex("$loop"))]))]
}

fn limits(f: impl Fn(&mut Limits) + 'static) -> impl FnOnce(&mut Limits) {
    move |l| f(l)
}

struct Case {
    agent: Agent,
    status: RunStatus,
    stopped_by: Option<&'static str>,
    error: Option<ErrorKind>,
    /// `output` for completed runs, `partial` for stopped ones.
    value: Option<Value>,
    steps: u32,
}

fn case(
    agent: Agent,
    status: RunStatus,
    stopped_by: Option<&'static str>,
    error: Option<ErrorKind>,
    value: Option<Value>,
    steps: u32,
) -> Case {
    Case { agent, status, stopped_by, error, value, steps }
}

#[rstest]
#[case::max_steps_fails(case(
    Agent::new(looping(None)).limits(limits(|l| { l.max_steps = 5; l.max_runs = 1000; })),
    RunStatus::Failed, Some("max_steps"), Some(ErrorKind::Limit), None, 5))]
#[case::max_steps_stops(case(
    Agent::new(looping(None)).limits(limits(|l| { l.max_steps = 5; l.max_runs = 1000; l.on_limit = OnLimit::Stop; })),
    RunStatus::Stopped, Some("max_steps"), None, Some(json!(5)), 5))]
#[case::default_max_runs_ends_a_cycle(case(
    Agent::new(looping(None)),
    RunStatus::Completed, Some("max_runs:loop"), None, Some(json!(5)), 5))]
#[case::default_max_steps_bounds_a_cycle(case(
    Agent::new(looping(None)).limits(limits(|l| l.max_runs = 1000)),
    RunStatus::Failed,
    Some("max_steps"),
    Some(ErrorKind::Limit),
    None,
    100
))]
#[case::run_count_routes_out(case(
    Agent::new(looping(Some(3))),
    RunStatus::Completed, None, None, Some(json!({"loops": 3})), 4))]
#[case::step_timeout_fails_the_run(case(
    Agent::new(vec![S::tool("s", "slow").timeout(50)]),
    RunStatus::Failed, Some("timeout:s"), Some(ErrorKind::Timeout), None, 1))]
#[case::limits_step_timeout_is_the_default(case(
    Agent::new(vec![S::tool("s", "slow")]).limits(limits(|l| l.step_timeout = agenz_model::Dur::from_millis(50))),
    RunStatus::Failed, Some("timeout:s"), Some(ErrorKind::Timeout), None, 1))]
#[case::step_timeout_skipped(case(
    Agent::new(vec![S::tool("s", "slow").timeout(50).on_error(OE::Skip), S::ret("r", obj([("s", ex("$s"))]))]),
    RunStatus::Completed, None, None, Some(json!({"s": null})), 2))]
#[case::working_time_fails(case(
    Agent::new(vec![S::tool("a", "slow"), S::tool("b", "slow")])
        .limits(limits(|l| l.timeout = agenz_model::Dur::from_millis(150))),
    RunStatus::Failed, Some("timeout"), Some(ErrorKind::Timeout), None, 2))]
#[case::working_time_stops(case(
    Agent::new(vec![S::tool("a", "slow").with(lit(json!("A"))), S::tool("b", "slow")])
        .limits(limits(|l| { l.timeout = agenz_model::Dur::from_millis(150); l.on_limit = OnLimit::Stop; })),
    RunStatus::Stopped, Some("timeout"), None, Some(json!("A")), 2))]
#[case::tool_timeout_with_retries(case(
    Agent::new(vec![S::tool("s", "slow")]).tool(ToolSpec::new("slow").timeout(40).retries(2)),
    RunStatus::Failed, Some("timeout:s"), Some(ErrorKind::Timeout), None, 1))]
#[tokio::test(start_paused = true)]
async fn limits_table(#[case] c: Case) {
    let h = H::new(c.agent, host(), Mocks::new());
    let r = h.run("").await;
    assert_eq!(r.status, c.status, "{r:?}");
    assert_eq!(r.meta.stopped_by.as_deref(), c.stopped_by);
    assert_eq!(r.error.as_ref().map(|e| e.kind), c.error, "{:?}", r.error);
    let value = if c.status == RunStatus::Stopped { r.partial.clone() } else { r.output.clone() };
    assert_eq!(value, c.value);
    assert_eq!(r.meta.steps, c.steps);
}

/// Tool retries: each attempt has the tool's timeout.
#[tokio::test(start_paused = true)]
async fn tool_retries_count_attempts() {
    let agent = Agent::new(vec![S::tool("s", "slow")]).tool(ToolSpec::new("slow").timeout(40).retries(2));
    let h = H::new(agent, host(), Mocks::new());
    let r = h.run("").await;
    assert_eq!(r.status, RunStatus::Failed);
    assert_eq!(h.host.tool_calls().len(), 3);
}

/// Cancelling a running run stops it with `stopped_by: cancelled`; cancelling a paused
/// run in the store does the same.
#[tokio::test(start_paused = true)]
async fn cancel_running_and_paused() {
    let h =
        H::new(Agent::new(vec![S::tool("a", "echo").with(lit(json!(1))), S::tool("b", "slow")]), host(), Mocks::new());
    let stream = h.engine.stream(Default::default(), h.opts());
    tokio::time::sleep(Duration::from_millis(50)).await;
    stream.cancel();
    let r = stream.result().await.unwrap();
    assert_eq!(r.status, RunStatus::Stopped, "{r:?}");
    assert_eq!(r.meta.stopped_by.as_deref(), Some("cancelled"));
    assert_eq!(r.partial, Some(json!(1)));

    let h = H::new(Agent::new(vec![S::ask("q", AskSpec::new("Go?"))]), host(), Mocks::new());
    let r = h.run("").await;
    assert_eq!(r.status, RunStatus::Paused);
    let c = h.engine.cancel(r.run_id).await.unwrap().unwrap();
    assert_eq!(c.status, RunStatus::Stopped);
    assert_eq!(c.meta.stopped_by.as_deref(), Some("cancelled"));
    assert!(h.store.get(r.run_id).unwrap().pending.is_empty());
}

/// `wait_timeout` runs from the start of the run and is checked when a paused run is
/// resumed or read.
#[rstest]
#[case::fail(OnLimit::Fail, RunStatus::Failed)]
#[case::stop(OnLimit::Stop, RunStatus::Stopped)]
#[tokio::test]
async fn wait_timeout(#[case] on_limit: OnLimit, #[case] status: RunStatus) {
    let clock = FakeClock::at(1_000);
    let agent = Agent::new(vec![S::ask("q", AskSpec::new("Go?"))]).limits(move |l| {
        l.wait_timeout = agenz_model::Dur::from_secs(60);
        l.on_limit = on_limit;
    });
    let h = H::with(agent, host(), Setup { clock: Some(clock.clone()), ..Default::default() });
    let r = h.run("").await;
    assert_eq!(r.status, RunStatus::Paused);
    clock.advance(30_000);
    assert_eq!(h.engine.get(r.run_id).await.unwrap().unwrap().status, RunStatus::Paused);
    clock.advance(31_000);
    let g = h.engine.get(r.run_id).await.unwrap().unwrap();
    assert_eq!(g.status, status, "{g:?}");
    assert_eq!(g.meta.stopped_by.as_deref(), Some("wait_timeout"));
    let Value::Object(m) = json!({"q": "yes"}) else { unreachable!() };
    assert!(h.engine.resume(r.run_id, m, h.opts()).await.is_err());
}

/// Time spent waiting for people does not count as working time.
#[tokio::test(start_paused = true)]
async fn asking_is_not_working_time() {
    let agent = Agent::new(vec![S::ask("q", AskSpec::new("Go?")), S::tool("b", "slow")])
        .limits(limits(|l| l.timeout = agenz_model::Dur::from_millis(150)));
    let h = H::new(agent, host(), Mocks::new());
    let r = h.run("").await;
    tokio::time::sleep(Duration::from_secs(10)).await;
    let r = h.resume(&r, json!({"q": "yes"})).await;
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert!(r.meta.active_time_ms < 150, "{}", r.meta.active_time_ms);
}
