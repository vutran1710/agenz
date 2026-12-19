//! `_meta` on every value: how confidence is rated, passed on and combined.
//! Tools here return what `OUT` gives them, so a tool can carry its own `_meta`.

use std::sync::{Arc, Mutex};

use agenz::model::{Event, EventEnvelope, GatewayError, RunInput, RunResult};
use agenz::testing::{Mocks, StepMockTable};
use agenz::{AgentBuilder, Checkpoints, RunOptions, RunStatus};
use rstest::rstest;
use serde_json::{Map, Value, json};

const HEAD: &str = r#"
name: meta
gateways:
  local: { type: custom }
models:
  m: { use: m-1, via: local }
ask:
  staff: pause
types:
  Note: { n: text }
state:
  notes: list of Note
  latest: Note
tools:
  lookup: {}
  score: {}
  broken: {}
  low: {}
  high: {}
"#;

/// What each tool returns.
fn out(tool: &str) -> Value {
    match tool {
        "lookup" => json!({ "ok": true, "_meta": { "confidence": 0.3, "source": "crm" } }),
        "score" => json!({ "ok": true, "v": 1.5, "_meta": { "confidence": 0.9 } }),
        "low" => json!({ "n": "low", "_meta": { "confidence": 0.4 } }),
        "high" => json!({ "n": "high", "_meta": { "confidence": 0.7 } }),
        _ => json!({}),
    }
}

fn agent(steps: &str, mocks: &str, tool_out: fn(&str) -> Value, store: Option<Checkpoints>) -> agenz::Agent {
    let mocks = if mocks.is_empty() { "steps: {}" } else { mocks };
    let table = StepMockTable::new(Arc::new(Mocks::parse(mocks).expect("mocks")), true);
    let mut b = AgentBuilder::from_source(format!("{HEAD}{steps}"), None)
        .env_map(std::iter::empty())
        .llm("local", |_req, _cx| async {
            Err(GatewayError::Client { status: 400, message: "a mocked test called the model".into() })
        })
        .mocks(Arc::new(table));
    if let Some(s) = store {
        b = b.checkpoints(s);
    }
    for name in ["lookup", "score", "broken", "low", "high"] {
        b = b.tool(name, move |_input: Value, _| async move {
            if name == "broken" {
                return Err(agenz::model::HostError::failed("down"));
            }
            Ok(tool_out(name))
        });
    }
    b.build().unwrap_or_else(|e| panic!("{e}"))
}

async fn run(a: &agenz::Agent, input: &str, events: Option<Arc<Mutex<Vec<Event>>>>) -> RunResult {
    let opts = RunOptions {
        events: events.map(|ev| {
            Arc::new(move |e: EventEnvelope| ev.lock().unwrap().push(e.event))
                as Arc<dyn Fn(EventEnvelope) + Send + Sync>
        }),
        ..Default::default()
    };
    a.run_with(RunInput { input: input.into(), context: Map::new() }, opts).await.unwrap()
}

const CLASSIFY: &str = r#"
steps:
  topic:
    type: classify
    next: { damaged: show, other: show }
  show:
    return: { topic: $topic._meta.confidence, input: $input._meta.confidence }
"#;

const LIFTED: &str = r#"
steps:
  lookup:
    tool: lookup
  show:
    return: { c: $lookup._meta.confidence, source: $lookup._meta.source, value: $lookup }
"#;

const READS_LOW: &str = r#"
steps:
  lookup:
    tool: lookup
  show:
    return: { a: $lookup.ok }
"#;

fn combined(how: &str) -> String {
    format!(
        "\nsteps:\n  lookup:\n    tool: lookup\n  score:\n    tool: score\n  show:\n    return: {{ a: $lookup.ok, b: $score.ok }}\n    meta: {{ confidence: {how} }}\n"
    )
}

const SKIPPED: &str = r#"
steps:
  broken:
    tool: broken
    on_error: skip
  show:
    return: { c: $broken._meta.confidence }
"#;

const BRANCHES: &str = r#"
steps:
  start:
    tool: score
    next: [a, b]
  a:
    tool: low
    next: both
  b:
    tool: high
    next: both
  both:
    return: { c: "min([$a._meta.confidence, $b._meta.confidence])", a: $a._meta.confidence, b: $b._meta.confidence }
"#;

const LOOP: &str = r#"
steps:
  topic:
    type: classify
    next: { damaged: again, other: again }
  again:
    match: $run.runs.topic < 2
    next: { yes: topic, no: show }
  show:
    return: { c: $topic._meta.confidence }
"#;

const APPEND: &str = r#"
steps:
  high:
    tool: high
    save: notes
  low:
    tool: low
    save: notes
  show:
    return: { c: $notes._meta.confidence }
"#;

fn last(first: &str, second: &str) -> String {
    format!(
        "\nsteps:\n  one:\n    tool: {first}\n    save: latest\n  two:\n    tool: {second}\n    save: latest\n  show:\n    return: {{ c: $latest._meta.confidence }}\n"
    )
}

#[rstest]
#[case::classify_rates_its_result_and_passes_its_input_on(CLASSIFY.into(), "steps: {topic: damaged}\nconfidence: {topic: 0.4}", json!({"topic": 0.4, "input": 1.0}), Some(0.4))]
#[case::a_tool_result_carries_its_own_meta(LIFTED.into(), "", json!({"c": 0.3, "source": "crm", "value": {"ok": true}}), Some(0.3))]
#[case::a_step_is_as_sure_as_the_least_sure_value_it_read(READS_LOW.into(), "", json!({"a": true}), Some(0.3))]
#[case::max(combined("max"), "", json!({"a": true, "b": true}), Some(0.9))]
#[case::avg(combined("avg"), "", json!({"a": true, "b": true}), Some(0.6))]
#[case::fixed(combined("0.25"), "", json!({"a": true, "b": true}), Some(0.25))]
#[case::expression(combined("\"$lookup._meta.confidence * 2\""), "", json!({"a": true, "b": true}), Some(0.6))]
#[case::a_skipped_step_is_rated_zero(SKIPPED.into(), "", json!({"c": 0.0}), Some(1.0))]
#[case::branches_keep_their_own(BRANCHES.into(), "", json!({"c": 0.4, "a": 0.4, "b": 0.7}), Some(0.4))]
#[case::a_second_pass_reads_the_second_rating(LOOP.into(), "steps: {topic: damaged}\nconfidence: {topic: [0.4, 0.9]}", json!({"c": 0.9}), Some(0.9))]
#[case::a_list_field_keeps_its_least_sure_write(APPEND.into(), "", json!({"c": 0.4}), Some(0.4))]
#[case::a_last_field_keeps_the_last_write(last("low", "high"), "", json!({"c": 0.7}), Some(0.7))]
#[case::a_last_field_keeps_the_last_write_reversed(last("high", "low"), "", json!({"c": 0.4}), Some(0.4))]
#[tokio::test]
async fn confidence_flows(
    #[case] steps: String,
    #[case] mocks: &str,
    #[case] want: Value,
    #[case] output_confidence: Option<f64>,
) {
    let r = run(&agent(&steps, mocks, out, None), "hi", None).await;
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    let got = r.output.clone().unwrap();
    for (k, w) in want.as_object().unwrap() {
        match (w.as_f64(), got[k].as_f64()) {
            (Some(w), Some(g)) => assert!((w - g).abs() < 1e-9, "{k}: want {w}, got {g} in {got}"),
            _ => assert_eq!(&got[k], w, "{k} in {got}"),
        }
    }
    let oc = r.output_meta.as_ref().map(|m| m.confidence);
    match (oc, output_confidence) {
        (Some(g), Some(w)) => assert!((g - w).abs() < 1e-9, "output_meta: want {w}, got {g}"),
        (g, w) => assert_eq!(g, w),
    }
}

fn bad_meta(tool: &str) -> Value {
    match tool {
        "lookup" => json!({ "_meta": 5 }),
        "score" => json!({ "v": 1.5 }),
        _ => json!({}),
    }
}

/// A tool's `_meta` that is not an object, or a `meta.confidence` outside 0 to 1, fails
/// the step with a message saying so.
#[rstest]
#[case::tool_meta_not_an_object("\nsteps:\n  lookup:\n    tool: lookup\n", "must be an object")]
#[case::confidence_out_of_range(
    "\nsteps:\n  score:\n    tool: score\n    meta: { confidence: $score.v }\n",
    "`meta.confidence` gave"
)]
#[tokio::test]
async fn bad_metadata_fails_the_step(#[case] steps: &str, #[case] msg: &str) {
    let r = run(&agent(steps, "", bad_meta, None), "hi", None).await;
    assert_eq!(r.status, RunStatus::Failed, "{r:?}");
    let e = r.error.unwrap();
    assert!(e.message.contains(msg), "{}", e.message);
}

/// A person's answer is rated 1, even when their question shows a doubtful value.
#[rstest]
#[case::plain("Refund?")]
#[case::showing_a_doubtful_value("\"Refund? {{ $lookup.ok }}\"")]
#[tokio::test]
async fn a_persons_answer_is_certain(#[case] question: &str) {
    let steps = format!(
        "\nsteps:\n  lookup:\n    tool: lookup\n  decide:\n    ask: {{ staff: {question} }}\n    choices: yes/no\n  show:\n    return: {{ c: $decide._meta.confidence }}\n"
    );
    let steps = steps.as_str();
    let a = agent(steps, "", out, None);
    let paused = run(&a, "hi", None).await;
    assert_eq!(paused.status, RunStatus::Paused, "{paused:?}");
    let answers: Map<String, Value> = [(paused.pending[0].key.clone(), json!("yes"))].into_iter().collect();
    let done = a.resume(paused.run_id, answers).await.unwrap();
    assert_eq!(done.output, Some(json!({"c": 1.0})), "{done:?}");
}

/// `step_ended` carries the step's result's `_meta`.
#[tokio::test]
async fn step_ended_carries_meta() {
    let events = Arc::new(Mutex::new(vec![]));
    let a = agent(CLASSIFY, "steps: {topic: damaged}\nconfidence: {topic: 0.4}", out, None);
    run(&a, "hi", Some(events.clone())).await;
    let ended: Vec<(String, Option<f64>)> = events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            Event::StepEnded { step, meta, .. } => Some((step.to_string(), meta.as_ref().map(|m| m.confidence))),
            _ => None,
        })
        .collect();
    assert_eq!(ended, [("topic".to_string(), Some(0.4)), ("show".to_string(), Some(0.4))]);
}

/// A run paused by 0.4 has no metadata: it resumes, and its values read confidence 1.
#[tokio::test]
async fn a_run_paused_before_metadata_resumes() {
    let dir = tempfile::tempdir().unwrap();
    let uri = format!("sqlite://{}", dir.path().join("runs.db").display());
    let open = || agenz::stores::open_uri(&uri).unwrap();
    let steps = "\nsteps:\n  lookup:\n    tool: lookup\n  decide:\n    ask: { staff: Refund? }\n    choices: yes/no\n  show:\n    return: { c: $lookup._meta.confidence }\n";
    let paused = run(&agent(steps, "", out, Some(Checkpoints::Store(open()))), "hi", None).await;
    assert_eq!(paused.status, RunStatus::Paused, "{paused:?}");
    let store = open();
    let mut cp = store.load(paused.run_id).await.unwrap().unwrap();
    let was = cp.version;
    cp.metas.clear();
    for t in &mut cp.threads {
        t.input_meta = None;
        t.last_meta = None;
    }
    cp.version += 1;
    store.save(&cp, Some(was)).await.unwrap();
    let answers: Map<String, Value> = [(paused.pending[0].key.clone(), json!("yes"))].into_iter().collect();
    let done = agent(steps, "", out, Some(Checkpoints::Store(open()))).resume(paused.run_id, answers).await.unwrap();
    assert_eq!(done.status, RunStatus::Completed, "{done:?}");
    assert_eq!(done.output, Some(json!({"c": 1.0})));
}

const SELF_ROUTE: &str = r#"
steps:
  draft:
    prompt: Write it
    match: $draft._meta.confidence >= 0.7
    next:
      true: { to: send, say: { staff: "Sending it." } }
      false: review
  send:
    return: sent
  review:
    return: review
"#;

const OWN_IN_EXPR: &str = r#"
steps:
  lookup:
    tool: lookup
  draft:
    prompt: "Sum up {{ $lookup.ok }}"
    meta: { confidence: "$draft._meta.confidence" }
"#;

/// A step routes on its own result's `_meta`, also when its cases tell people; and a
/// `meta:` expression reads the step's own rating, before combining, as
/// `$<step>._meta.confidence`.
#[rstest]
#[case::routes_on_its_own_rating_low(SELF_ROUTE, "steps: {draft: hi}\nconfidence: {draft: 0.2}", json!("review"), 0.2)]
#[case::routes_on_its_own_rating_high(SELF_ROUTE, "steps: {draft: hi}\nconfidence: {draft: 0.9}", json!("sent"), 0.9)]
#[case::expression_reads_the_own_rating(OWN_IN_EXPR, "steps: {draft: hi}\nconfidence: {draft: 0.9}", json!("hi"), 0.9)]
#[tokio::test]
async fn a_step_reads_its_own_rating(#[case] steps: &str, #[case] mocks: &str, #[case] output: Value, #[case] c: f64) {
    let r = run(&agent(steps, mocks, out, None), "hi", None).await;
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(r.output, Some(output));
    if steps == OWN_IN_EXPR {
        assert_eq!(r.output_meta.map(|m| m.confidence), Some(c));
    }
}
