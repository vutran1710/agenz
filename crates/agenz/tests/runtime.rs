//! Runtime behaviour the conformance suite cannot reach with step mocks: real model
//! calls through an adapter (tool rounds, retries and fallback, structured output,
//! tokens), `$context`, invalid answers, registration, the agent file's own tools,
//! cancellation, sqlite checkpoints across agent instances, digest checks and callback
//! timeouts.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz::model::{GatewayError, HostError, RunInput};
use agenz::{Agent, AgentBuilder, AgentError, Checkpoints, EngineError, Event, RunOptions, RunStatus, ToolSignature};
use agenz_testkit::{FakeClock, Reply, ScriptedLlm};
use futures::StreamExt;
use rstest::rstest;
use serde_json::{Map, Value, json};

const HEADER: &str = r#"
gateways:
  local: { type: openai, url: "http://localhost:9/v1" }
models:
  main: { use: m1, via: local, retries: 1, fallback: [backup] }
  backup: { use: m2, via: local }
"#;

fn source(body: &str) -> String {
    format!("{HEADER}\n{body}")
}

fn builder(body: &str, llm: &Arc<ScriptedLlm>) -> AgentBuilder {
    AgentBuilder::from_source(source(body), Some("test.agent.yaml".into()))
        .env_map(std::iter::empty())
        .adapter("local", llm.clone())
}

fn obj(v: Value) -> Map<String, Value> {
    v.as_object().cloned().expect("an object")
}

const ORDERS: &str = r#"
name: orders
types:
  OrderQuery: { order_id: text }
tools:
  lookup_order:
    description: Look up an order
    input: OrderQuery
steps:
  answer:
    prompt: "Where is order {{ $input }}?"
    tools: [lookup_order]
    max_tool_rounds: 2
"#;

#[tokio::test]
async fn tool_rounds_call_the_host_and_feed_results_back() {
    let llm = ScriptedLlm::new([
        Reply::ToolCalls(vec![("lookup_order".into(), json!({"order_id": "A-1"}))]),
        Reply::text("It ships today."),
    ]);
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let s2 = seen.clone();
    let agent = builder(ORDERS, &llm)
        .tool("lookup_order", move |input, _| {
            s2.lock().unwrap().push(input);
            async { Ok(json!({"status": "packed"})) }
        })
        .build()
        .unwrap();
    let r = agent.run("A-1").await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(r.output, Some(json!("It ships today.")));
    assert_eq!(*seen.lock().unwrap(), [json!({"order_id": "A-1"})]);
    let reqs = llm.requests.lock().unwrap();
    assert_eq!(reqs[0].tools[0].name, "lookup_order");
    assert_eq!(reqs[0].tools[0].description.as_deref(), Some("Look up an order"));
    let fed_back = serde_json::to_string(&reqs[1].messages).unwrap();
    assert!(fed_back.contains("packed"), "{fed_back}");
}

/// Past `max_tool_rounds`, `on_max_tool_rounds:` hands the next step every call with
/// its own result, even when the provider gives each round the same call ids.
#[tokio::test]
async fn tool_rounds_exit_keeps_each_calls_result() {
    let body = r#"
name: rounds
tools:
  find_order: {}
  read_policy: {}
steps:
  answer:
    prompt: "Where is order {{ $input }}?"
    tools: [find_order, read_policy]
    max_tool_rounds: 2
    on_max_tool_rounds: write
    next: end
  write:
    prompt: "Found: {{ $input.calls }}"
"#;
    let llm = ScriptedLlm::new([
        Reply::ToolCalls(vec![("find_order".into(), json!({"id": "A-1"}))]),
        Reply::ToolCalls(vec![("read_policy".into(), json!({}))]),
        Reply::ToolCalls(vec![("find_order".into(), json!({"id": "A-2"}))]),
        Reply::text("A-1 is packed."),
    ]);
    let agent = builder(body, &llm)
        .tool("find_order", |_, _| async { Ok(json!({"status": "packed"})) })
        .tool("read_policy", |_, _| async { Ok(json!({"days": 30})) })
        .build()
        .unwrap();
    let r = agent.run("A-1").await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(r.output, Some(json!("A-1 is packed.")));
    let reqs = llm.requests.lock().unwrap();
    let shown = serde_json::to_string(&reqs.last().unwrap().messages).unwrap();
    let calls = r#"[{\"result\":{\"status\":\"packed\"},\"tool\":\"find_order\",\"with\":{\"id\":\"A-1\"}},{\"result\":{\"days\":30},\"tool\":\"read_policy\",\"with\":{}}]"#;
    assert!(shown.contains(calls), "{shown}");
}

/// A tool the agent file declares without a description or input type shows the model
/// what the app said when registering it.
#[tokio::test]
async fn the_apps_tool_description_fills_in_the_file() {
    let body = ORDERS.replace("    description: Look up an order\n    input: OrderQuery\n", "    {}\n");
    let body = body.replace("  lookup_order:\n    {}\n", "  lookup_order: {}\n");
    let llm = ScriptedLlm::new([Reply::text("ok")]);
    let schema = json!({"type": "object", "properties": {"order_id": {"type": "string"}}});
    let sig = ToolSignature {
        name: "lookup_order".into(),
        description: Some("Find an order by id".into()),
        input_schema: Some(schema.clone()),
        ..Default::default()
    };
    let agent = builder(&body, &llm).tool_with(sig, |_, _| async { Ok(json!({})) }).build().unwrap();
    agent.run("A-1").await.unwrap();
    let req = llm.last_request().unwrap();
    assert_eq!(req.tools[0].description.as_deref(), Some("Find an order by id"));
    assert_eq!(req.tools[0].input_schema, schema);
}

/// `retries: 1` gives the model two attempts; then its `fallback` answers. A request the
/// provider rejects is not retried.
#[rstest]
#[case::retried_then_falls_back(
    vec![server_error(), server_error()],
    &["m1", "m1", "m2"]
)]
#[case::a_rejected_request_is_not_retried(
    vec![GatewayError::Client { status: 400, message: "bad".into() }],
    &["m1", "m2"]
)]
#[tokio::test(start_paused = true)]
async fn retries_then_falls_back(#[case] failures: Vec<GatewayError>, #[case] models: &[&str]) {
    let llm = ScriptedLlm::new([]);
    for e in failures {
        llm.push_for("m1", Reply::Error(e));
    }
    llm.push_for("m2", Reply::text("from the backup"));
    let agent = builder("name: fb\nsteps:\n  answer:\n    prompt: hi\n", &llm).build().unwrap();
    let r = agent.run("").await.unwrap();
    assert_eq!(r.output, Some(json!("from the backup")), "{r:?}");
    let called: Vec<String> = llm.requests.lock().unwrap().iter().map(|r| r.model.clone()).collect();
    assert_eq!(called, models);
}

fn server_error() -> GatewayError {
    GatewayError::Server { status: 503, retry_after: None, message: "busy".into() }
}

/// `returns:` asks for structured output and checks the reply against the type.
#[rstest]
#[case::valid(json!({"ok": true, "notes": "fine"}), RunStatus::Completed)]
#[case::wrong_shape(json!({"ok": "maybe"}), RunStatus::Failed)]
#[tokio::test]
async fn structured_output_is_parsed_and_checked(#[case] reply: Value, #[case] status: RunStatus) {
    let body = r#"
name: review
types:
  Review: { ok: yes/no, notes: text }
steps:
  review:
    prompt: "Review {{ $input }}"
    returns: Review
"#;
    let rated = json!({ "answer": reply, "confidence": 0.8 });
    let llm = ScriptedLlm::new([Reply::Json(rated.clone()), Reply::Json(rated.clone()), Reply::Json(rated)]);
    let agent = builder(body, &llm).build().unwrap();
    let r = agent.run("draft").await.unwrap();
    assert_eq!(r.status, status, "{r:?}");
    if status == RunStatus::Completed {
        assert_eq!(r.output, Some(reply));
    }
    assert!(llm.requests.lock().unwrap()[0].response_format.is_some());
}

#[tokio::test]
async fn stream_yields_tokens_and_ends_with_run_ended() {
    let llm = ScriptedLlm::new([Reply::text("hello there friend")]);
    let agent = builder("name: s\nsteps:\n  answer:\n    prompt: hi\n", &llm).build().unwrap();
    let mut s = agent.stream("");
    let mut names = vec![];
    let mut text = String::new();
    while let Some(e) = s.next().await {
        if let Event::Token { text: t, .. } = &e.event {
            text.push_str(t);
        }
        names.push(e.event.type_name().to_string());
    }
    assert_eq!(text, "hello there friend");
    assert_eq!(names.first().map(String::as_str), Some("run_started"));
    assert_eq!(names.last().map(String::as_str), Some("run_ended"));
    assert_eq!(s.result().await.unwrap().output, Some(json!("hello there friend")));
}

/// A step's output reaches the next step whole: the next step starts only after the
/// streaming step ends, and its `$input` is the complete reply, never a part of it.
#[tokio::test]
async fn next_step_gets_the_whole_output() {
    let llm = ScriptedLlm::new([Reply::text("Refunded in full")]);
    let body = "name: s\nsteps:\n  answer:\n    prompt: hi\n  told:\n    return: { got: $input }\n";
    let agent = builder(body, &llm).build().unwrap();
    let mut s = agent.stream("");
    let mut seen = vec![];
    while let Some(e) = s.next().await {
        seen.push(match &e.event {
            Event::Token { .. } => "token".to_string(),
            Event::StepStarted { step, .. } => format!("start {step}"),
            Event::StepEnded { step, .. } => format!("end {step}"),
            other => other.type_name().to_string(),
        });
    }
    let r = s.result().await.unwrap();
    assert_eq!(r.output, Some(json!({"got": "Refunded in full"})), "{r:?}");
    let tokens = seen.iter().filter(|e| *e == "token").count();
    assert!(tokens > 1, "the reply streamed in parts: {seen:?}");
    let ended = seen.iter().position(|e| e == "end answer").unwrap();
    let started = seen.iter().position(|e| e == "start told").unwrap();
    let last_token = seen.iter().rposition(|e| e == "token").unwrap();
    assert!(last_token < ended && ended < started, "{seen:?}");
}

/// `$input` is the text; `$context` the app's facts, with missing keys empty.
#[tokio::test]
async fn input_and_context_reach_the_prompt() {
    let body = r#"
name: ctx
steps:
  answer:
    prompt: "{{ $input }} for {{ $context.customer_id }}{{ $context.missing }}."
"#;
    let llm = ScriptedLlm::new([Reply::text("ok")]);
    let agent = builder(body, &llm).build().unwrap();
    let input = RunInput::new("Refund").with_context(obj(json!({"customer_id": "c1"})));
    agent.run(input).await.unwrap();
    let req = llm.last_request().unwrap();
    assert_eq!(req.messages.last().unwrap().joined_text(), "Refund for c1.");
}

const DECIDE: &str = r#"
name: decide
types:
  Decision: one of [approve, reject]
steps:
  review:
    ask:
      user: "Refund {{ $input }}?"
    choices: Decision
  done:
    return: { decision: $review }
"#;

#[rstest]
#[case::value_not_a_choice(json!({"review": "maybe"}))]
#[case::unknown_key(json!({"nope": "approve"}))]
#[tokio::test]
async fn invalid_answers_are_rejected_and_the_run_stays_paused(#[case] answers: Value) {
    let llm = ScriptedLlm::new([]);
    let agent = builder(DECIDE, &llm).build().unwrap();
    let r = agent.run("A-1").await.unwrap();
    assert_eq!(r.status, RunStatus::Paused);
    let e = agent.resume(r.run_id, obj(answers)).await.unwrap_err();
    assert!(matches!(e, AgentError::Engine(EngineError::InvalidAnswer { .. })), "{e}");
    assert_eq!(agent.get(r.run_id).await.unwrap().unwrap().status, RunStatus::Paused);
}

#[tokio::test]
async fn a_finished_run_is_not_paused() {
    let llm = ScriptedLlm::new([]);
    let agent = builder(DECIDE, &llm).build().unwrap();
    let r = agent.run("A-1").await.unwrap();
    let done = agent.resume(r.run_id, obj(json!({"review": "approve"}))).await.unwrap();
    assert_eq!(done.output, Some(json!({"decision": "approve"})));
    let e = agent.resume(r.run_id, obj(json!({"review": "approve"}))).await.unwrap_err();
    assert!(matches!(e, AgentError::Engine(EngineError::NotPaused { .. })), "{e}");
}

/// A `run:` handler gets the step's `with:` (here what the step before it passed on) and
/// a view of the run, and its return value is the step's result.
#[tokio::test]
async fn a_handler_gets_input_and_state_and_returns_the_result() {
    let body = r#"
name: handled
steps:
  note:
    return: "first"
  log:
    run: log_it
    with: { text: $input }
  done:
    return: $log
"#;
    let llm = ScriptedLlm::new([]);
    let agent = builder(body.replace("    return: \"first\"\n", "    run: first\n").as_str(), &llm)
        .handler("first", |_, _, _| async { Ok(json!("noted")) })
        .handler("log_it", |input, state, _| async move {
            Ok(json!({"got": input, "saw": state.get("note").cloned(), "text": state.input}))
        })
        .build()
        .unwrap();
    let r = agent.run_with(RunInput::new("hello"), RunOptions::default()).await.unwrap();
    assert_eq!(r.output, Some(json!({"got": {"text": "noted"}, "saw": "noted", "text": "hello"})), "{r:?}");
}

#[tokio::test]
async fn registration_lists_everything_missing() {
    let body = r#"
name: needs
ask:
  desk: {}
tools:
  pay: {}
steps:
  a:
    tool: pay
  b:
    run: audit
  c:
    ask:
      desk: ok?
    choices: yes/no
"#;
    let llm = ScriptedLlm::new([]);
    let Err(AgentError::Registration(e)) = builder(body, &llm).build() else { panic!("expected a registration error") };
    assert_eq!(e.missing_tools, ["pay"]);
    assert_eq!(e.missing_handlers, ["audit"]);
    assert_eq!(e.missing_people, ["desk"]);
    let shown = e.to_string();
    assert!(shown.contains("missing tools: pay") && shown.contains("missing handlers: audit"), "{shown}");
}

/// A tool the file runs itself (`command`): its JSON input goes to the program's stdin
/// and its stdout is the result. `mock_file_tools` sends it to the hosts instead.
#[cfg(unix)]
#[rstest]
#[case::runs_the_command(false, json!({"order_id": "A-1"}))]
#[case::mocked(true, json!("mocked"))]
#[tokio::test]
async fn the_agent_files_own_tools(#[case] mocked: bool, #[case] want: Value) {
    let body = r#"
name: own
types:
  OrderQuery: { order_id: text }
tools:
  echo:
    command: [cat]
    input: OrderQuery
steps:
  look:
    tool: echo
    with: { order_id: $input }
"#;
    let llm = ScriptedLlm::new([]);
    let mut b = builder(body, &llm).tool("echo", |_, _| async { Ok(json!("mocked")) });
    if mocked {
        b = b.mock_file_tools();
    }
    let r = b.build().unwrap().run("A-1").await.unwrap();
    assert_eq!(r.output, Some(want), "{r:?}");
}

#[tokio::test]
async fn cancel_stops_a_running_run() {
    let body = "name: slow\ntools:\n  slow: {}\nsteps:\n  wait:\n    tool: slow\n";
    let llm = ScriptedLlm::new([]);
    let agent = builder(body, &llm)
        .tool("slow", |_, cx| async move {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(30)) => Ok(json!("late")),
                _ = cx.cancel.cancelled() => Err(HostError::Cancelled),
            }
        })
        .build()
        .unwrap();
    let s = agent.stream("");
    let run_id = s.run_id();
    tokio::time::sleep(Duration::from_millis(50)).await;
    agent.cancel(run_id).await.unwrap();
    let r = s.result().await.unwrap();
    assert_eq!(r.status, RunStatus::Stopped);
    assert_eq!(r.meta.stopped_by.as_deref(), Some("cancelled"));
}

#[tokio::test]
async fn sqlite_runs_resume_in_another_agent_instance() {
    let dir = tempfile::tempdir().unwrap();
    let uri = format!("sqlite://{}", dir.path().join("runs.db").display());
    let llm = ScriptedLlm::new([]);
    let make = || builder(DECIDE, &llm).checkpoints(Checkpoints::Uri(uri.clone())).build().unwrap();
    let a1 = make();
    let r = a1.run("A-1").await.unwrap();
    assert_eq!(r.status, RunStatus::Paused);
    drop(a1);
    let a2 = make();
    assert_eq!(a2.get(r.run_id).await.unwrap().unwrap().status, RunStatus::Paused);
    let r2 = a2.resume(r.run_id, obj(json!({"review": "approve"}))).await.unwrap();
    assert_eq!(r2.status, RunStatus::Completed);
    let a3 = make();
    let got = a3.wait(r.run_id, Duration::from_secs(1)).await.unwrap().unwrap();
    assert_eq!(got.output, Some(json!({"decision": "approve"})));
}

#[tokio::test]
async fn changed_agents_need_allow_upgrade() {
    let llm = ScriptedLlm::new([]);
    let store: Arc<dyn agenz::CheckpointStore> = Arc::new(agenz_stores::MemoryStore::new());
    let a1 = builder(DECIDE, &llm).checkpoints(Checkpoints::Store(store.clone())).build().unwrap();
    let r = a1.run("A-1").await.unwrap();
    let changed = DECIDE.replace("Refund {{", "Refund now {{");
    let a2 = builder(&changed, &llm).checkpoints(Checkpoints::Store(store.clone())).build().unwrap();
    let answers = obj(json!({"review": "approve"}));
    let e = a2.resume(r.run_id, answers.clone()).await.unwrap_err();
    assert!(matches!(e, AgentError::Engine(EngineError::IncompatibleCheckpoint(_))), "{e}");
    let opts = RunOptions { allow_upgrade: true, ..Default::default() };
    let r2 = a2.resume_with(r.run_id, answers, opts).await.unwrap();
    assert_eq!(r2.status, RunStatus::Completed);
}

#[tokio::test]
async fn wait_timeout_applies_to_paused_runs() {
    let body = DECIDE.replace("name: decide", "name: decide\nlimits:\n  wait_timeout: 1m");
    let clock = FakeClock::at(0);
    let llm = ScriptedLlm::new([]);
    let agent = builder(&body, &llm).clock(clock.clone()).build().unwrap();
    let r = agent.run("A-1").await.unwrap();
    assert_eq!(r.status, RunStatus::Paused);
    clock.advance(120_000);
    let r2 = agent.resume(r.run_id, obj(json!({"review": "approve"}))).await.unwrap();
    assert_ne!(r2.status, RunStatus::Completed, "{r2:?}");
    assert_eq!(r2.meta.stopped_by.as_deref(), Some("wait_timeout"));
}

#[tokio::test]
async fn run_id_is_readable() {
    let llm = ScriptedLlm::new([]);
    let agent = builder("name: ids\nsteps:\n  done:\n    return: $run.id\n", &llm).build().unwrap();
    let r = agent.run("").await.unwrap();
    assert_eq!(r.output, Some(json!(r.run_id.to_string())));
}

#[tokio::test]
async fn agent_from_file_reads_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.agent.yaml");
    std::fs::write(&p, source("name: a\nsteps:\n  answer:\n    prompt: hi\n")).unwrap();
    let llm = ScriptedLlm::new([Reply::text("hello")]);
    let agent = Agent::from_file(&p).env_map(std::iter::empty()).adapter("local", llm.clone()).build().unwrap();
    assert_eq!(agent.run("x").await.unwrap().output, Some(json!("hello")));
    let e = Agent::from_file(dir.path().join("missing.agent.yaml")).build().unwrap_err();
    assert!(matches!(e, AgentError::Io(_)));
}

const RACE: &str = r#"
name: race
state:
  winners: list of text
tools:
  fast: {}
  slow: {}
steps:
  start:
    tool: fast
    next: [quick, sluggish]
  quick:
    tool: fast
    save: winners
    next: done
  sluggish:
    tool: slow
    save: winners
    next: done
  done:
    wait: first
    return: $winners
"#;

#[tokio::test(start_paused = true)]
async fn wait_first_cancels_the_branches_still_running() {
    let llm = ScriptedLlm::new([]);
    let slow_saw_cancel: Arc<Mutex<bool>> = Arc::default();
    let flag = slow_saw_cancel.clone();
    let agent = builder(RACE, &llm)
        .tool("fast", |_, _cx| async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(json!("fast"))
        })
        .tool("slow", move |_, cx| {
            let flag = flag.clone();
            async move {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(3600)) => Ok(json!("slow")),
                    _ = cx.cancel.cancelled() => {
                        *flag.lock().unwrap() = true;
                        Err(HostError::Cancelled)
                    }
                }
            }
        })
        .build()
        .unwrap();
    let started = tokio::time::Instant::now();
    let r = agent.run("").await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(r.output, Some(json!(["fast"])));
    // The branch left behind is cancelled when the run ends; its callback sees it next.
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert!(*slow_saw_cancel.lock().unwrap(), "the slow branch's Cx.cancel fired");
    assert!(started.elapsed() < Duration::from_secs(5), "took {:?}", started.elapsed());
}

const STUCK: &str = r#"
name: stuck
tools:
  stuck: {}
steps:
  call:
    tool: stuck
    timeout: 1s
    on_error: fallback
    next: end
  fallback:
    return: "gave up"
"#;

#[tokio::test(start_paused = true)]
async fn a_cooperative_callback_stops_at_the_timeout() {
    let llm = ScriptedLlm::new([]);
    let agent = builder(STUCK, &llm)
        .tool("stuck", |_, cx| async move {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(3600)) => Ok(json!("late")),
                _ = cx.cancel.cancelled() => Err(HostError::Cancelled),
            }
        })
        .build()
        .unwrap();
    let started = tokio::time::Instant::now();
    let r = agent.run("").await.unwrap();
    assert_eq!(r.output, Some(json!("gave up")), "{r:?}");
    let took = started.elapsed();
    assert!(took >= Duration::from_secs(1) && took < Duration::from_millis(1100), "took {took:?}");
}

#[tokio::test(start_paused = true)]
async fn a_callback_ignoring_cancellation_is_abandoned_after_five_seconds() {
    let llm = ScriptedLlm::new([]);
    let finished: Arc<Mutex<bool>> = Arc::default();
    let f2 = finished.clone();
    let agent = builder(STUCK, &llm)
        .tool("stuck", move |_, _cx| {
            let f2 = f2.clone();
            async move {
                tokio::time::sleep(Duration::from_secs(3600)).await;
                *f2.lock().unwrap() = true;
                Ok(json!("late"))
            }
        })
        .build()
        .unwrap();
    let started = tokio::time::Instant::now();
    let r = agent.run("").await.unwrap();
    assert_eq!(r.output, Some(json!("gave up")), "{r:?}");
    let took = started.elapsed();
    assert!(
        took >= Duration::from_secs(1) && took < Duration::from_millis(6100),
        "at most 1 s timeout + 5 s grace, took {took:?}"
    );
    assert!(!*finished.lock().unwrap(), "the callback was dropped, not awaited to completion");
}
