//! `say:` tells a declared person something and does not wait (spec "Telling people").
//! The message is a `said` event in the run's stream, then goes out on the person's
//! channel: an `http` POST, a channel plugin's `say`, the terminal; for `pause`, `{}`
//! and the implicit `user` the event is the delivery. The step passes on what it
//! received, and its result is the message.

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
use serde_json::{Value, json};

/// `PERSON` is replaced by who is told; `NEXT` by what follows the `say` step.
const DESK: &str = r##"
name: desk
ask:
  lead:
    http: { url: $env.LEAD_URL, retry: { attempts: 1, backoff: fixed } }
  customer: pause
  frontdesk: {}
  oncall:
    slack: { channel: "#ops" }
steps:
  tell:
    say: PERSON
    message: "Order {{ $input }} is refunded."
NEXT
"##;

fn source(person: &str, next: &str) -> String {
    DESK.replace("PERSON", person).replace("NEXT\n", next)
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
    said: Mutex<Vec<(String, String)>>,
}

#[async_trait]
impl HumanChannel for Slack {
    fn kind(&self) -> &str {
        "slack"
    }
    async fn ask(&self, _: &PersonDecl, _: &AskRequest, _: &Cx) -> Result<HumanReply, HostError> {
        Ok(HumanReply::Defer)
    }
    async fn say(&self, person: &PersonDecl, request: &SayRequest, _: &Cx) -> Result<(), HostError> {
        self.said.lock().unwrap().push((person.name.clone(), request.message.clone()));
        Ok(())
    }
}

fn builder(src: &str, url: &str, slack: Arc<Slack>) -> AgentBuilder {
    AgentBuilder::from_source(src.to_string(), None)
        .env_map([("LEAD_URL".to_string(), url.to_string())])
        .person("frontdesk", |_, _| futures::future::ready(Ok(HumanReply::Answer(json!("ok")))))
        .channel(slack)
}

/// The `said` events of a run, and its result.
async fn said(b: AgentBuilder) -> (Vec<(String, String)>, agenz::RunResult) {
    let agent = b.build().unwrap();
    let mut s = agent.stream("A-1");
    let mut out = vec![];
    while let Some(e) = s.next().await {
        if let Event::Said { to, message, .. } = e.event {
            out.push((to, message));
        }
    }
    (out, s.result().await.unwrap())
}

/// Every kind of person is told without waiting; the run ends on the `say` step, so its
/// output is the message.
#[rstest]
#[case::paused_person("customer")]
#[case::app_person("frontdesk")]
#[case::http_person("lead")]
#[case::plugin("oncall")]
#[tokio::test]
async fn a_say_step_tells_and_goes_on(#[case] person: &str) {
    let (_, url) = lead(200).await;
    let (events, r) = said(builder(&source(person, ""), &url, Arc::default())).await;
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(r.output, Some(json!("Order A-1 is refunded.")));
    assert_eq!(events, [(person.to_string(), "Order A-1 is refunded.".to_string())]);
}

/// The step after a `say` receives what the `say` step received.
#[tokio::test]
async fn a_say_step_passes_its_input_on() {
    let (_, url) = lead(200).await;
    let src = source("customer", "  done:\n    return: { got: $input, said: $tell }\n");
    let (_, r) = said(builder(&src, &url, Arc::default())).await;
    assert_eq!(r.output, Some(json!({"got": "A-1", "said": "Order A-1 is refunded."})), "{r:?}");
}

/// `http`: one POST of the message; a status that is not 2xx fails the step, and the
/// run shows no `said` event for a message that was not delivered.
#[rstest]
#[case::delivered(200, RunStatus::Completed, 1)]
#[case::refused(404, RunStatus::Failed, 0)]
#[tokio::test]
async fn http_people_get_a_post(#[case] status: u16, #[case] expect: RunStatus, #[case] events: usize) {
    let (seen, url) = lead(status).await;
    let (said_events, r) = said(builder(&source("lead", ""), &url, Arc::default())).await;
    assert_eq!(r.status, expect, "{r:?}");
    assert_eq!(said_events.len(), events, "{said_events:?}");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let b = &seen[0];
    assert_eq!((b["type"].as_str(), b["to"].as_str(), b["step"].as_str()), (Some("say"), Some("lead"), Some("tell")));
    assert_eq!(b["message"], "Order A-1 is refunded.");
    assert_eq!(b["run_id"], json!(r.run_id));
}

/// A channel plugin's `say` gets the person and the message.
#[tokio::test]
async fn a_channel_plugin_says_it() {
    let slack = Arc::new(Slack::default());
    let (_, url) = lead(200).await;
    let (_, r) = said(builder(&source("oncall", ""), &url, slack.clone())).await;
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(*slack.said.lock().unwrap(), [("oncall".to_string(), "Order A-1 is refunded.".to_string())]);
}

/// Mocked runs never reach a channel.
#[tokio::test]
async fn mocked_runs_reach_no_channel() {
    let (seen, url) = lead(200).await;
    let b = builder(&source("lead", ""), &url, Arc::default())
        .answer_all(Arc::new(agenz::testing::MockHost::new(Arc::new(agenz::testing::Mocks::parse("{}").unwrap()))));
    let (events, r) = said(b).await;
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(events.len(), 1);
    assert!(seen.lock().unwrap().is_empty());
}

/// Without an `ask:` block, `user` can be told.
#[tokio::test]
async fn the_implicit_user_is_told() {
    let src = "name: t\nsteps:\n  hi:\n    say: user\n    message: \"Hello {{ $input }}\"\n";
    let (events, r) = said(AgentBuilder::from_source(src.to_string(), None)).await;
    assert_eq!(r.output, Some(json!("Hello A-1")), "{r:?}");
    assert_eq!(events, [("user".to_string(), "Hello A-1".to_string())]);
}
