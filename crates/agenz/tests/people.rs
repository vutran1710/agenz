//! Who answers an ask (spec "Who answers"): a handler the app registers for that person
//! first; else the person's channel (`http`, or a plugin the app registers); else the
//! run pauses until `resume` brings the answer. A person declared `{}` needs a handler.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz::model::{AskRequest, HostError, PersonDecl};
use agenz::ports::{Registry, StateView, async_trait};
use agenz::testing::{MockHost, Mocks};
use agenz::{AgentBuilder, AgentError, Cx, Host, HumanChannel, HumanReply, RunStatus};
use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use rstest::rstest;
use serde_json::{Map, Value, json};

/// `PERSON` is replaced by the person asked; `DEFAULT` by extra ask fields.
const DESK: &str = r#"
name: desk
types:
  Decision: one of [approve, reject]
ask:
  admin:
    http:
      url: $env.ADMIN_URL
      headers: { Authorization: "Bearer {{ $env.ADMIN_TOKEN }}" }
      timeout: 300ms
      retry: { attempts: 1, backoff: fixed }
  moderator: pause
  frontdesk: {}
  terminal: cli
steps:
  decide:
    ask: PERSON
    question: "Refund order {{ $input }}?"
    choices: Decision
DEFAULT
  done:
    return: $decide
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

fn source(person: &str, default: &str) -> String {
    let default = if default.is_empty() { String::new() } else { format!("    {default}\n") };
    DESK.replace("PERSON", person).replace("DEFAULT\n", &default)
}

fn builder(person: &str, default: &str, url: &str) -> AgentBuilder {
    AgentBuilder::from_source(source(person, default), None)
        .env_map([("ADMIN_URL".to_string(), url.to_string()), ("ADMIN_TOKEN".to_string(), "s3cret".to_string())])
        // `frontdesk: {}` needs a handler in every test that does not ask it.
        .person("frontdesk", answering("approve"))
}

/// `DESK` plus `oncall`, reached on Slack: `channel` is its Slack channel.
fn with_oncall(channel: &str) -> AgentBuilder {
    let src = source("oncall", "").replace(
        "  moderator: pause\n",
        &format!("  moderator: pause\n  oncall:\n    slack: {{ channel: '{channel}', token: $env.SLACK_TOKEN }}\n"),
    );
    AgentBuilder::from_source(src, None)
        .env_map([
            ("ADMIN_URL".to_string(), "http://unused.example/asks".to_string()),
            ("ADMIN_TOKEN".to_string(), "t".to_string()),
            ("SLACK_TOKEN".to_string(), "xoxb-1".to_string()),
        ])
        .person("frontdesk", answering("approve"))
}

fn answering(
    answer: &'static str,
) -> impl Fn(AskRequest, Cx) -> futures::future::Ready<Result<HumanReply, HostError>> + Send + Sync + 'static {
    move |_, _| futures::future::ready(Ok(HumanReply::Answer(json!(answer))))
}

fn answers(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

/// Without a handler or a channel that answers, the run pauses, and the pending ask
/// says who it is for.
#[rstest]
#[case::a_person_who_pauses("moderator")]
#[case::a_person_on_the_terminal_without_one("terminal")]
#[tokio::test]
async fn nobody_answers_so_the_run_pauses(#[case] person: &str) {
    let (seen, url) = admin(vec![Reply::Answer("approve")]).await;
    let agent = builder(person, "", &url).build().unwrap();
    let r = agent.run("A-1").await.unwrap();
    assert_eq!(r.status, RunStatus::Paused, "{r:?}");
    assert_eq!(r.pending[0].to, person);
    assert_eq!(r.pending[0].key, "decide");
    assert_eq!(r.pending[0].question, "Refund order A-1?");
    assert!(seen.lock().unwrap().seen.is_empty());
    let done = agent.resume(r.run_id, answers(json!({ "decide": "reject" }))).await.unwrap();
    assert_eq!(done.output, Some(json!("reject")));
}

/// A handler the app registers answers for that person, ahead of any channel.
#[rstest]
#[case::a_person_who_pauses("moderator")]
#[case::a_person_with_a_channel("admin")]
#[case::a_person_declared_for_the_app("frontdesk")]
#[tokio::test]
async fn a_registered_handler_answers(#[case] person: &str) {
    let (seen, url) = admin(vec![Reply::Answer("approve")]).await;
    let agent = builder(person, "", &url).person(person, answering("reject")).build().unwrap();
    let r = agent.run("A-1").await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(r.output, Some(json!("reject")));
    assert!(seen.lock().unwrap().seen.is_empty(), "the handler answered, not the channel");
}

/// Without an `ask:` block there is one person, `user`: a handler answers for them, the
/// CLI's terminal does, or the run pauses.
const PLAIN: &str = r#"
name: plain
types:
  Decision: one of [approve, reject]
steps:
  decide:
    ask: user
    question: "Refund order {{ $input }}?"
    choices: Decision
"#;

#[rstest]
#[case::nobody(false, false, RunStatus::Paused)]
#[case::a_handler(true, false, RunStatus::Completed)]
#[case::the_terminal(false, true, RunStatus::Completed)]
#[tokio::test]
async fn the_implicit_user(#[case] handler: bool, #[case] terminal: bool, #[case] status: RunStatus) {
    let mut b = AgentBuilder::from_source(PLAIN, None).env_map(std::iter::empty());
    if handler {
        b = b.person("user", answering("approve"));
    }
    if terminal {
        b = b.fallback_people(Arc::new(Terminal(Arc::default())));
    }
    let r = b.build().unwrap().run("A-1").await.unwrap();
    assert_eq!(r.status, status, "{r:?}");
    if status == RunStatus::Paused {
        assert_eq!(r.pending[0].to, "user");
    }
}

/// A handler for someone the agent does not have is most likely a typo. `user` exists
/// only when the agent has no `ask:` block.
#[rstest]
#[case::declared(DESK, "admin", &[])]
#[case::a_typo(DESK, "admn", &["admn"])]
#[case::the_user_beside_an_ask_block(DESK, "user", &["user"])]
#[case::the_implicit_user(PLAIN, "user", &[])]
#[tokio::test]
async fn handlers_for_unknown_people(#[case] src: &str, #[case] name: &str, #[case] unknown: &[&str]) {
    let src = src.replace("PERSON", "admin").replace("DEFAULT\n", "");
    let r = AgentBuilder::from_source(src, None)
        .env_map([("ADMIN_URL".to_string(), "http://x/".to_string()), ("ADMIN_TOKEN".to_string(), "t".to_string())])
        .person("frontdesk", answering("approve"))
        .person(name, answering("approve"))
        .build();
    match r {
        Ok(_) => assert!(unknown.is_empty()),
        Err(AgentError::Registration(e)) => {
            let mut want: Vec<&str> = unknown.to_vec();
            if src_has_no_frontdesk(&e.agent) {
                want.insert(0, "frontdesk");
            }
            assert_eq!(e.unknown_people, want, "{e}")
        }
        Err(e) => panic!("{e}"),
    }
}

/// `PLAIN` has no `frontdesk`, so its handler is unknown there too.
fn src_has_no_frontdesk(agent: &str) -> bool {
    agent == "plain"
}

/// A person declared `{}` is answered by the app: without a handler the agent does not
/// start.
#[tokio::test]
async fn a_person_declared_for_the_app_needs_a_handler() {
    let src = source("frontdesk", "");
    let Err(AgentError::Registration(e)) = AgentBuilder::from_source(src, None)
        .env_map([("ADMIN_URL".to_string(), "http://x/".to_string()), ("ADMIN_TOKEN".to_string(), "t".to_string())])
        .build()
    else {
        panic!("expected a registration error")
    };
    assert_eq!(e.missing_people, ["frontdesk"]);
    assert!(e.to_string().contains("people declared `{}` with no handler: frontdesk"), "{e}");
}

/// A person with an `http` channel: the question is POSTed and the step waits for the
/// answer, retrying failed deliveries; when nobody answers in time the ask times out.
#[rstest]
#[case::answered_at_once(vec![Reply::Answer("approve")], "", RunStatus::Completed, Some("approve"), 1)]
#[case::answered_after_a_retry(vec![Reply::Status(503), Reply::Answer("approve")], "", RunStatus::Completed, Some("approve"), 2)]
#[case::never_answered_uses_the_default(vec![Reply::Hang], "default: reject", RunStatus::Completed, Some("reject"), 2)]
#[case::never_answered_without_a_default(vec![Reply::Hang], "", RunStatus::Failed, None, 2)]
#[case::refused(vec![Reply::Status(403)], "default: reject", RunStatus::Failed, None, 1)]
#[tokio::test]
async fn a_person_reached_over_http(
    #[case] script: Vec<Reply>,
    #[case] default: &str,
    #[case] status: RunStatus,
    #[case] decision: Option<&str>,
    #[case] posts: usize,
) {
    let (seen, url) = admin(script).await;
    let agent = builder("admin", default, &url).build().unwrap();
    let r = agent.run("A-1").await.unwrap();
    assert_eq!(r.status, status, "{r:?}");
    assert_eq!(r.output, decision.map(|d| json!(d)));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.seen.len(), posts);
    let (body, headers) = &seen.seen[0];
    assert_eq!(body["to"], "admin");
    assert_eq!(body["question"], "Refund order A-1?");
    assert_eq!(body["key"], "decide");
    assert_eq!(headers["authorization"], "Bearer s3cret");
}

/// The test runner's mocked answers stand in for everyone, channels included.
#[tokio::test]
async fn mocked_answers_replace_every_channel() {
    let (seen, url) = admin(vec![Reply::Answer("approve")]).await;
    let mocks = Mocks::parse("people: { decide: reject }").unwrap();
    let agent = builder("admin", "", &url).answer_all(Arc::new(MockHost::new(Arc::new(mocks)))).build().unwrap();
    let r = agent.run("A-1").await.unwrap();
    assert_eq!(r.output, Some(json!("reject")));
    assert!(seen.lock().unwrap().seen.is_empty());
}

/// The CLI's terminal: answers the people no channel answers (`pause`, `cli`, `user`),
/// never a person with a channel or a handler.
struct Terminal(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl Host for Terminal {
    fn registry(&self) -> Registry {
        Registry::default()
    }
    async fn call_tool(&self, name: &str, _: Value, _: &Cx) -> Result<Value, HostError> {
        Err(HostError::NotRegistered { what: "tool".into(), name: name.into() })
    }
    async fn run_handler(&self, name: &str, _: Value, _: StateView, _: &Cx) -> Result<Value, HostError> {
        Err(HostError::NotRegistered { what: "handler".into(), name: name.into() })
    }
    async fn ask_person(&self, person: &PersonDecl, _: &AskRequest, _: &Cx) -> Result<HumanReply, HostError> {
        self.0.lock().unwrap().push(person.name.clone());
        Ok(HumanReply::Answer(json!("reject")))
    }
    async fn custom_llm(
        &self,
        g: &str,
        _: agenz::model::ChatRequest,
        _: &Cx,
    ) -> Result<agenz::model::ChatResponse, agenz::model::GatewayError> {
        Err(agenz::model::GatewayError::Config(g.into()))
    }
}

#[rstest]
#[case::a_person_who_pauses("moderator", true)]
#[case::a_person_on_the_terminal("terminal", true)]
#[case::a_person_with_a_channel("admin", false)]
#[tokio::test]
async fn the_terminal_answers_people_without_a_channel(#[case] person: &str, #[case] asked: bool) {
    let (_, url) = admin(vec![Reply::Answer("approve")]).await;
    let seen = Arc::new(Mutex::new(vec![]));
    let agent = builder(person, "", &url).fallback_people(Arc::new(Terminal(seen.clone()))).build().unwrap();
    let r = agent.run("A-1").await.unwrap();
    assert_eq!(r.output, Some(json!(if asked { "reject" } else { "approve" })), "{r:?}");
    assert_eq!(*seen.lock().unwrap(), if asked { vec![person.to_string()] } else { vec![] });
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
    fn check(&self, person: &PersonDecl) -> Result<(), String> {
        match person.channel.config.get("channel").and_then(Value::as_str) {
            // A bare message: the facade adds where the config is written.
            Some(c) if !c.starts_with('#') => Err(format!("`{c}` must start with #")),
            _ => Ok(()),
        }
    }
    async fn ask(&self, person: &PersonDecl, request: &AskRequest, _cx: &Cx) -> Result<HumanReply, HostError> {
        let config = person.channel.config.clone();
        self.asked.lock().unwrap().push((person.name.clone(), config, request.question.clone()));
        Ok(match self.reply {
            Some(a) => HumanReply::Answer(json!(a)),
            None => HumanReply::Defer,
        })
    }
}

/// `ask.oncall.slack: {...}`: the plugin registered for `slack` asks them, with the
/// config resolved.
#[rstest]
#[case::answers(Some("approve"), RunStatus::Completed)]
#[case::delivers_and_defers(None, RunStatus::Paused)]
#[tokio::test]
async fn a_channel_plugin_asks_the_person(#[case] reply: Option<&'static str>, #[case] status: RunStatus) {
    let (slack, asked) = Plugin::new("slack", reply);
    let agent = with_oncall("#ops").channel(slack).build().unwrap();
    let r = agent.run("A-1").await.unwrap();
    assert_eq!(r.status, status, "{r:?}");
    match reply {
        Some(a) => assert_eq!(r.output, Some(json!(a))),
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
        "code" => b.person("oncall", answering("approve")),
        "mocks" => b.answer_all(Arc::new(MockHost::new(Arc::new(Mocks::parse("people: {}").unwrap())))),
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
            let r = agent.run("A-1").await.unwrap();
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
    assert!(e.contains("ask.oncall.slack: `ops` must start with #"), "{e}");
}

/// Without the registration check, a config the channel would reject does not fail
/// the build (a binding probes the file before its plugins are registered).
#[tokio::test]
async fn skipping_the_registration_check_skips_config_checks() {
    let (slack, asked) = Plugin::new("slack", Some("approve"));
    let agent = with_oncall("ops").channel(slack).skip_registration_check().build().unwrap();
    let r = agent.run("A-1").await.unwrap();
    assert_eq!(r.output, Some(json!("approve")));
    assert_eq!(asked.lock().unwrap().len(), 1);
}

/// Registering an `http` channel replaces the built-in one.
#[tokio::test]
async fn a_plugin_can_replace_http() {
    let (seen, url) = admin(vec![Reply::Answer("approve")]).await;
    let (http, asked) = Plugin::new("http", Some("reject"));
    let agent = builder("admin", "", &url).channel(http).build().unwrap();
    let r = agent.run("A-1").await.unwrap();
    assert_eq!(r.output, Some(json!("reject")));
    assert_eq!(asked.lock().unwrap()[0].0, "admin");
    assert!(seen.lock().unwrap().seen.is_empty());
}
