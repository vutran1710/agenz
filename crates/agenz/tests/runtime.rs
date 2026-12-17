//! Runtime behaviour the conformance suite cannot reach with step mocks: real model
//! calls through an adapter (tool rounds, retry, fallback, structured output, tokens),
//! ask timeouts and invalid answers, asks in parallel branches, cancellation, sqlite
//! checkpoints across agent instances, digest checks and registration.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz::model::{ErrorKind, GatewayError};
use agenz::{
    Agent, AgentBuilder, AgentError, Checkpoints, EngineError, EventEnvelope, HumanReply, RunOptions, RunStatus,
};
use agenz_testkit::{FakeClock, Reply, ScriptedLlm};
use futures::StreamExt;
use rstest::rstest;
use serde_json::{Map, Value, json};

const HEADER: &str = r#"
gateways:
  local:
    adapter: openai_compatible
    config: { base_url: "http://localhost:9/v1", api_key: "k" }
models:
  main:
    gateway: local
    model: m1
    retry: { attempts: 1, backoff: fixed }
    fallback:
      - { gateway: local, model: m2 }
"#;

fn agent_src(body: &str) -> String {
    format!("agenz: 1\n{HEADER}\n{body}")
}

fn builder(body: &str, llm: &Arc<ScriptedLlm>) -> AgentBuilder {
    AgentBuilder::from_source(agent_src(body), Some("test.agenz.yaml".into()))
        .env_map(std::iter::empty())
        .adapter("local", llm.clone())
}

fn obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(o) => o,
        _ => panic!("not an object"),
    }
}

const TOOLS_AGENT: &str = r#"
name: tool-rounds
inputs: { order_id: string }
outputs: { reply: string }
state: { reply: string }
requires:
  tools:
    lookup_order:
      input: { order_id: string }
      output: { status: string }
entry: answer
steps:
  answer:
    type: llm
    model: main
    prompt: "Where is order {{ $input.order_id }}?"
    tools: [lookup_order]
    max_tool_rounds: 2
    output: $reply
"#;

#[tokio::test]
async fn llm_tool_rounds_call_the_host_and_feed_results_back() {
    let llm = ScriptedLlm::new([
        Reply::ToolCalls(vec![("lookup_order".into(), json!({"order_id": "A-1"}))]),
        Reply::text("It shipped."),
    ]);
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    let s2 = seen.clone();
    let agent = builder(TOOLS_AGENT, &llm)
        .tool("lookup_order", move |input, _cx| {
            s2.lock().unwrap().push(input);
            async { Ok(json!({"status": "shipped"})) }
        })
        .build()
        .unwrap();
    let events: Arc<Mutex<Vec<EventEnvelope>>> = Arc::default();
    let ev = events.clone();
    let opts = RunOptions { events: Some(Arc::new(move |e| ev.lock().unwrap().push(e))), ..Default::default() };
    let r = agent.run_with(json!({"order_id": "A-1"}), opts).await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(r.output.unwrap()["reply"], "It shipped.");
    assert_eq!(*seen.lock().unwrap(), vec![json!({"order_id": "A-1"})]);
    assert_eq!(llm.calls(), 2);
    let second = llm.last_request().unwrap();
    assert!(second.messages.len() >= 3, "tool result is sent back: {:?}", second.messages);
    assert_eq!(second.tools.len(), 1);
    let types: Vec<&str> = events.lock().unwrap().iter().map(|e| e.event.type_name()).collect();
    assert!(types.contains(&"tool_called"), "{types:?}");
    assert_eq!(r.meta.usage.input_tokens, 20);
}

#[tokio::test]
async fn llm_tool_rounds_are_bounded() {
    let call = || Reply::ToolCalls(vec![("lookup_order".into(), json!({"order_id": "A-1"}))]);
    let llm = ScriptedLlm::new([call(), call(), call(), call()]);
    let agent =
        builder(TOOLS_AGENT, &llm).tool("lookup_order", |_, _| async { Ok(json!({"status": "x"})) }).build().unwrap();
    let r = agent.run(json!({"order_id": "A-1"})).await.unwrap();
    assert_eq!(r.status, RunStatus::Failed);
    assert_eq!(r.error.unwrap().kind, ErrorKind::Limit);
}

#[tokio::test]
async fn tool_errors_go_back_to_the_model() {
    let llm = ScriptedLlm::new([
        Reply::ToolCalls(vec![("lookup_order".into(), json!({"order_id": "A-1"}))]),
        Reply::text("Sorry, the lookup failed."),
    ]);
    let agent = builder(TOOLS_AGENT, &llm)
        .tool("lookup_order", |_, _| async { Err(agenz::model::HostError::failed("db down")) })
        .build()
        .unwrap();
    let r = agent.run(json!({"order_id": "A-1"})).await.unwrap();
    assert_eq!(r.status, RunStatus::Completed);
    let req = llm.last_request().unwrap();
    let text = serde_json::to_string(&req.messages).unwrap();
    assert!(text.contains("db down"), "{text}");
}

const PLAIN: &str = r#"
name: plain
inputs: { q: string }
entry: answer
steps:
  answer:
    type: llm
    model: main
    prompt: "{{ $input.q }}"
"#;

#[tokio::test(start_paused = true)]
async fn retries_then_falls_back() {
    let llm = ScriptedLlm::new([]);
    let e500 = || Reply::Error(GatewayError::from_status(500, None, "boom"));
    llm.push_for("m1", e500());
    llm.push_for("m1", e500());
    llm.push_for("m2", Reply::text("from fallback"));
    let agent = builder(PLAIN, &llm).build().unwrap();
    let r = agent.run(json!({"q": "hi"})).await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(r.output.unwrap()["result"], "from fallback");
    let models: Vec<String> = llm.requests.lock().unwrap().iter().map(|r| r.model.clone()).collect();
    assert_eq!(models, ["m1", "m1", "m2"]);
}

#[tokio::test]
async fn client_errors_are_not_retried() {
    let llm = ScriptedLlm::new([]);
    llm.push_for("m1", Reply::Error(GatewayError::from_status(400, None, "bad request")));
    llm.push_for("m2", Reply::Error(GatewayError::from_status(401, None, "no key")));
    let agent = builder(PLAIN, &llm).build().unwrap();
    let r = agent.run(json!({"q": "hi"})).await.unwrap();
    assert_eq!(r.status, RunStatus::Failed);
    assert_eq!(r.error.as_ref().unwrap().kind, ErrorKind::Gateway);
    assert_eq!(llm.calls(), 2);
}

#[tokio::test]
async fn structured_output_is_parsed_and_checked() {
    let body = r#"
name: structured
inputs: { q: string }
outputs: { verdict: { pass: bool, notes: string } }
state: { verdict: { pass: bool, notes: string } }
entry: judge
steps:
  judge:
    type: llm
    model: main
    prompt: "{{ $input.q }}"
    response: { pass: bool, notes: string }
    output: $verdict
"#;
    let llm = ScriptedLlm::new([Reply::text("```json\n{\"pass\": true, \"notes\": \"ok\"}\n```")]);
    let agent = builder(body, &llm).build().unwrap();
    let r = agent.run(json!({"q": "x"})).await.unwrap();
    assert_eq!(r.output.unwrap()["verdict"], json!({"pass": true, "notes": "ok"}));
    let req = llm.last_request().unwrap();
    assert!(req.response_format.is_some());

    let llm = ScriptedLlm::new([Reply::Json(json!({"pass": "yes"}))]);
    let agent = builder(body, &llm).build().unwrap();
    let r = agent.run(json!({"q": "x"})).await.unwrap();
    assert_eq!(r.status, RunStatus::Failed);
    assert_eq!(r.error.unwrap().kind, ErrorKind::InvalidOutput);
}

#[tokio::test]
async fn stream_yields_tokens_and_ends_with_run_ended() {
    let llm = ScriptedLlm::new([Reply::text("one two three")]);
    let agent = builder(PLAIN, &llm).build().unwrap();
    let mut s = agent.stream(json!({"q": "hi"})).unwrap();
    let mut types = vec![];
    let mut text = String::new();
    while let Some(e) = s.next().await {
        if let agenz::Event::Token { text: t, .. } = &e.event {
            text.push_str(t);
        }
        types.push(e.event.type_name());
    }
    assert_eq!(types.first(), Some(&"run_started"));
    assert_eq!(types.last(), Some(&"run_ended"));
    assert_eq!(text, "one two three");
    let r = s.result().await.unwrap();
    assert_eq!(r.status, RunStatus::Completed);
}

#[tokio::test]
async fn invalid_input_is_rejected_before_the_run() {
    let llm = ScriptedLlm::new([]);
    let agent = builder(PLAIN, &llm).build().unwrap();
    let e = agent.run(json!({"q": 3})).await.unwrap_err();
    assert!(matches!(e, AgentError::Engine(EngineError::InvalidInput(_))), "{e}");
}

const REVIEW: &str = r#"
name: review
inputs: { amount: int }
outputs: { decision: string }
types:
  Decision: Approve | Reject
state: { decision: Decision }
entry: review
steps:
  review:
    type: match
    on: 'ask("Refund {{ $input.amount }}?", Decision, via: desk, timeout: 1h, default: Reject)'
    output: $decision
    cases:
      Approve: done
      Reject: done
  done:
    type: end
    output:
      decision: decided
"#;

#[tokio::test]
async fn ask_timeout_uses_the_default_answer() {
    let clock = FakeClock::at(1_000_000);
    let llm = ScriptedLlm::new([]);
    let agent = builder(REVIEW, &llm)
        .clock(clock.clone())
        .hook("desk", |_req, _cx| async { Ok(HumanReply::Defer) })
        .build()
        .unwrap();
    let r = agent.run(json!({"amount": 40})).await.unwrap();
    assert_eq!(r.status, RunStatus::Paused);
    assert_eq!(r.pending[0].deadline_ms, Some(1_000_000 + 3_600_000));
    // Not yet expired: still paused.
    let r2 = agent.engine().tick(r.run_id, RunOptions::default()).await.unwrap();
    assert_eq!(r2.status, RunStatus::Paused);
    clock.advance(3_600_001);
    let r3 = agent.engine().tick(r.run_id, RunOptions::default()).await.unwrap();
    assert_eq!(r3.status, RunStatus::Completed, "{r3:?}");
    let cp = agent.store().load(r.run_id).await.unwrap().unwrap();
    assert_eq!(cp.state["decision"], "Reject");
}

#[rstest]
#[case::value_not_a_choice(json!({"review.on.ask": "Maybe"}))]
#[case::unknown_ask(json!({"nope": "Approve"}))]
#[tokio::test]
async fn invalid_answers_are_rejected_and_the_run_stays_paused(#[case] answers: Value) {
    let llm = ScriptedLlm::new([]);
    let agent = builder(REVIEW, &llm).hook("desk", |_r, _c| async { Ok(HumanReply::Defer) }).build().unwrap();
    let r = agent.run(json!({"amount": 40})).await.unwrap();
    let e = agent.resume(r.run_id, obj(answers)).await.unwrap_err();
    assert!(matches!(e, AgentError::Engine(EngineError::InvalidAnswer { .. })), "{e}");
    assert_eq!(agent.get(r.run_id).await.unwrap().unwrap().status, RunStatus::Paused);
}

#[tokio::test]
async fn a_bare_ask_id_is_accepted_and_a_finished_run_is_not_paused() {
    let llm = ScriptedLlm::new([]);
    let agent = builder(REVIEW, &llm).hook("desk", |_r, _c| async { Ok(HumanReply::Defer) }).build().unwrap();
    let r = agent.run(json!({"amount": 40})).await.unwrap();
    // A bare ask id is accepted when unambiguous.
    let r2 = agent.resume(r.run_id, obj(json!({"review.on.ask": "Approve"}))).await.unwrap();
    assert_eq!(r2.status, RunStatus::Completed);
    let e = agent.resume(r.run_id, obj(json!({"review.on.ask": "Approve"}))).await.unwrap_err();
    assert!(matches!(e, AgentError::Engine(EngineError::NotPaused { .. })), "{e}");
}

#[tokio::test]
async fn hook_answers_immediately() {
    let llm = ScriptedLlm::new([]);
    let agent = builder(REVIEW, &llm)
        .hook("desk", |req, _cx| async move {
            assert_eq!(req.question, "Refund 40?");
            assert_eq!(req.choices.len(), 2);
            Ok(HumanReply::Answer(json!("Approve")))
        })
        .build()
        .unwrap();
    let r = agent.run(json!({"amount": 40})).await.unwrap();
    assert_eq!(r.status, RunStatus::Completed);
}

#[rstest]
#[case::tool(TOOLS_AGENT, &["lookup_order"], &[])]
#[case::hook(REVIEW, &[], &["desk"])]
#[tokio::test]
async fn registration_lists_everything_missing(#[case] body: &str, #[case] tools: &[&str], #[case] hooks: &[&str]) {
    let llm = ScriptedLlm::new([]);
    let e = builder(body, &llm).build().unwrap_err();
    match e {
        AgentError::Registration(r) => {
            assert_eq!(r.missing_tools, tools);
            assert_eq!(r.missing_hooks, hooks);
        }
        other => panic!("{other}"),
    }
}

const PAR_ASK: &str = r#"
name: par-ask
outputs: { results: list<string> }
state: { results: list<string> }
entry: fan
steps:
  fan:
    type: parallel
    branches: [a, b]
    output: $results
    next: done
  a:
    type: tool
    tool: echo
    input: { text: from a }
  b:
    type: tool
    tool: echo
    input: { text: 'ask("Text for b?", ["x", "y"], via: desk)' }
  done:
    type: end
    output:
      results: $results
requires:
  tools:
    echo:
      input: { text: string }
      output: string
"#;

#[tokio::test]
async fn ask_in_a_parallel_branch_pauses_only_that_branch() {
    let llm = ScriptedLlm::new([]);
    let calls: Arc<Mutex<Vec<Value>>> = Arc::default();
    let c2 = calls.clone();
    let agent = builder(PAR_ASK, &llm)
        .tool("echo", move |v, _| {
            c2.lock().unwrap().push(v.clone());
            async move { Ok(v["text"].clone()) }
        })
        .hook("desk", |_r, _c| async { Ok(HumanReply::Defer) })
        .build()
        .unwrap();
    let r = agent.run(Value::Null).await.unwrap();
    assert_eq!(r.status, RunStatus::Paused, "{r:?}");
    assert_eq!(r.pending.len(), 1);
    assert_eq!(r.pending[0].key, "b.input.text.ask#1");
    assert_eq!(calls.lock().unwrap().len(), 1, "branch a ran");
    let r2 = agent.resume(r.run_id, obj(json!({"b.input.text.ask": "y"}))).await.unwrap();
    assert_eq!(r2.status, RunStatus::Completed, "{r2:?}");
    assert_eq!(r2.output.unwrap()["results"], json!(["from a", "y"]));
    assert_eq!(calls.lock().unwrap().len(), 2, "branch a did not run again");
}

#[tokio::test]
async fn cancel_stops_a_running_run() {
    let body = r#"
name: slow
outputs: { out: string }
state: { out: string }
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
    let llm = ScriptedLlm::new([]);
    let agent = builder(body, &llm)
        .tool("slow", |_, cx| async move {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(30)) => Ok(json!("late")),
                _ = cx.cancel.cancelled() => Err(agenz::model::HostError::Cancelled),
            }
        })
        .build()
        .unwrap();
    let s = agent.stream(Value::Null).unwrap();
    let run_id = s.run_id();
    tokio::time::sleep(Duration::from_millis(50)).await;
    agent.cancel(run_id).await.unwrap();
    let r = s.result().await.unwrap();
    assert_eq!(r.status, RunStatus::Stopped);
    assert_eq!(r.meta.stopped_by.as_deref(), Some("cancelled"));
    assert_eq!(r.partial, Some(Map::new()));
}

#[tokio::test]
async fn sqlite_runs_resume_in_another_agent_instance() {
    let dir = tempfile::tempdir().unwrap();
    let uri = format!("sqlite://{}", dir.path().join("runs.db").display());
    let llm = ScriptedLlm::new([]);
    let make = || {
        builder(REVIEW, &llm)
            .checkpoints(Checkpoints::Uri(uri.clone()))
            .hook("desk", |_r, _c| async { Ok(HumanReply::Defer) })
            .build()
            .unwrap()
    };
    let a1 = make();
    let r = a1.run(json!({"amount": 5})).await.unwrap();
    assert_eq!(r.status, RunStatus::Paused);
    drop(a1);
    let a2 = make();
    assert_eq!(a2.get(r.run_id).await.unwrap().unwrap().status, RunStatus::Paused);
    let r2 = a2.resume(r.run_id, obj(json!({"review.on.ask": "Approve"}))).await.unwrap();
    assert_eq!(r2.status, RunStatus::Completed);
    let a3 = make();
    let got = a3.wait(r.run_id, Duration::from_secs(1)).await.unwrap().unwrap();
    assert_eq!(got.output.unwrap()["decision"], "decided");
}

#[tokio::test]
async fn changed_agents_need_allow_upgrade() {
    let llm = ScriptedLlm::new([]);
    let store: Arc<dyn agenz::CheckpointStore> = Arc::new(agenz_stores::MemoryStore::new());
    let a1 = builder(REVIEW, &llm)
        .checkpoints(Checkpoints::Store(store.clone()))
        .hook("desk", |_r, _c| async { Ok(HumanReply::Defer) })
        .build()
        .unwrap();
    let r = a1.run(json!({"amount": 5})).await.unwrap();
    let changed = REVIEW.replace("Refund {{", "Refund now {{");
    let a2 = builder(&changed, &llm)
        .checkpoints(Checkpoints::Store(store.clone()))
        .hook("desk", |_r, _c| async { Ok(HumanReply::Defer) })
        .build()
        .unwrap();
    let answers = obj(json!({"review.on.ask": "Approve"}));
    let e = a2.resume(r.run_id, answers.clone()).await.unwrap_err();
    assert!(matches!(e, AgentError::Engine(EngineError::IncompatibleCheckpoint(_))), "{e}");
    let opts = RunOptions { allow_upgrade: true, ..Default::default() };
    let r2 = a2.resume_with(r.run_id, answers, opts).await.unwrap();
    assert_eq!(r2.status, RunStatus::Completed);
}

#[tokio::test]
async fn wall_timeout_applies_to_paused_runs() {
    let body = REVIEW.replace("name: review", "name: review\nlimits:\n  timeout: { wall: 1m }");
    let clock = FakeClock::at(0);
    let llm = ScriptedLlm::new([]);
    let agent = builder(&body, &llm)
        .clock(clock.clone())
        .hook("desk", |_r, _c| async { Ok(HumanReply::Defer) })
        .build()
        .unwrap();
    let r = agent.run(json!({"amount": 5})).await.unwrap();
    assert_eq!(r.status, RunStatus::Paused);
    clock.advance(120_000);
    let r2 = agent.resume(r.run_id, obj(json!({"review.on.ask": "Approve"}))).await.unwrap();
    assert_eq!(r2.status, RunStatus::Failed);
    assert_eq!(r2.meta.stopped_by.as_deref(), Some("timeout:wall"));
}

#[tokio::test]
async fn call_depth_is_limited() {
    let body = r#"
name: deep
limits: { max_steps: 500 }
requires:
  tools:
    noop: { input: {}, output: string }
entry: start
steps:
  start:
    type: tool
    tool: noop
    input: {}
    next: { call: dive, then: finish }
  finish:
    type: tool
    tool: noop
    input: {}
  dive:
    type: tool
    tool: noop
    input: {}
    loop: { max_visits: 100 }
    next: { call: dive, then: up }
  up:
    type: tool
    tool: noop
    input: {}
    next: return
"#;
    let llm = ScriptedLlm::new([]);
    let agent = builder(body, &llm).tool("noop", |_, _| async { Ok(json!("ok")) }).build().unwrap();
    let r = agent.run(Value::Null).await.unwrap();
    assert_eq!(r.status, RunStatus::Failed, "{r:?}");
    let e = r.error.unwrap();
    assert_eq!(e.kind, ErrorKind::Limit);
    assert!(e.message.contains("depth"), "{}", e.message);
}

#[tokio::test]
async fn run_id_is_readable() {
    let body = r#"
name: ids
outputs: { id: string }
entry: done
steps:
  done:
    type: end
    output: { id: $run.id }
"#;
    let llm = ScriptedLlm::new([]);
    let agent = builder(body, &llm).build().unwrap();
    let r = agent.run(Value::Null).await.unwrap();
    assert_eq!(r.output.unwrap()["id"], r.run_id.to_string());
}

#[tokio::test]
async fn agent_from_file_reads_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a.agenz.yaml");
    std::fs::write(&p, agent_src(PLAIN)).unwrap();
    let llm = ScriptedLlm::new([Reply::text("hello")]);
    let agent = Agent::from_file(&p).env_map(std::iter::empty()).adapter("local", llm.clone()).build().unwrap();
    let r = agent.run(json!({"q": "x"})).await.unwrap();
    assert_eq!(r.output.unwrap()["result"], "hello");
    let e = Agent::from_file(dir.path().join("missing.yaml")).build().unwrap_err();
    assert!(matches!(e, AgentError::Io(_)));
}

const RACE_AGENT: &str = r#"
name: race
outputs: { winners: set<string> }
state: { winners: set<string> }
requires:
  tools:
    fast: { input: {}, output: string }
    slow: { input: {}, output: string }
entry: race
steps:
  race:
    type: parallel
    branches: [quick, sluggish]
    join: first
    next: done
  quick:
    type: tool
    tool: fast
    input: {}
    output: $winners
  sluggish:
    type: tool
    tool: slow
    input: {}
    output: $winners
  done:
    type: end
    output: { winners: $winners }
"#;

#[tokio::test(start_paused = true)]
async fn join_first_cancels_the_steps_still_running() {
    let llm = ScriptedLlm::new([]);
    let slow_saw_cancel: Arc<Mutex<bool>> = Arc::default();
    let flag = slow_saw_cancel.clone();
    let agent = builder(RACE_AGENT, &llm)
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
                        Err(agenz::model::HostError::Cancelled)
                    }
                }
            }
        })
        .build()
        .unwrap();
    let started = tokio::time::Instant::now();
    let r = agent.run(Value::Null).await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(r.output, Some(obj(json!({"winners": ["fast"]}))));
    assert!(*slow_saw_cancel.lock().unwrap(), "the slow branch's Cx.cancel fired");
    assert!(started.elapsed() < Duration::from_secs(5), "took {:?}", started.elapsed());
}

const TIMEOUT_AGENT: &str = r#"
name: stuck
outputs: { out: string }
state: { out: string }
requires:
  tools:
    stuck: { input: {}, output: string }
entry: call
steps:
  call:
    type: tool
    tool: stuck
    input: {}
    timeout: 1s
    on_timeout: fallback
    output: $out
  fallback:
    type: end
    output: { out: "gave up" }
"#;

#[tokio::test(start_paused = true)]
async fn a_cooperative_callback_stops_at_the_timeout() {
    let llm = ScriptedLlm::new([]);
    let agent = builder(TIMEOUT_AGENT, &llm)
        .tool("stuck", |_, cx| async move {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(3600)) => Ok(json!("late")),
                _ = cx.cancel.cancelled() => Err(agenz::model::HostError::Cancelled),
            }
        })
        .build()
        .unwrap();
    let started = tokio::time::Instant::now();
    let r = agent.run(Value::Null).await.unwrap();
    assert_eq!(r.output, Some(obj(json!({"out": "gave up"}))), "{r:?}");
    let took = started.elapsed();
    assert!(took >= Duration::from_secs(1) && took < Duration::from_millis(1100), "took {took:?}");
}

#[tokio::test(start_paused = true)]
async fn a_callback_ignoring_cancellation_is_abandoned_after_five_seconds() {
    let llm = ScriptedLlm::new([]);
    let finished: Arc<Mutex<bool>> = Arc::default();
    let f2 = finished.clone();
    let agent = builder(TIMEOUT_AGENT, &llm)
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
    let r = agent.run(Value::Null).await.unwrap();
    assert_eq!(r.output, Some(obj(json!({"out": "gave up"}))), "{r:?}");
    let took = started.elapsed();
    assert!(
        took >= Duration::from_secs(6) && took < Duration::from_millis(6100),
        "1 s timeout + 5 s grace, took {took:?}"
    );
    assert!(!*finished.lock().unwrap(), "the callback was dropped, not awaited to completion");
}
