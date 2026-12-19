//! Asking people: keys, pausing, resuming with answers (checked against the request),
//! `need: any|all`, confirmations, timeouts.

use std::sync::Arc;
use std::time::Duration;

use agenz_engine::{EngineError, MockReply};
use agenz_model::{ErrorKind, Event, HostError, RunStatus};
use agenz_ports::HumanReply;
use agenz_testkit::{FakeClock, FnHost, MemStore};
use rstest::rstest;
use serde_json::{Value, json};

use crate::common::*;

fn host() -> FnHost {
    FnHost::new().tool("echo", Ok).tool("pay", |v| Ok(json!({"paid": v["amount"]})))
}

/// The answer's value as the step's result, returned as the run's output.
fn asking(spec: AskSpec) -> Agent {
    Agent::new(vec![S::ask("q", spec), S::ret("out", ex("$q"))])
        .choice("Plan", &["basic", "pro"], &["custom"])
        .people(&["alice", "bob"])
        .list("drafts")
}

struct Round {
    /// Answers given to `resume`.
    answers: Value,
    /// Pending keys after it (empty: the run completed).
    pending: &'static [&'static str],
}

fn round(answers: Value, pending: &'static [&'static str]) -> Round {
    Round { answers, pending }
}

#[rstest]
#[case::yes_no_to_user(AskSpec::new("Go?"), &["q"], vec![round(json!({"q": "yes"}), &[])], json!(true))]
#[case::yes_no_accepts_booleans(AskSpec::new("Go?"), &["q"], vec![round(json!({"q": false}), &[])], json!(false))]
#[case::a_bare_ask_id_names_the_one_request(
    AskSpec::new("Go?").to(&["alice"]), &["q"], vec![round(json!({"q": "no"}), &[])], json!(false))]
#[case::pick_one_of_a_type(
    AskSpec::new("Plan?").of_type("Plan"), &["q"], vec![round(json!({"q": "pro"}), &[])], json!("pro"))]
#[case::pick_one_with_fields(
    AskSpec::new("Plan?").of_type("Plan"), &["q"],
    vec![round(json!({"q": {"custom": {"note": "x"}}}), &[])], json!({"custom": {"note": "x"}}))]
#[case::pick_one_other(
    AskSpec::new("Plan?").of_type("Plan").other(), &["q"],
    vec![round(json!({"q": {"other": "free"}}), &[])], json!({"other": "free"}))]
#[case::pick_many(
    AskSpec::new("Plans?").of_type("Plan").many(1, Some(2)), &["q"],
    vec![round(json!({"q": ["pro", "basic", "pro"]}), &[])], json!({"picked": ["pro", "basic"]}))]
#[case::pick_many_with_other(
    AskSpec::new("Plans?").of_type("Plan").many(0, None).other(), &["q"],
    vec![round(json!({"q": {"picked": ["pro"], "other": "x"}}), &[])], json!({"picked": ["pro"], "other": "x"}))]
#[case::need_all_waits_for_everyone(
    AskSpec::new("Go?").to(&["alice", "bob"]).all(), &["q@alice", "q@bob"],
    vec![round(json!({"q@bob": "no"}), &["q@alice"]), round(json!({"q@alice": "yes"}), &[])],
    json!({"alice": true, "bob": false}))]
#[case::need_any_takes_the_first_answer(
    AskSpec::new("Go?").to(&["alice", "bob"]), &["q@alice", "q@bob"],
    vec![round(json!({"q@bob": "yes"}), &[])], json!(true))]
#[tokio::test]
async fn ask_step(#[case] spec: AskSpec, #[case] first: &[&str], #[case] rounds: Vec<Round>, #[case] output: Value) {
    let h = H::new(asking(spec), host(), Mocks::new());
    let mut r = h.run("").await;
    assert_eq!(r.status, RunStatus::Paused, "{r:?}");
    assert_eq!(r.pending.iter().map(|p| p.key.as_str()).collect::<Vec<_>>(), first);
    for round in rounds {
        r = h.resume(&r, round.answers).await;
        assert_eq!(r.pending.iter().map(|p| p.key.as_str()).collect::<Vec<_>>(), round.pending, "{r:?}");
    }
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(r.output, Some(output));
    // The ask step was counted once, however many times it re-ran.
    assert_eq!(r.meta.runs["q"], 1);
    let cp = h.store.get(r.run_id).unwrap();
    assert!(cp.answers.is_empty() && cp.pending.is_empty());
}

/// Answers are checked against the request before any is used; the run stays paused.
#[rstest]
#[case::not_a_choice(AskSpec::new("Plan?").of_type("Plan"), json!({"q": "gold"}))]
#[case::not_yes_or_no(AskSpec::new("Go?"), json!({"q": "maybe"}))]
#[case::other_not_allowed(AskSpec::new("Plan?").of_type("Plan"), json!({"q": {"other": "x"}}))]
#[case::missing_fields(AskSpec::new("Plan?").of_type("Plan"), json!({"q": {"custom": {}}}))]
#[case::too_many(AskSpec::new("Plans?").of_type("Plan").many(0, Some(1)), json!({"q": ["pro", "basic"]}))]
#[case::too_few(AskSpec::new("Plans?").of_type("Plan").many(2, None), json!({"q": ["pro"]}))]
#[case::not_offered(AskSpec::new("Draft?").from("$drafts"), json!({"q": "zzz"}))]
#[case::unknown_key(AskSpec::new("Go?"), json!({"nope": "yes"}))]
#[case::one_bad_answer_rejects_all(AskSpec::new("Go?").to(&["alice", "bob"]).all(), json!({"q@alice": "yes", "q@bob": 3}))]
#[tokio::test]
async fn invalid_answers(#[case] spec: AskSpec, #[case] answers: Value) {
    let h = H::new(asking(spec), host(), Mocks::new());
    let r = h.run("").await;
    assert_eq!(r.status, RunStatus::Paused);
    let Value::Object(m) = answers else { unreachable!() };
    let e = h.engine.resume(r.run_id, m, h.opts()).await.unwrap_err();
    assert!(matches!(e, EngineError::InvalidAnswer { .. }), "{e:?}");
    let again = h.engine.get(r.run_id).await.unwrap().unwrap();
    assert_eq!(again.status, RunStatus::Paused);
    assert_eq!(again.pending.len(), r.pending.len());
}

/// Choices read from state are offered as they are.
#[tokio::test]
async fn choices_from_state() {
    let agent = Agent::new(vec![
        S::tool("load", "echo").with(lit(json!(["d1", "d2"]))).save("drafts"),
        S::ask("q", AskSpec::new("Which?").from("$drafts")),
        S::ret("out", ex("$q")),
    ])
    .list("drafts");
    let h = H::new(agent, host(), Mocks::new());
    let r = h.run("").await;
    let offered: Vec<Value> = r.pending[0].choices.iter().map(|c| c.value.clone()).collect();
    assert_eq!(offered, [json!("d1"), json!("d2")]);
    let r = h.resume(&r, json!({"q": "d2"})).await;
    assert_eq!(r.output, Some(json!("d2")));
}

/// A person handler that answers at once: no pause.
#[rstest]
#[case::answer(Ok(HumanReply::Answer(json!("yes"))), RunStatus::Completed, None)]
#[case::invalid_answer(Ok(HumanReply::Answer(json!("perhaps"))), RunStatus::Failed, Some(ErrorKind::InvalidAnswer))]
#[case::host_failure(Err(HostError::failed("down")), RunStatus::Failed, Some(ErrorKind::Host))]
#[case::defer(Ok(HumanReply::Defer), RunStatus::Paused, None)]
#[tokio::test]
async fn people_answering_now(
    #[case] reply: Result<HumanReply, HostError>,
    #[case] status: RunStatus,
    #[case] kind: Option<ErrorKind>,
) {
    let host = host().ask("user", move |_| reply.clone());
    let h = H::new(asking(AskSpec::new("Go?")), host, Mocks::new());
    let r = h.run("").await;
    assert_eq!(r.status, status, "{r:?}");
    assert_eq!(r.error.map(|e| e.kind), kind);
    assert_eq!(h.host.asked(), [("user".to_string(), "q".to_string())]);
}

/// The question is rendered, saved in a checkpoint before delivery, and announced with
/// `ask_pending` when deferred.
#[tokio::test]
async fn request_is_saved_before_delivery() {
    let store = MemStore::new();
    let seen = store.clone();
    let host = FnHost::new().ask("alice", move |req| {
        // The checkpoint already holds the request.
        let cp = seen.get(req.run_id).expect("saved before delivery");
        assert_eq!(cp.pending.iter().map(|p| p.key.clone()).collect::<Vec<_>>(), ["q"]);
        Ok(HumanReply::Defer)
    });
    let h = H::on_store(asking(AskSpec::new("Go {{ $input }}?").to(&["alice"])), host, Setup::default(), store);
    let r = h.run("now").await;
    assert_eq!(r.status, RunStatus::Paused);
    assert_eq!(r.pending[0].question, "Go now?");
    assert_eq!(r.pending[0].to, "alice");
    let kinds: Vec<&str> = h
        .events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match &e.event {
            Event::AskPending { .. } => Some("ask_pending"),
            Event::RunEnded { .. } => Some("run_ended"),
            Event::StepEnded { .. } => Some("step_ended"),
            _ => None,
        })
        .collect();
    assert_eq!(kinds, ["ask_pending", "run_ended"]);
}

/// Confirmations: `<step>.confirm` for a tool step, `<step>.confirm.<n>` for the n-th
/// confirmed call a prompt's model makes; `no` skips the call.
#[rstest]
#[case::tool_step_confirmed(false, "yes", json!({"paid": 5}), 1)]
#[case::tool_step_declined(false, "no", json!({"declined": true, "by": "user"}), 0)]
#[case::model_call_confirmed(true, "yes", json!("done"), 1)]
#[case::model_call_declined(true, "no", json!("done"), 0)]
#[tokio::test]
async fn confirm(#[case] by_model: bool, #[case] answer: &str, #[case] output: Value, #[case] calls: usize) {
    let tool = ToolSpec::new("pay").confirm(AskSpec::new("Pay {{ $amount }}?"));
    let (step, key) = if by_model {
        (S::prompt("reply", "help").tools(&["pay"], 3), "reply.confirm.1")
    } else {
        (S::tool("reply", "pay").with(obj([("amount", lit(json!(5)))])), "reply.confirm")
    };
    let agent = Agent::new(vec![step]).tool(tool);
    let mocks = Mocks::new().on(
        "reply",
        MockReply { calls: vec![("pay".into(), json!({"amount": 5}))], ..MockReply::value(json!("done")) },
    );
    let h = H::new(agent, host(), mocks);
    let r = h.run("").await;
    assert_eq!(r.status, RunStatus::Paused, "{r:?}");
    assert_eq!(r.pending[0].key, key);
    assert_eq!(r.pending[0].question, "Pay 5?");
    assert!(
        matches!(&r.pending[0].kind, agenz_model::AskKind::Confirm { tool, input } if tool == "pay" && input["amount"] == 5)
    );
    let r = h.resume(&r, json!({ key: answer })).await;
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(r.output, Some(output));
    assert_eq!(h.host.tool_calls().len(), calls);
}

/// An inline `ask.<person>(...)` inside a value: key `<step>.<path>`.
#[tokio::test]
async fn inline_ask() {
    let agent = Agent::new(vec![
        S::tool("send", "echo")
            .with(obj([("ok", ex("$__ask0")), ("n", ex("$__ask1"))]))
            .inline("with.ok", AskSpec::new("Send?").to(&["alice"]))
            .inline("with.n", AskSpec::new("Plan?").of_type("Plan").to(&["bob"])),
    ])
    .people(&["alice", "bob"])
    .choice("Plan", &["basic", "pro"], &[]);
    let h = H::new(agent, host(), Mocks::new());
    let r = h.run("").await;
    // Every unanswered ask of the step is delivered before it pauses.
    assert_eq!(r.pending.iter().map(|p| p.key.as_str()).collect::<Vec<_>>(), ["send.with.ok", "send.with.n"]);
    let r = h.resume(&r, json!({"send.with.n": "pro"})).await;
    assert_eq!(r.pending.iter().map(|p| p.key.as_str()).collect::<Vec<_>>(), ["send.with.ok"]);
    let r = h.resume(&r, json!({"send.with.ok": "yes"})).await;
    assert_eq!(r.output, Some(json!({"ok": true, "n": "pro"})), "{r:?}");
    assert!(h.host.tool_calls().len() == 1);
}

/// Ask timeouts run from the first delivery: the default is the answer; without one the
/// step fails with `Timeout`.
#[rstest]
#[case::default_used(Some(json!("no")), RunStatus::Completed, Some(json!(false)))]
#[case::no_default_fails(None, RunStatus::Failed, None)]
#[tokio::test]
async fn ask_timeout(#[case] default: Option<Value>, #[case] status: RunStatus, #[case] output: Option<Value>) {
    let clock = FakeClock::at(1_000_000);
    let spec = AskSpec::new("Go?").timeout(60_000, default);
    let setup = Setup { clock: Some(clock.clone()), ..Default::default() };
    let h = H::with(asking(spec), host(), setup);
    let r = h.run("").await;
    assert_eq!(r.status, RunStatus::Paused);
    assert_eq!(r.pending[0].deadline_ms, Some(1_060_000));
    // Before the deadline nothing moves.
    clock.advance(30_000);
    let r2 = h.engine.tick(r.run_id, h.opts()).await.unwrap();
    assert_eq!(r2.status, RunStatus::Paused);
    clock.advance(31_000);
    let r3 = h.engine.tick(r.run_id, h.opts()).await.unwrap();
    assert_eq!(r3.status, status, "{r3:?}");
    assert_eq!(r3.output, output);
    if status == RunStatus::Failed {
        assert_eq!(r3.error.unwrap().kind, ErrorKind::Timeout);
        assert_eq!(r3.meta.stopped_by.as_deref(), Some("timeout:q"));
    }
    // The question was delivered once.
    assert_eq!(h.host.asked().len(), 1);
}

/// A person handler that times out gives the default at once.
#[tokio::test]
async fn ask_person_timeout_takes_the_default() {
    let host = host().ask("user", |_| Err(HostError::Timeout));
    let h = H::new(asking(AskSpec::new("Go?").timeout(1000, Some(json!("yes")))), host, Mocks::new());
    let r = h.run("").await;
    assert_eq!(r.output, Some(json!(true)), "{r:?}");
}

/// A default that answered for someone is a guess: the step rates 0, also when it
/// pauses for someone else first and resumes with their answer.
#[rstest]
#[case::nobody_else_asked(&["alice"], false)]
#[case::someone_else_answers_later(&["alice", "bob"], true)]
#[tokio::test]
async fn a_default_answer_rates_zero(#[case] to: &[&str], #[case] pauses: bool) {
    let host = host()
        .ask("alice", |_| Err(HostError::Timeout))
        .ask("bob", |_| Ok(HumanReply::Defer));
    let spec = AskSpec::new("Go?").to(to).all().timeout(60_000, Some(json!("yes")));
    let h = H::new(asking(spec), host, Mocks::new());
    let mut r = h.run("").await;
    if pauses {
        assert_eq!(r.status, RunStatus::Paused, "{r:?}");
        r = h.resume(&r, json!({"q@bob": "yes"})).await;
    }
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    let q = h.events.lock().unwrap().iter().rev().find_map(|e| match &e.event {
        Event::StepEnded { step, meta, .. } if step.as_str() == "q" => Some(meta.clone()),
        _ => None,
    });
    assert_eq!(q.flatten().map(|m| m.confidence), Some(0.0));
}

/// A branch that asks pauses only itself; the run pauses when nothing else can move.
#[tokio::test(start_paused = true)]
async fn a_branch_pauses_while_others_finish() {
    let agent = Agent::new(vec![
        S::route("f").next(par(&["a", "b"], "j")),
        S::ask("a", AskSpec::new("Go?")).next(to("j")),
        S::tool("b", "slow").with(lit(json!("B"))).next(to("j")),
        S::ret("j", obj([("a", ex("$a")), ("b", ex("$b"))])),
    ]);
    let host = host().slow_tool("slow", Duration::from_millis(100), Ok);
    let h = H::new(agent, host, Mocks::new());
    let r = h.run("").await;
    assert_eq!(r.status, RunStatus::Paused);
    assert_eq!(r.pending[0].key, "a");
    // `b` finished before the run paused.
    assert!(h.steps().contains(&"b".to_string()));
    let cp = h.store.get(r.run_id).unwrap();
    assert_eq!(cp.threads.len(), 3);
    let r = h.resume(&r, json!({"a": "yes"})).await;
    assert_eq!(r.output, Some(json!({"a": true, "b": "B"})), "{r:?}");
    assert_eq!(h.started(), ["f", "a@1", "b@2", "a@1", "j"]);
}

/// Resuming a run that is not paused, or that another worker took first.
#[tokio::test]
async fn resume_not_paused() {
    let h = H::new(asking(AskSpec::new("Go?")), host(), Mocks::new());
    let r = h.run("").await;
    let done = h.resume(&r, json!({"q": "yes"})).await;
    assert_eq!(done.status, RunStatus::Completed);
    let Value::Object(m) = json!({"q": "yes"}) else { unreachable!() };
    let e = h.engine.resume(r.run_id, m, h.opts()).await.unwrap_err();
    assert!(matches!(e, EngineError::NotPaused { .. }), "{e:?}");
}

/// Another worker saves the checkpoint between this worker's load and its claim: the
/// compare-and-set fails and `resume` reports `NotPaused`; nothing runs.
#[tokio::test]
async fn resume_loses_the_compare_and_set() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use agenz_engine::{Engine, EngineOptions};
    use agenz_model::{Checkpoint, RunId, StoreError};
    use agenz_ports::{CheckpointStore, RunFilter, RunSummary, async_trait};

    struct Racy {
        inner: Arc<MemStore>,
        armed: AtomicBool,
    }
    #[async_trait]
    impl CheckpointStore for Racy {
        async fn load(&self, run: RunId) -> Result<Option<Checkpoint>, StoreError> {
            let cp = self.inner.load(run).await?;
            if let Some(c) = &cp
                && self.armed.swap(false, Ordering::SeqCst)
            {
                let mut other = c.clone();
                other.version += 1;
                self.inner.save(&other, Some(c.version)).await?;
            }
            Ok(cp)
        }
        async fn save(&self, cp: &Checkpoint, expected: Option<u64>) -> Result<(), StoreError> {
            self.inner.save(cp, expected).await
        }
        async fn purge(&self, before_ms: u64) -> Result<u64, StoreError> {
            self.inner.purge(before_ms).await
        }
        async fn list(&self, f: &RunFilter) -> Result<Vec<RunSummary>, StoreError> {
            self.inner.list(f).await
        }
    }

    let mem = MemStore::new();
    let racy = Arc::new(Racy { inner: mem.clone(), armed: AtomicBool::new(false) });
    let (program, compiled) = asking(AskSpec::new("Go?")).build();
    let host = host();
    let engine = Engine::new(
        program,
        compiled,
        Default::default(),
        Arc::new(host.clone()),
        racy.clone(),
        EngineOptions::default(),
    );
    let r = engine.start(agenz_model::RunInput::default(), Default::default()).await.unwrap();
    assert_eq!(r.status, RunStatus::Paused);
    racy.armed.store(true, Ordering::SeqCst);
    let Value::Object(m) = json!({"q": "yes"}) else { unreachable!() };
    let e = engine.resume(r.run_id, m, Default::default()).await.unwrap_err();
    assert!(matches!(e, EngineError::NotPaused { .. }), "{e:?}");
    assert_eq!(mem.get(r.run_id).unwrap().status, RunStatus::Paused);
}

/// Two workers resume the same paused run at once: one wins, the other gets
/// `NotPaused`.
#[tokio::test]
async fn resume_race_one_wins() {
    let h = H::new(asking(AskSpec::new("Go?")), host(), Mocks::new());
    let r = h.run("").await;
    let other = h.engine.clone();
    let Value::Object(m) = json!({"q": "yes"}) else { unreachable!() };
    let (a, b) = tokio::join!(h.engine.resume(r.run_id, m.clone(), h.opts()), other.resume(r.run_id, m, h.opts()));
    let wins = [&a, &b].iter().filter(|x| x.as_ref().is_ok_and(|r| r.status == RunStatus::Completed)).count();
    let lost = [&a, &b].iter().filter(|x| matches!(x, Err(EngineError::NotPaused { .. }))).count();
    assert_eq!((wins, lost), (1, 1), "{a:?} {b:?}");
}

/// The resumed step re-runs with its progress: a prompt step does not repeat the model
/// calls it made before the confirmation.
#[tokio::test]
async fn prompt_progress_survives_the_pause() {
    use agenz_testkit::{Reply, ScriptedLlm};
    let agent = || {
        Agent::new(vec![S::prompt("reply", "help").tools(&["pay", "echo"], 3)])
            .tool(ToolSpec::new("pay").confirm(AskSpec::new("Pay?")))
    };
    let llm = ScriptedLlm::new([
        Reply::ToolCalls(vec![("echo".into(), json!({"x": 1})), ("pay".into(), json!({"amount": 2}))]),
        Reply::text("all done"),
    ]);
    let mut setup = Setup { mocks: None, ..Default::default() };
    setup.adapters.insert("gw".into(), llm.clone() as Arc<dyn agenz_ports::LlmAdapter>);
    let h = H::with(agent(), host(), setup);
    let r = h.run("").await;
    assert_eq!(r.status, RunStatus::Paused, "{r:?}");
    assert_eq!(llm.calls(), 1);
    // `echo` ran before the pause; it is not called again.
    assert_eq!(h.host.tool_calls(), [("echo".to_string(), json!({"x": 1}))]);
    let r = h.resume(&r, json!({"reply.confirm.1": "yes"})).await;
    assert_eq!(r.output, Some(json!("all done")), "{r:?}");
    assert_eq!(llm.calls(), 2);
    assert_eq!(h.host.tool_calls().len(), 2);
    let last = llm.last_request().unwrap();
    assert_eq!(last.messages.len(), 4, "system (the rating), user, the calls, their results");
    assert_eq!(r.meta.usage.input_tokens, 20);
}
