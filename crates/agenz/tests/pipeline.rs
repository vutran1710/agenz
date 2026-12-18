//! Steps as a pipeline: each step receives what the step before it passed on, as
//! `$input`; the first step receives what the user typed, `$run.input` anywhere.
//! Every tool here records the input it was called with.

use std::sync::{Arc, Mutex};

use agenz::{AgentBuilder, Checkpoints, RunStatus};
use rstest::rstest;
use serde_json::{Map, Value, json};

type Calls = Arc<Mutex<Vec<(String, Value)>>>;

const MAKE: &str = r#"
name: pipe
types:
  Lookup: { order_id: text }
tools:
  make: {}
  lookup: { input: Lookup }
  echo: {}
  echo2: {}
"#;

/// A tool with no `with:` and a declared `input:` is sent what the step received.
const TOOL_DEFAULT: &str = r#"
steps:
  first:
    tool: make
  second:
    tool: lookup
"#;

/// A routing step only decides: the next step receives what it received.
const ROUTE: &str = r#"
steps:
  first:
    tool: make
  check:
    match: $input.order_id
    next:
      "A-1": show
      _: show
  show:
    tool: echo
    with: { got: $input, typed: $run.input }
"#;

/// Each parallel branch receives what the forking step passed on.
const BRANCHES: &str = r#"
steps:
  first:
    tool: make
    next: [a, b]
  a:
    tool: echo
    with: { got: $input }
    next: both
  b:
    tool: echo2
    with: { got: $input }
    next: both
  both:
    return: { a: $a, b: $b }
"#;

/// A step skipped by `on_error: skip` passes on what it received.
const SKIP: &str = r#"
steps:
  first:
    tool: make
  broken:
    tool: lookup
    with: { order_id: bad }
    on_error: skip
  show:
    tool: echo
    with: { got: $input }
"#;

fn host(head: &str, steps: &str, calls: Calls, store: Option<Checkpoints>) -> agenz::Agent {
    let src = format!("{head}{steps}");
    let mut b = AgentBuilder::from_source(&src, None).env_map(std::iter::empty());
    if let Some(s) = store {
        b = b.checkpoints(s);
    }
    for name in ["make", "lookup", "echo", "echo2"] {
        let calls = calls.clone();
        b = b.tool(name, move |input: Value, _| {
            let calls = calls.clone();
            async move {
                calls.lock().unwrap().push((name.to_string(), input.clone()));
                match name {
                    "make" => Ok(json!({ "order_id": "A-1" })),
                    "lookup" if input["order_id"] == "bad" => Err(agenz::model::HostError::failed("bad order id")),
                    "lookup" => Ok(json!({ "status": "shipped" })),
                    _ => Ok(json!({ "echo": input })),
                }
            }
        });
    }
    b.build().unwrap_or_else(|e| panic!("{e}"))
}

fn calls_to(calls: &Calls, tool: &str) -> Vec<Value> {
    calls.lock().unwrap().iter().filter(|(t, _)| t == tool).map(|(_, v)| v.clone()).collect()
}

#[rstest]
#[case::tool_without_with_gets_the_input(TOOL_DEFAULT, "lookup", json!({ "order_id": "A-1" }))]
#[case::route_passes_its_input_through(ROUTE, "echo", json!({ "got": { "order_id": "A-1" }, "typed": "refund A-1" }))]
#[case::branch_a_gets_the_fork_output(BRANCHES, "echo", json!({ "got": { "order_id": "A-1" } }))]
#[case::branch_b_gets_the_fork_output(BRANCHES, "echo2", json!({ "got": { "order_id": "A-1" } }))]
#[case::skipped_step_passes_its_input_on(SKIP, "echo", json!({ "got": { "order_id": "A-1" } }))]
#[tokio::test]
async fn steps_receive_what_the_step_before_passed_on(
    #[case] steps: &str,
    #[case] tool: &str,
    #[case] expected: Value,
) {
    let calls: Calls = Arc::default();
    let agent = host(MAKE, steps, calls.clone(), None);
    let r = agent.run("refund A-1").await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(calls_to(&calls, tool), vec![expected]);
}

#[tokio::test]
async fn the_first_step_receives_what_the_user_typed() {
    let calls: Calls = Arc::default();
    let agent = host(MAKE, "\nsteps:\n  show:\n    tool: echo\n    with: { got: $input }\n", calls.clone(), None);
    agent.run("refund A-1").await.unwrap();
    assert_eq!(calls_to(&calls, "echo"), vec![json!({ "got": "refund A-1" })]);
}

/// A paused step resumed in another process still receives what it received before.
#[tokio::test]
async fn a_resumed_step_receives_the_same_input() {
    let dir = tempfile::tempdir().unwrap();
    let uri = format!("sqlite://{}", dir.path().join("runs.db").display());
    let store = || Some(Checkpoints::Store(agenz::stores::open_uri(&uri).unwrap()));
    let head = MAKE.replace("lookup: { input: Lookup }", "lookup: { input: Lookup, confirm: user }");
    let calls: Calls = Arc::default();
    let paused = host(&head, TOOL_DEFAULT, calls.clone(), store()).run("refund A-1").await.unwrap();
    assert_eq!(paused.status, RunStatus::Paused, "{paused:?}");
    let answer: Map<String, Value> = [(paused.pending[0].key.clone(), json!(true))].into_iter().collect();
    let done = host(&head, TOOL_DEFAULT, calls.clone(), store()).resume(paused.run_id, answer).await.unwrap();
    assert_eq!(done.status, RunStatus::Completed, "{done:?}");
    assert_eq!(calls_to(&calls, "lookup"), vec![json!({ "order_id": "A-1" })]);
}
