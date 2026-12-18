//! One thread: default `next`, targets, cases and `match:`, checks, `on_error`, saves
//! through reducers, and each action.

use agenz_engine::MockReply;
use agenz_model::{ErrorKind, FieldType, HostError, NumTy, RunStatus, Ty};
use agenz_testkit::FnHost;
use rstest::rstest;
use serde_json::{Value, json};

use crate::common::*;

fn host() -> FnHost {
    FnHost::new().tool("echo", Ok).tool("boom", |_| Err(HostError::failed("boom"))).handler("add", |with, view| {
        let base = view.get("a").and_then(|a| a["v"].as_i64()).unwrap_or(0);
        Ok(json!(base + with["by"].as_i64().unwrap_or(0)))
    })
}

fn echo(id: &str, v: V) -> S {
    S::tool(id, "echo").with(v)
}

struct Case {
    agent: Agent,
    mocks: Mocks,
    steps: &'static [&'static str],
    status: RunStatus,
    output: Option<Value>,
    error: Option<ErrorKind>,
}

fn ok(agent: Agent, mocks: Mocks, steps: &'static [&'static str], output: Value) -> Case {
    Case { agent, mocks, steps, status: RunStatus::Completed, output: Some(output), error: None }
}

fn failed(agent: Agent, mocks: Mocks, steps: &'static [&'static str], kind: ErrorKind) -> Case {
    Case { agent, mocks, steps, status: RunStatus::Failed, output: None, error: Some(kind) }
}

#[rstest]
#[case::default_next_runs_steps_in_order(ok(
    Agent::new(vec![
        echo("a", obj([("v", lit(json!(1)))])),
        echo("b", obj([("v", ex("$a.v + 1"))])),
        S::ret("c", ex("$b.v * 10")),
    ]),
    Mocks::new(), &["a", "b", "c"], json!(20)))]
#[case::output_is_the_last_result(ok(
    Agent::new(vec![echo("a", lit(json!("x"))), echo("b", lit(json!("y")))]),
    Mocks::new(), &["a", "b"], json!("y")))]
#[case::next_end_stops_early(ok(
    Agent::new(vec![echo("a", lit(json!("x"))).end(), echo("b", lit(json!("y")))]),
    Mocks::new(), &["a"], json!("x")))]
#[case::next_step_jumps(ok(
    Agent::new(vec![
        echo("a", lit(json!(1))).next(to("c")),
        echo("b", lit(json!(2))),
        echo("c", ex("$a + 2")),
    ]),
    Mocks::new(), &["a", "c"], json!(3)))]
#[case::route_keeps_the_last_result(ok(
    Agent::new(vec![echo("a", lit(json!(7))), S::route("r").end()]),
    Mocks::new(), &["a", "r"], json!(7)))]
#[case::classify_cases_pick_the_category(ok(
    Agent::new(vec![
        S::classify("kind", ex("$input"), &["refund", "other"])
            .cases(vec![(P::Choice("refund".into()), to("r")), (P::Any, to("o"))]),
        S::ret("r", lit(json!("R"))),
        S::ret("o", lit(json!("O"))),
    ]),
    Mocks::new().value("kind", json!("refund")), &["kind", "r"], json!("R")))]
#[case::classify_below_min_confidence_takes_the_last_case(ok(
    Agent::new(vec![
        S::classify("kind", ex("$input"), &["refund", "other"]).min_confidence(0.8)
            .cases(vec![(P::Choice("refund".into()), to("r")), (P::Any, to("u"))]),
        S::ret("r", lit(json!("R"))),
        S::ret("u", lit(json!("U"))),
    ]),
    Mocks::new().on("kind", MockReply { confidence: vec![0.5], ..MockReply::value(json!("refund")) }),
    &["kind", "u"], json!("U")))]
#[case::cases_on_a_value(ok(
    Agent::new(vec![
        S::prompt("p", "score {{ $input }}").returns(Ty::Int)
            .cases(vec![(P::Value(json!(3)), to("three")), (P::Any, to("other"))]),
        S::ret("three", lit(json!("three"))),
        S::ret("other", lit(json!("other"))),
    ]),
    Mocks::new().value("p", json!(3)), &["p", "three"], json!("three")))]
#[case::match_on_a_tuple(ok(
    Agent::new(vec![
        echo("a", obj([("v", lit(json!(1))), ("ok", lit(json!(true)))])),
        S::route("r")
            .matching(vec![ex("$a.v"), ex("$a.ok")])
            .cases(vec![
                (P::Tuple(vec![P::Value(json!(1)), P::Value(json!(false))]), to("no")),
                (P::Tuple(vec![P::Value(json!(1)), P::Any]), to("yes")),
            ]),
        S::ret("no", lit(json!("no"))),
        S::ret("yes", lit(json!("yes"))),
    ]),
    Mocks::new(), &["a", "r", "yes"], json!("yes")))]
#[case::no_case_matches(failed(
    Agent::new(vec![
        echo("a", lit(json!("z"))).cases(vec![(P::Value(json!("x")), to("b"))]),
        echo("b", lit(json!(1))),
    ]),
    Mocks::new(), &["a"], ErrorKind::Eval))]
#[case::check_passes(ok(
    Agent::new(vec![echo("a", lit(json!(5))), echo("b", ex("$a")).check("$a", Ty::Int, Some("$_ > 3"))]),
    Mocks::new(), &["a", "b"], json!(5)))]
#[case::check_fails(failed(
    Agent::new(vec![echo("a", lit(json!(2))), echo("b", ex("$a")).check("$a", Ty::Int, Some("$_ > 3"))]),
    Mocks::new(), &["a", "b"], ErrorKind::Check))]
#[case::check_type_fails(failed(
    Agent::new(vec![echo("a", lit(json!("x"))), echo("b", ex("$a")).check("$a", Ty::Int, None)]),
    Mocks::new(), &["a", "b"], ErrorKind::Check))]
#[case::on_error_fail(failed(
    Agent::new(vec![S::tool("a", "boom"), echo("b", lit(json!(1)))]),
    Mocks::new(), &["a"], ErrorKind::Host))]
#[case::on_error_skip_gives_null(ok(
    Agent::new(vec![S::tool("a", "boom").on_error(OE::Skip), echo("b", obj([("a", ex("$a"))]))]),
    Mocks::new(), &["a", "b"], json!({"a": null})))]
#[case::on_error_goto(ok(
    Agent::new(vec![
        S::tool("a", "boom").on_error(OE::Goto("fix".into())),
        S::ret("b", lit(json!("b"))),
        S::ret("fix", lit(json!("fixed"))),
    ]),
    Mocks::new(), &["a", "fix"], json!("fixed")))]
#[case::run_handler_gets_with_and_state(ok(
    Agent::new(vec![
        echo("a", obj([("v", lit(json!(40)))])),
        S::run("h", "add").with(obj([("by", lit(json!(2)))])),
    ]),
    Mocks::new(), &["a", "h"], json!(42)))]
#[case::prompt_returns_structured_output(ok(
    Agent::new(vec![S::prompt("p", "hi").returns(Ty::record([("n".to_string(), Ty::Int)]))]),
    Mocks::new().value("p", json!("{\"n\": 4}")), &["p"], json!({"n": 4})))]
#[case::prompt_invalid_output(failed(
    Agent::new(vec![S::prompt("p", "hi").returns(Ty::Int)]),
    Mocks::new().value("p", json!("not a number")), &["p"], ErrorKind::InvalidOutput))]
#[case::prompt_reruns_in_a_cycle(ok(
    Agent::new(vec![
        S::prompt("p", "hi").returns(Ty::Int).save("n").max_runs(3, OM::Stop)
            .cases(vec![(P::Value(json!(3)), T::End), (P::Any, to("p"))]),
    ]),
    Mocks::new().value("p", json!(1)).value("p", json!(2)).value("p", json!(3)),
    &["p", "p", "p"], json!(3)))]
#[tokio::test]
async fn flow(#[case] c: Case) {
    let h = H::new(c.agent, host(), c.mocks);
    let r = h.run("hello").await;
    assert_eq!(r.status, c.status, "{r:?}");
    assert_eq!(h.steps(), c.steps);
    assert_eq!(r.output, c.output);
    assert_eq!(r.error.as_ref().map(|e| e.kind), c.error, "{:?}", r.error);
    assert_eq!(r.meta.steps as usize, c.steps.len());
}

/// Saving goes through the field's reducer; a list saved into a list field adds each
/// item.
#[rstest]
#[case::last(FieldType::Last { of: Ty::Json }, &[json!(1), json!([2, 3])], json!([2, 3]))]
#[case::list_adds_items(FieldType::List { of: Ty::Json }, &[json!(1), json!([2, 3])], json!([1, 2, 3]))]
#[case::unique_list(FieldType::Set { of: Ty::Json }, &[json!([2, 1]), json!([1, 3])], json!([1, 2, 3]))]
#[case::sum(FieldType::Sum { of: NumTy::Int }, &[json!(2), json!(5)], json!(7))]
#[case::max(FieldType::Max { of: NumTy::Int }, &[json!(9), json!(5)], json!(9))]
#[tokio::test]
async fn saves_through_reducers(#[case] ft: FieldType, #[case] writes: &[Value], #[case] expected: Value) {
    let steps =
        writes.iter().enumerate().map(|(i, w)| echo(&format!("s{i}"), lit(w.clone())).save("f")).collect::<Vec<_>>();
    let h = H::new(Agent::new(steps).field("f", ft), host(), Mocks::new());
    let r = h.run("").await;
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(h.state(&r)["f"], expected);
}

/// `$name` sees the step's input (what the step before it passed on), what the user
/// typed, context and counters; unset fields read as null.
#[tokio::test]
async fn scope_reads() {
    let agent = Agent::new(vec![
        echo("a", lit(json!(1))).max_runs(2, OM::Fail),
        S::ret(
            "out",
            obj([
                ("input", ex("$input")),
                ("typed", ex("$run.input")),
                ("ctx", ex("$context.tenant")),
                ("runs", ex("$run.runs.a")),
                ("steps", ex("$run.steps")),
                ("unset", ex("$never")),
            ]),
        ),
        echo("never", lit(json!(0))),
    ]);
    let h = H::new(agent, host(), Mocks::new());
    let mut ctx = serde_json::Map::new();
    ctx.insert("tenant".into(), json!("acme"));
    let r = h.engine.start(agenz_model::RunInput { input: "hi".into(), context: ctx }, h.opts()).await.unwrap();
    assert_eq!(r.output, Some(json!({"input": 1, "typed": "hi", "ctx": "acme", "runs": 1, "steps": 2, "unset": null})));
}
