//! Who answers an ask: `ask(...)` asks the run's caller, `ask:<name>(...)` a person
//! declared under `humans:`. A handler the host registers for that person answers
//! first; else a person with an `http` channel gets the question POSTed and the step
//! waits for the answer; else the run pauses until `resume` brings it.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz::model::{AskRequest, HostError, HumanDecl};
use agenz::ports::async_trait;
use agenz::testing::{MockHost, Mocks};
use agenz::{AgentBuilder, AgentError, Cx, HumanChannel, HumanReply, RunStatus};
use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use rstest::rstest;
use serde_json::{Value, json};

/// `ASK` is replaced by the call under test (`ask`, `ask:admin`, ...); `DEFAULT` by
/// extra ask arguments.
const DESK: &str = r#"
agenz: 1
name: desk
inputs: { order: string }
outputs: { decision: Decision }
types:
  Decision: Approve | Reject
state: { decision: Decision }
humans:
  admin:
    http:
      url: $env.ADMIN_URL
      headers: { Authorization: "Bearer {{ $env.ADMIN_TOKEN }}" }
      timeout: 300ms
      retry: { attempts: 1, backoff: fixed }
  moderator:
entry: decide
steps:
  decide:
    type: match
    on: 'ASK("Refund order {{ $input.order }}?", Decision DEFAULT)'
    output: $decision
    cases: { Approve: done, Reject: done }
  done:
    type: end
    output: { decision: $decision }
"#;

#[derive(Clone, Debug)]
enum Reply {
    Answer(&'static str),
    Status(u16),
    Hang,
}

#[derive(Default)]
struct Receiver {
    script: VecDeque<Reply>,
    seen: Vec<(Value, HeaderMap)>,
}

type Shared = Arc<Mutex<Receiver>>;

async fn receive(State(r): State<Shared>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let reply = {
        let mut r = r.lock().unwrap();
        r.seen.push((body, headers));
        if r.script.len() > 1 { r.script.pop_front().unwrap() } else { r.script[0].clone() }
    };
    match reply {
        Reply::Answer(a) => Json(json!({ "answer": a })).into_response(),
        Reply::Status(s) => StatusCode::from_u16(s).unwrap().into_response(),
        Reply::Hang => {
            tokio::time::sleep(Duration::from_secs(30)).await;
            StatusCode::OK.into_response()
        }
    }
}

/// The admin's endpoint, answering with `script`.
async fn admin(script: Vec<Reply>) -> (Shared, String) {
    let shared: Shared = Arc::new(Mutex::new(Receiver { script: script.into(), seen: vec![] }));
    let app = Router::new().route("/asks", post(receive)).with_state(shared.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (shared, format!("http://{addr}/asks"))
}

fn builder(ask: &str, default: &str, url: &str) -> AgentBuilder {
    let src = DESK.replace("ASK", ask).replace(" DEFAULT", default);
    AgentBuilder::from_source(src, None)
        .env_map([("ADMIN_URL".to_string(), url.to_string()), ("ADMIN_TOKEN".to_string(), "s3cret".to_string())])
}

/// `DESK` plus `oncall`, reached on Slack: `channel` is its Slack channel.
fn with_oncall(channel: &str) -> AgentBuilder {
    let src = DESK.replace("ASK", "ask:oncall").replace(" DEFAULT", "").replace(
        "  moderator:\n",
        &format!("  moderator:\n  oncall:\n    slack: {{ channel: '{channel}', token: $env.SLACK_TOKEN }}\n"),
    );
    AgentBuilder::from_source(src, None).env_map([
        ("ADMIN_URL".to_string(), "http://unused.example/asks".to_string()),
        ("ADMIN_TOKEN".to_string(), "t".to_string()),
        ("SLACK_TOKEN".to_string(), "xoxb-1".to_string()),
    ])
}

fn answering(
    answer: &'static str,
) -> impl Fn(
    agenz::model::AskRequest,
    agenz::Cx,
) -> futures::future::Ready<Result<HumanReply, agenz::model::HostError>>
+ Send
+ Sync
+ 'static {
    move |_, _| futures::future::ready(Ok(HumanReply::Answer(json!(answer))))
}

/// Without a handler or a channel, the run pauses, and the pending ask says who it is for.
#[rstest]
#[case::the_caller("ask", "caller")]
#[case::a_person_without_a_channel("ask:moderator", "moderator")]
#[tokio::test]
async fn nobody_answers_so_the_run_pauses(#[case] ask: &str, #[case] to: &str) {
    let (seen, url) = admin(vec![Reply::Answer("Approve")]).await;
    let agent = builder(ask, "", &url).build().unwrap();
    let r = agent.run(json!({ "order": "A-1" })).await.unwrap();
    assert_eq!(r.status, RunStatus::Paused, "{r:?}");
    assert_eq!(r.pending[0].to, to);
    assert_eq!(r.pending[0].question, "Refund order A-1?");
    assert!(seen.lock().unwrap().seen.is_empty());
    let done = agent.resume(r.run_id, json!({ "decide.on.ask": "Reject" }).as_object().unwrap().clone()).await.unwrap();
    assert_eq!(done.output.unwrap()["decision"], "Reject");
}

/// A handler the host registers answers for that person, ahead of any channel.
#[rstest]
#[case::the_caller("ask", "caller")]
#[case::a_person_without_a_channel("ask:moderator", "moderator")]
#[case::a_person_with_a_channel("ask:admin", "admin")]
#[tokio::test]
async fn a_registered_handler_answers(#[case] ask: &str, #[case] name: &str) {
    let (seen, url) = admin(vec![Reply::Answer("Approve")]).await;
    let agent = builder(ask, "", &url).ask(name, answering("Reject")).build().unwrap();
    let r = agent.run(json!({ "order": "A-1" })).await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(r.output.unwrap()["decision"], "Reject");
    assert!(seen.lock().unwrap().seen.is_empty(), "the handler answered, not the channel");
}

/// A person with an `http` channel: the question is POSTed and the step waits for the
/// answer, retrying failed deliveries; when nobody answers in time the ask times out.
#[rstest]
#[case::answered_at_once(vec![Reply::Answer("Approve")], "", RunStatus::Completed, Some("Approve"), 1)]
#[case::answered_after_a_retry(vec![Reply::Status(503), Reply::Answer("Approve")], "", RunStatus::Completed, Some("Approve"), 2)]
#[case::never_answered_uses_the_default(vec![Reply::Hang], ", default: Reject", RunStatus::Completed, Some("Reject"), 2)]
#[case::never_answered_without_a_default(vec![Reply::Hang], "", RunStatus::Failed, None, 2)]
#[case::refused(vec![Reply::Status(403)], ", default: Reject", RunStatus::Failed, None, 1)]
#[tokio::test]
async fn a_person_reached_over_http(
    #[case] script: Vec<Reply>,
    #[case] default: &str,
    #[case] status: RunStatus,
    #[case] decision: Option<&str>,
    #[case] posts: usize,
) {
    let (seen, url) = admin(script).await;
    let agent = builder("ask:admin", default, &url).build().unwrap();
    let r = agent.run(json!({ "order": "A-1" })).await.unwrap();
    assert_eq!(r.status, status, "{r:?}");
    assert_eq!(r.output.as_ref().map(|o| o["decision"].clone()), decision.map(|d| json!(d)));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.seen.len(), posts);
    let (body, headers) = &seen.seen[0];
    assert_eq!(body["to"], "admin");
    assert_eq!(body["question"], "Refund order A-1?");
    assert_eq!(body["key"], "decide.on.ask");
    assert_eq!(headers["authorization"], "Bearer s3cret");
}

/// The test runner's mocked answers stand in for everyone, channels included.
#[tokio::test]
async fn mocked_answers_replace_every_channel() {
    let (seen, url) = admin(vec![Reply::Answer("Approve")]).await;
    let mocks = Mocks::parse("answers: { decide.on.ask: Reject }").unwrap();
    let agent = builder("ask:admin", "", &url).answer_all(Arc::new(MockHost::new(Arc::new(mocks)))).build().unwrap();
    let r = agent.run(json!({ "order": "A-1" })).await.unwrap();
    assert_eq!(r.output.unwrap()["decision"], "Reject");
    assert!(seen.lock().unwrap().seen.is_empty());
}

/// What a channel plugin saw: who, their resolved config, and the question.
type Asked = Arc<Mutex<Vec<(String, Value, String)>>>;

/// A channel plugin of any kind: answers `reply`, or defers when there is none (a real
/// one would post to Slack and resume the run when someone replies).
struct Plugin {
    kind: &'static str,
    reply: Option<&'static str>,
    asked: Asked,
}

impl Plugin {
    fn new(kind: &'static str, reply: Option<&'static str>) -> (Arc<Self>, Asked) {
        let asked = Asked::default();
        (Arc::new(Plugin { kind, reply, asked: asked.clone() }), asked)
    }
}

#[async_trait]
impl HumanChannel for Plugin {
    fn kind(&self) -> &str {
        self.kind
    }
    fn check(&self, person: &HumanDecl) -> Result<(), String> {
        let config = &person.channel.as_ref().unwrap().config;
        match config.get("channel").and_then(Value::as_str) {
            // A bare message: the facade adds where the config is written.
            Some(c) if !c.starts_with('#') => Err(format!("`{c}` must start with #")),
            _ => Ok(()),
        }
    }
    async fn ask(&self, person: &HumanDecl, request: &AskRequest, _cx: &Cx) -> Result<HumanReply, HostError> {
        let config = person.channel.as_ref().unwrap().config.clone();
        self.asked.lock().unwrap().push((person.name.clone(), config, request.question.clone()));
        Ok(match self.reply {
            Some(a) => HumanReply::Answer(json!(a)),
            None => HumanReply::Defer,
        })
    }
}

/// `humans.oncall.slack: {...}`: the plugin registered for `slack` asks them, with the
/// config resolved.
#[rstest]
#[case::answers(Some("Approve"), RunStatus::Completed)]
#[case::delivers_and_defers(None, RunStatus::Paused)]
#[tokio::test]
async fn a_channel_plugin_asks_the_person(#[case] reply: Option<&'static str>, #[case] status: RunStatus) {
    let (slack, asked) = Plugin::new("slack", reply);
    let agent = with_oncall("#ops").channel(slack).build().unwrap();
    let r = agent.run(json!({ "order": "A-1" })).await.unwrap();
    assert_eq!(r.status, status, "{r:?}");
    match reply {
        Some(a) => assert_eq!(r.output.unwrap()["decision"], a),
        None => assert_eq!(r.pending[0].to, "oncall"),
    }
    let asked = asked.lock().unwrap();
    assert_eq!(
        *asked,
        [("oncall".to_string(), json!({"channel": "#ops", "token": "xoxb-1"}), "Refund order A-1?".to_string())]
    );
}

/// A channel kind nobody registered is missing, unless something else answers that
/// person.
#[rstest]
#[case::nothing_else_answers("none", Some(vec!["oncall (slack)"]))]
#[case::answered_in_code("code", None)]
#[case::answered_by_mocks("mocks", None)]
#[case::check_skipped("skip", None)]
#[tokio::test]
async fn a_missing_channel_plugin(#[case] otherwise: &str, #[case] missing: Option<Vec<&str>>) {
    let b = with_oncall("#ops");
    let b = match otherwise {
        "code" => b.ask("oncall", answering("Approve")),
        "mocks" => b.answer_all(Arc::new(MockHost::new(Arc::new(Mocks::parse("answers: {}").unwrap())))),
        "skip" => b.skip_registration_check(),
        _ => b,
    };
    match (b.build(), missing) {
        (Err(AgentError::Registration(e)), Some(want)) => {
            assert_eq!(e.missing_channels, want);
            assert!(e.to_string().contains("missing channels: oncall (slack)"), "{e}");
        }
        (Ok(agent), None) => {
            // Without its channel, the ask is answered in code or the run pauses.
            let r = agent.run(json!({ "order": "A-1" })).await.unwrap();
            assert!(matches!(r.status, RunStatus::Completed | RunStatus::Paused), "{r:?}");
        }
        (got, want) => panic!("got {:?}, want missing {want:?}", got.err()),
    }
}

/// The plugin checks each person's config when the agent is built.
#[tokio::test]
async fn a_channel_plugin_rejects_a_bad_config() {
    let (slack, _) = Plugin::new("slack", None);
    let Err(AgentError::Config(e)) = with_oncall("ops").channel(slack).build() else {
        panic!("expected a config error")
    };
    assert!(e.contains("humans.oncall.slack: `ops` must start with #"), "{e}");
}

/// Without the registration check, a config the channel would reject does not fail
/// the build (a binding probes the file before its plugins are registered).
#[tokio::test]
async fn skipping_the_registration_check_skips_config_checks() {
    let (slack, asked) = Plugin::new("slack", Some("Approve"));
    let agent = with_oncall("ops").channel(slack).skip_registration_check().build().unwrap();
    let r = agent.run(json!({ "order": "A-1" })).await.unwrap();
    assert_eq!(r.output.unwrap()["decision"], "Approve");
    assert_eq!(asked.lock().unwrap().len(), 1);
}

/// Registering an `http` channel replaces the built-in one.
#[tokio::test]
async fn a_plugin_can_replace_http() {
    let (seen, url) = admin(vec![Reply::Answer("Approve")]).await;
    let (http, asked) = Plugin::new("http", Some("Reject"));
    let agent = builder("ask:admin", "", &url).channel(http).build().unwrap();
    let r = agent.run(json!({ "order": "A-1" })).await.unwrap();
    assert_eq!(r.output.unwrap()["decision"], "Reject");
    assert_eq!(asked.lock().unwrap()[0].0, "admin");
    assert!(seen.lock().unwrap().seen.is_empty());
}
