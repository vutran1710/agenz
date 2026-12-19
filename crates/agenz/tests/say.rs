//! `say:` is a hook (spec "Telling people"): `say_before:` once a step has its input,
//! `say:` after it succeeds, and a case's or `on_error`'s `say:` when the run takes that
//! edge. Telling does not wait. Each message is a `said` event, sent after the
//! person's channel took it: an `http` POST, a channel plugin's `say`; for `pause`, `{}`
//! and the implicit `user` the event is the delivery. Hooks never change a step's
//! result or what it passes on.

use std::sync::{Arc, Mutex};

use agenz::model::{AskRequest, Event, HostError, PersonDecl, SayRequest};
use agenz::ports::async_trait;
use agenz::{AgentBuilder, Cx, HumanChannel, HumanReply, RunStatus};
use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use futures::StreamExt;
use rstest::rstest;
use serde_json::{Map, Value, json};

/// `PERSON` is who is told; `ON_ERROR` the pay step's `on_error`, `NEXT` what follows it.
const DESK: &str = r##"
name: desk
ask:
  lead:
    http: { url: $env.LEAD_URL, retry: { attempts: 1, backoff: fixed } }
  customer: pause
  frontdesk: {}
  oncall:
    slack: { channel: "#ops" }
tools:
  pay: {}
steps:
  pay:
    tool: pay
    with: { order: $input }
    say_before: { PERSON: "Paying {{ $input }}." }
    say: { PERSON: { message: "Paid {{ $pay.amount }}.", metadata: { amount: $pay.amount } } }
ON_ERROR
NEXT
"##;

fn source(person: &str, on_error: &str, next: &str) -> String {
    DESK.replace("PERSON", person).replace("ON_ERROR\n", on_error).replace("NEXT\n", next)
}

type Seen = Arc<Mutex<Vec<Value>>>;

async fn receive(State((seen, status)): State<(Seen, u16)>, Json(body): Json<Value>) -> StatusCode {
    seen.lock().unwrap().push(body);
    StatusCode::from_u16(status).unwrap()
}

/// The lead's endpoint, replying `status`.
async fn lead(status: u16) -> (Seen, String) {
    let seen: Seen = Seen::default();
    let app = Router::new().route("/say", post(receive)).with_state((seen.clone(), status));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (seen, format!("http://{addr}/say"))
}

#[derive(Default)]
struct Slack {
    said: Mutex<Vec<SayRequest>>,
}

#[async_trait]
impl HumanChannel for Slack {
    fn kind(&self) -> &str {
        "slack"
    }
    async fn ask(&self, _: &PersonDecl, _: &AskRequest, _: &Cx) -> Result<HumanReply, HostError> {
        Ok(HumanReply::Defer)
    }
    async fn say(&self, _: &PersonDecl, request: &SayRequest, _: &Cx) -> Result<(), HostError> {
        self.said.lock().unwrap().push(request.clone());
        Ok(())
    }
}

fn builder(src: &str, url: &str, slack: Arc<Slack>) -> AgentBuilder {
    AgentBuilder::from_source(src.to_string(), None)
        .env_map([("LEAD_URL".to_string(), url.to_string())])
        .person("frontdesk", |_, _| futures::future::ready(Ok(HumanReply::Answer(json!("ok")))))
        .tool("pay", |_, _| async { Ok(json!({"amount": 5})) })
        .channel(slack)
}

/// One event of a run, by name, with a `said`'s person, message and hook.
#[derive(Debug, PartialEq)]
enum Ev {
    Said(String, String, String),
    Other(String),
}

/// A run's events (as `Ev`), and its result.
async fn events(b: AgentBuilder, input: &str) -> (Vec<Ev>, agenz::RunResult) {
    let agent = b.build().unwrap();
    let mut s = agent.stream(input);
    let mut out = vec![];
    while let Some(e) = s.next().await {
        out.push(match e.event {
            Event::Said { to, message, hook, .. } => Ev::Said(to, message, hook.as_str().to_string()),
            other => Ev::Other(other.type_name().to_string()),
        });
    }
    (out, s.result().await.unwrap())
}

fn saids(evs: &[Ev]) -> Vec<(String, String, String)> {
    evs.iter()
        .filter_map(|e| match e {
            Ev::Said(a, b, c) => Some((a.clone(), b.clone(), c.clone())),
            Ev::Other(_) => None,
        })
        .collect()
}

fn pos(evs: &[Ev], want: &Ev) -> usize {
    evs.iter().position(|e| e == want).unwrap_or_else(|| panic!("no {want:?} in {evs:?}"))
}

fn other(name: &str) -> Ev {
    Ev::Other(name.into())
}

fn said(to: &str, message: &str, hook: &str) -> Ev {
    Ev::Said(to.into(), message.into(), hook.into())
}

/// Every kind of person is told, before the action and after it, without waiting.
#[rstest]
#[case::paused_person("customer")]
#[case::app_person("frontdesk")]
#[case::http_person("lead")]
#[case::plugin("oncall")]
#[tokio::test]
async fn hooks_tell_every_kind_of_person(#[case] person: &str) {
    let (_, url) = lead(200).await;
    let (evs, r) = events(builder(&source(person, "", ""), &url, Arc::default()), "A-1").await;
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(r.output, Some(json!({"amount": 5})), "the hook does not change the result");
    let p = person.to_string();
    assert_eq!(
        saids(&evs),
        [(p.clone(), "Paying A-1.".into(), "before".into()), (p, "Paid 5.".into(), "after".into())]
    );
}

/// `say_before`, the action, `say`, the case's `say`, then the step ends; the case's
/// message reads the step's own result.
#[tokio::test]
async fn hooks_go_in_order_and_a_case_reads_the_result() {
    let next = "    match: $pay.amount > 1\n    next:\n      true: { to: end, say: { customer: \"Refunded {{ $pay.amount }} in full.\" } }\n      false: end\n";
    let (evs, r) = events(builder(&source("customer", "", next), "http://x/", Arc::default()), "A-1").await;
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    let order = [
        pos(&evs, &said("customer", "Paying A-1.", "before")),
        pos(&evs, &other("tool_called")),
        pos(&evs, &said("customer", "Paid 5.", "after")),
        pos(&evs, &said("customer", "Refunded 5 in full.", "edge")),
        pos(&evs, &other("step_ended")),
    ];
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?} in {evs:?}");
}

/// A step with only hooks passes on what it received, and the implicit `user` is told.
#[tokio::test]
async fn a_hook_only_step_passes_its_input_on() {
    let src =
        "name: t\nsteps:\n  hi:\n    say: { user: \"Hello {{ $input }}\" }\n  done:\n    return: { got: $input }\n";
    let (evs, r) = events(AgentBuilder::from_source(src.to_string(), None), "A-1").await;
    assert_eq!(r.output, Some(json!({"got": "A-1"})), "{r:?}");
    assert_eq!(saids(&evs), [("user".to_string(), "Hello A-1".to_string(), "after".to_string())]);
}

/// A step that pauses and resumes sends its `say_before` once.
#[tokio::test]
async fn before_hook_sent_once_across_a_pause() {
    let src = "name: t\nask:\n  customer: pause\nsteps:\n  decide:\n    say_before: { customer: One question first. }\n    ask: { customer: Go on? }\n    choices: yes/no\n";
    let agent = AgentBuilder::from_source(src.to_string(), None).build().unwrap();
    let mut count = 0;
    let mut s = agent.stream("x");
    while let Some(e) = s.next().await {
        count += matches!(e.event, Event::Said { .. }) as usize;
    }
    let paused = s.result().await.unwrap();
    assert_eq!(paused.status, RunStatus::Paused, "{paused:?}");
    let answers: Map<String, Value> = json!({ "decide": true }).as_object().unwrap().clone();
    let mut s = agent.stream_resume(paused.run_id, answers);
    while let Some(e) = s.next().await {
        count += matches!(e.event, Event::Said { .. }) as usize;
    }
    assert_eq!(s.result().await.unwrap().status, RunStatus::Completed);
    assert_eq!(count, 1);
}

/// In a cycle, each run of a step sends its hooks again, under a new key.
#[tokio::test]
async fn hooks_resend_in_a_cycle() {
    let src = "name: t\nask:\n  oncall:\n    slack: { channel: \"#ops\" }\nsteps:\n  s:\n    say: { oncall: \"round {{ $run.runs.s }}\" }\n    match: $run.runs.s < 2\n    next:\n      true: s\n      false: end\n";
    let slack = Arc::new(Slack::default());
    let (_, r) = events(AgentBuilder::from_source(src.to_string(), None).channel(slack.clone()), "x").await;
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    let got: Vec<(String, String)> =
        slack.said.lock().unwrap().iter().map(|q| (q.key.clone(), q.message.clone())).collect();
    assert_eq!(
        got,
        [("s#1.after.oncall".to_string(), "round 1".to_string()), ("s#2.after.oncall".into(), "round 2".into())]
    );
}

/// A message after the action that is not delivered keeps the action's result: with
/// `on_error: skip` the run goes on (no `said`), with `fail` the run fails.
#[rstest]
#[case::skip("    on_error: skip\n", RunStatus::Completed)]
#[case::fail("", RunStatus::Failed)]
#[tokio::test]
async fn after_hook_failure_keeps_the_result(#[case] on_error: &str, #[case] status: RunStatus) {
    let (_, url) = lead(500).await;
    let src = source("customer", on_error, "  done:\n    return: { paid: $pay }\n")
        .replace("say: { customer: { message", "say: { lead: { message");
    let (evs, r) = events(builder(&src, &url, Arc::default()), "A-1").await;
    assert_eq!(r.status, status, "{r:?}");
    assert!(!saids(&evs).iter().any(|(to, _, _)| to == "lead"), "{evs:?}");
    if status == RunStatus::Completed {
        assert_eq!(r.output, Some(json!({"paid": {"amount": 5}})));
    }
}

/// `http`: one POST per message, with its hook and metadata; a status that is not 2xx
/// fails the step, and no `said` shows for a message that was not delivered.
#[rstest]
#[case::delivered(200, RunStatus::Completed, 2)]
#[case::refused(404, RunStatus::Failed, 0)]
#[tokio::test]
async fn http_people_get_a_post(#[case] status: u16, #[case] expect: RunStatus, #[case] events_n: usize) {
    let (seen, url) = lead(status).await;
    let (evs, r) = events(builder(&source("lead", "", ""), &url, Arc::default()), "A-1").await;
    assert_eq!(r.status, expect, "{r:?}");
    assert_eq!(saids(&evs).len(), events_n, "{evs:?}");
    let seen = seen.lock().unwrap();
    let b = &seen[0];
    assert_eq!((b["type"].as_str(), b["to"].as_str(), b["step"].as_str()), (Some("say"), Some("lead"), Some("pay")));
    assert_eq!((b["message"].as_str(), b["hook"].as_str()), (Some("Paying A-1."), Some("before")));
    assert_eq!(b["run_id"], json!(r.run_id));
    if status == 200 {
        assert_eq!((seen[1]["hook"].as_str(), &seen[1]["metadata"]), (Some("after"), &json!({"amount": 5})));
    }
}

/// A channel plugin's `say` gets the request: key, message, hook and metadata.
#[tokio::test]
async fn a_channel_plugin_says_it() {
    let slack = Arc::new(Slack::default());
    let (_, r) = events(builder(&source("oncall", "", ""), "http://x/", slack.clone()), "A-1").await;
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    let got = slack.said.lock().unwrap();
    assert_eq!(got.iter().map(|q| q.key.as_str()).collect::<Vec<_>>(), ["pay#1.before.oncall", "pay#1.after.oncall"]);
    assert_eq!(got[1].metadata, Some(json!({"amount": 5})));
}

/// Mocked runs never reach a channel; the events still show.
#[tokio::test]
async fn mocked_runs_reach_no_channel() {
    let (seen, url) = lead(200).await;
    let b = builder(&source("lead", "", ""), &url, Arc::default())
        .answer_all(Arc::new(agenz::testing::MockHost::new(Arc::new(agenz::testing::Mocks::parse("{}").unwrap()))));
    let (evs, r) = events(b, "A-1").await;
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(saids(&evs).len(), 2);
    assert!(seen.lock().unwrap().is_empty());
}

/// An `on_error` edge's `say:` is told as the run takes that edge: after the failing
/// step ends, before the step it goes to does anything.
#[tokio::test]
async fn on_error_edge_says_at_target() {
    let src = "name: t\ntools:\n  pay: {}\n  fix: {}\nsteps:\n  pay:\n    tool: pay\n    on_error: { to: fix, say: { user: \"Trying again after {{ $input }} failed.\" } }\n    next: end\n  fix:\n    tool: fix\n";
    let b = AgentBuilder::from_source(src.to_string(), None)
        .tool("pay", |_, _| async { Err(HostError::Failed { message: "card declined".into() }) })
        .tool("fix", |_, _| async { Ok(json!("fixed")) });
    let (evs, r) = events(b, "A-1").await;
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    let told = said("user", "Trying again after A-1 failed.", "edge");
    let at = pos(&evs, &told);
    let pay_ended = evs.iter().position(|e| *e == other("step_ended")).unwrap();
    let fix_called = evs.iter().rposition(|e| *e == other("tool_called")).unwrap();
    assert!(pay_ended < at && at < fix_called, "{evs:?}");
    assert_eq!(saids(&evs).len(), 1);
}

/// A failing tool whose `on_error: skip` takes a case with a `say:`: the case's
/// message is told, whether the case ends the run or goes to a step.
#[rstest]
#[case::to_end("end")]
#[case::to_step("fix")]
#[tokio::test]
async fn skip_edge_tells_its_say(#[case] to: &str) {
    let src = format!(
        "name: t\ntools:\n  pay: {{}}\n  fix: {{}}\nsteps:\n  pay:\n    tool: pay\n    on_error: skip\n    match: $run.steps > 0\n    next:\n      true: {{ to: {to}, say: {{ user: \"Could not pay {{{{ $input }}}}.\" }} }}\n      false: end\n  fix:\n    tool: fix\n"
    );
    let b = AgentBuilder::from_source(src, None)
        .tool("pay", |_, _| async { Err(HostError::Failed { message: "card declined".into() }) })
        .tool("fix", |_, _| async { Ok(json!("fixed")) });
    let (evs, r) = events(b, "A-1").await;
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(saids(&evs), [("user".into(), "Could not pay A-1.".into(), "edge".into())], "{evs:?}");
}

/// An `on_error` edge's message that cannot be rendered (here it prints a field an
/// earlier tool's result lacks) does not hide the step's own error: the run fails with it.
#[tokio::test]
async fn on_error_say_failure_keeps_the_error() {
    let src = "name: t\ntools:\n  get: {}\n  pay: {}\n  fix: {}\nsteps:\n  get:\n    tool: get\n    save: info\n    next: pay\n  pay:\n    tool: pay\n    on_error: { to: fix, say: { user: \"Failed: {{ $info.code }}\" } }\n  fix:\n    tool: fix\n";
    let b = AgentBuilder::from_source(src.to_string(), None)
        .tool("get", |_, _| async { Ok(json!({})) })
        .tool("pay", |_, _| async { Err(HostError::Failed { message: "card declined".into() }) })
        .tool("fix", |_, _| async { Ok(json!("fixed")) });
    let (_, r) = events(b, "A-1").await;
    assert_eq!(r.status, RunStatus::Failed, "{r:?}");
    let msg = r.error.map(|e| e.message).unwrap_or_default();
    assert!(msg.contains("card declined"), "{msg}");
}

/// A message after the action that is not delivered, with `on_error` a step: the
/// edge's own `say:` is told (keyed `.on_error.`), and the target receives what the
/// failing step received.
#[tokio::test]
async fn after_hook_failure_to_a_step_tells_its_edge() {
    let (_, url) = lead(500).await;
    let src = source(
        "customer",
        "    on_error: { to: fix, say: { oncall: \"Could not tell the lead about {{ $input }}.\" } }\n",
        "  fix:\n    tool: fix\n    with: { got: $input }\n",
    )
    .replace("say: { customer: { message", "say: { lead: { message")
    .replace("  pay: {}\n", "  pay: {}\n  fix: {}\n");
    let slack = Arc::new(Slack::default());
    let got: Seen = Seen::default();
    let g = got.clone();
    let b = builder(&src, &url, slack.clone()).tool("fix", move |args, _| {
        g.lock().unwrap().push(args);
        async { Ok(json!("fixed")) }
    });
    let (_, r) = events(b, "A-1").await;
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    let keys: Vec<String> = slack.said.lock().unwrap().iter().map(|q| q.key.clone()).collect();
    assert_eq!(keys, ["pay#1.on_error.oncall"]);
    assert_eq!(slack.said.lock().unwrap()[0].message, "Could not tell the lead about A-1.");
    assert_eq!(got.lock().unwrap()[0]["got"], json!("A-1"));
}

/// A channel that takes longer than the step's time.
#[derive(Default)]
struct SlowSlack;

#[async_trait]
impl HumanChannel for SlowSlack {
    fn kind(&self) -> &str {
        "slack"
    }
    async fn ask(&self, _: &PersonDecl, _: &AskRequest, _: &Cx) -> Result<HumanReply, HostError> {
        Ok(HumanReply::Defer)
    }
    async fn say(&self, _: &PersonDecl, _: &SayRequest, _: &Cx) -> Result<(), HostError> {
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        Ok(())
    }
}

/// The step's time runs out while a message after the action is being delivered: the
/// action ran, so its result stands, and `on_error` decides the rest.
#[rstest]
#[case::skip("    on_error: skip\n", RunStatus::Completed)]
#[case::fail("", RunStatus::Failed)]
#[tokio::test]
async fn timeout_in_after_hook_keeps_the_result(#[case] on_error: &str, #[case] status: RunStatus) {
    let src = source("oncall", on_error, "  done:\n    return: { paid: $pay }\n")
        .replace("    say_before: { oncall: \"Paying {{ $input }}.\" }\n", "    timeout: 150ms\n")
        .replace("  pay:\n    tool: pay\n", "  pay:\n    tool: pay\n    next: done\n");
    let b = AgentBuilder::from_source(src, None)
        .env_map([("LEAD_URL".to_string(), "http://x/".to_string())])
        .person("frontdesk", |_, _| futures::future::ready(Ok(HumanReply::Answer(json!("ok")))))
        .tool("pay", |_, _| async { Ok(json!({"amount": 5})) })
        .channel(Arc::new(SlowSlack));
    let agent = b.build().unwrap();
    let r = agent.run("A-1").await.unwrap();
    assert_eq!(r.status, status, "{r:?}");
    if status == RunStatus::Completed {
        assert_eq!(r.output, Some(json!({"paid": {"amount": 5}})));
    } else {
        assert_eq!(r.meta.stopped_by.as_deref(), Some("timeout:pay"), "{r:?}");
    }
}

/// A `return:` step whose `say:` is not delivered: `on_error` applies, as on any step.
#[rstest]
#[case::skip("    on_error: skip\n", RunStatus::Completed)]
#[case::fail("", RunStatus::Failed)]
#[tokio::test]
async fn return_step_hook_failure_applies_on_error(#[case] on_error: &str, #[case] status: RunStatus) {
    let (_, url) = lead(500).await;
    let src = format!(
        "name: t\nask:\n  lead:\n    http: {{ url: $env.LEAD_URL, retry: {{ attempts: 1, backoff: fixed }} }}\nsteps:\n  done:\n    return: 1\n    say: {{ lead: \"finished\" }}\n{on_error}"
    );
    let b = AgentBuilder::from_source(src, None).env_map([("LEAD_URL".to_string(), url)]);
    let (_, r) = events(b, "A-1").await;
    assert_eq!(r.status, status, "{r:?}");
}

const POLL_TO_END: &str = "name: t\ntools:\n  poll: {}\nsteps:\n  poll:\n    tool: poll\n    max_runs: 2\n    on_max: { to: end, say: { user: \"Still {{ $input.state }} after {{ $run.runs.poll }} tries.\" } }\n    next: poll\n";
const ON_MAX_BACK: &str = "name: t\ntools:\n  poll: {}\nsteps:\n  a:\n    tool: poll\n    max_runs: 1\n    on_max: b\n    next: b\n  b:\n    tool: poll\n    max_runs: 1\n    on_max: a\n    next: a\n";
const IN_A_BRANCH: &str = "name: t\nlimits: { max_runs: 2 }\ntools:\n  poll: {}\nsteps:\n  start:\n    tool: poll\n    next: [left, right]\n  left:\n    tool: poll\n    match: $left.state == \"done\"\n    next: { true: join, false: left }\n  right:\n    tool: poll\n    next: join\n  join:\n    return: { l: $left, r: $right }\n";

/// A step past its `max_runs` does not run: the run takes its `on_max`. To the end, the
/// run completes with the last result, telling the edge's message as it ends; a chain of
/// `on_max` edges that comes back fails; in a branch, the end is not a way out, so the
/// branch fails.
#[rstest]
#[case::to_the_end_tells(POLL_TO_END, RunStatus::Completed, Some("max_runs:poll"), &["Still queued after 2 tries."])]
#[case::chain_back_fails(ON_MAX_BACK, RunStatus::Failed, Some("max_runs:a"), &[])]
#[case::in_a_branch_fails(IN_A_BRANCH, RunStatus::Failed, Some("max_runs:left"), &[])]
#[tokio::test]
async fn on_max_takes_its_edge(
    #[case] src: &str,
    #[case] status: RunStatus,
    #[case] stopped_by: Option<&str>,
    #[case] said: &[&str],
) {
    let b =
        AgentBuilder::from_source(src.to_string(), None).tool("poll", |_, _| async { Ok(json!({"state": "queued"})) });
    let (evs, r) = events(b, "j-1").await;
    assert_eq!(r.status, status, "{r:?}");
    assert_eq!(r.meta.stopped_by.as_deref(), stopped_by, "{r:?}");
    let told: Vec<String> = saids(&evs).into_iter().map(|(_, m, _)| m).collect();
    assert_eq!(told, said);
    if status == RunStatus::Completed {
        assert_eq!(r.output, Some(json!({"state": "queued"})));
        assert_eq!(r.meta.runs["poll"], 2);
    } else {
        assert_eq!(r.error.map(|e| e.kind), Some(agenz::model::ErrorKind::Limit), "{evs:?}");
    }
}

/// Each time a step's `on_max` is taken its message gets a new key (the run it stands
/// in for), so a channel that drops repeated keys drops none of them.
#[tokio::test]
async fn on_max_keys_are_new_each_time() {
    let src = "name: t\nask:\n  oncall:\n    slack: { channel: \"#ops\" }\ntools:\n  poll: {}\nsteps:\n  poll:\n    tool: poll\n    max_runs: 2\n    on_max: { to: give_up, say: { oncall: Giving up. } }\n    next: poll\n  give_up:\n    tool: poll\n    max_runs: 2\n    next: poll\n";
    let slack = Arc::new(Slack::default());
    let agent = AgentBuilder::from_source(src.to_string(), None)
        .tool("poll", |_, _| async { Ok(json!({})) })
        .channel(slack.clone())
        .build()
        .unwrap();
    let r = agent.run("j-1").await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    let keys: Vec<String> = slack.said.lock().unwrap().iter().map(|q| q.key.clone()).collect();
    assert_eq!(keys, ["poll#3.on_max.oncall", "poll#4.on_max.oncall", "poll#5.on_max.oncall"]);
}
