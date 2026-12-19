//! `ask` and `say` as tools of a prompt step: `tools: [ask.customer]` gives the model
//! `ask_customer({question, choices?, pick?, allow_other?})`, `tools: [ask]` gives it
//! `ask({who, question, ...})`. An ask call pauses the step like a confirmation, under
//! `<step>.ask.<n>`, and the answer is the call's result. `say.<person>` / `say` give
//! `say_<person>({message, metadata?})` / `say({who, message, metadata?})`: the person
//! is told, the result is `delivered`, and the run does not pause.

use std::sync::{Arc, Mutex};

use agenz::model::{ChatRequest, Event, Part, Pick};
use agenz::testing::{MockHost, Mocks};
use agenz::{AgentBuilder, AgentError, RunResult, RunStatus};
use agenz_testkit::{Reply, ScriptedLlm};
use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::post;
use futures::StreamExt;
use rstest::rstest;
use serde_json::{Map, Value, json};

/// `TOOLS` is the prompt step's `tools:`.
const DESK: &str = r#"
name: desk
gateways:
  local: { type: openai, url: "http://localhost:9/v1" }
models:
  main: { use: m1, via: local }
ask:
  customer: pause
  bill_leader: pause
  lead:
    http: { url: $env.LEAD_URL, retry: { attempts: 1, backoff: fixed } }
steps:
  clarify:
    prompt: "Find out what went wrong: {{ $input }}"
    tools: TOOLS
  done:
    return: { got: $input }
"#;

fn source(tools: &str) -> String {
    DESK.replace("TOOLS", tools)
}

fn builder(tools: &str, llm: &Arc<ScriptedLlm>) -> AgentBuilder {
    AgentBuilder::from_source(source(tools), None)
        .env_map([("LEAD_URL".to_string(), "http://127.0.0.1:9/say".to_string())])
        .adapter("local", llm.clone())
}

fn answers(v: Value) -> Map<String, Value> {
    v.as_object().unwrap().clone()
}

/// The tool result the model was given in request `i`.
fn tool_result(reqs: &[ChatRequest], i: usize) -> Value {
    reqs[i]
        .messages
        .iter()
        .flat_map(|m| &m.parts)
        .find_map(|p| match p {
            Part::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .expect("a tool result")
}

/// An ask call pends with the model's question and options; the answer is the call's
/// result, and the model's final reply is the step's result.
#[rstest]
#[case::pick_one(
    json!({"question": "What went wrong?", "choices": ["damaged", "never arrived"]}),
    &["damaged", "never arrived"], Pick::One, false,
    json!("damaged"), json!("damaged"))]
#[case::pick_many_with_own_words(
    json!({"question": "What went wrong?", "choices": ["damaged", "never arrived"], "pick": "many", "allow_other": true}),
    &["damaged", "never arrived"], Pick::Many, true,
    json!({"picked": ["damaged"], "other": "box crushed"}), json!({"picked": ["damaged"], "other": "box crushed"}))]
#[case::free_text(
    json!({"question": "What went wrong?"}),
    &[], Pick::One, false,
    json!("it came broken"), json!("it came broken"))]
#[tokio::test]
async fn an_ask_call_pauses_and_its_answer_is_the_result(
    #[case] args: Value,
    #[case] choices: &[&str],
    #[case] pick: Pick,
    #[case] allow_other: bool,
    #[case] answer: Value,
    #[case] result: Value,
) {
    let llm = ScriptedLlm::new([
        Reply::ToolCalls(vec![("ask_customer".into(), args)]),
        Reply::text("Parcel arrived damaged."),
    ]);
    let agent = builder("[ask.customer]", &llm).build().unwrap();
    let r = agent.run("my order").await.unwrap();
    assert_eq!(r.status, RunStatus::Paused, "{r:?}");
    let req = &r.pending[0];
    assert_eq!(
        (req.key.as_str(), req.to.as_str(), req.question.as_str()),
        ("clarify.ask.1", "customer", "What went wrong?")
    );
    let offered: Vec<&str> = req.choices.iter().map(|c| c.value.as_str().unwrap()).collect();
    assert_eq!(offered, choices);
    assert_eq!((req.pick, req.allow_other), (pick, allow_other));

    let r = agent.resume(r.run_id, answers(json!({"clarify.ask.1": answer}))).await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(r.output, Some(json!({"got": "Parcel arrived damaged."})));
    assert_eq!(tool_result(&llm.requests.lock().unwrap(), 1), result);
}

/// An answer the call did not offer is refused, as an `ask:` step's would be.
#[rstest]
#[case::not_a_choice(json!({"question": "Which?", "choices": ["a", "b"]}), json!("c"))]
#[case::own_words_not_allowed(json!({"question": "Which?", "choices": ["a", "b"]}), json!({"other": "c"}))]
#[case::free_text_is_text(json!({"question": "Which?"}), json!(3))]
#[tokio::test]
async fn an_answer_outside_the_offer_is_refused(#[case] args: Value, #[case] answer: Value) {
    let llm = ScriptedLlm::new([Reply::ToolCalls(vec![("ask_customer".into(), args)])]);
    let agent = builder("[ask.customer]", &llm).build().unwrap();
    let r = agent.run("x").await.unwrap();
    let e = agent.resume(r.run_id, answers(json!({"clarify.ask.1": answer}))).await.unwrap_err();
    assert!(matches!(e, AgentError::Engine(agenz::EngineError::InvalidAnswer { .. })), "{e:?}");
}

/// `tools: [ask]`: the model names who is asked, among the declared people.
#[tokio::test]
async fn the_model_picks_who_is_asked() {
    let llm = ScriptedLlm::new([Reply::ToolCalls(vec![(
        "ask".into(),
        json!({"who": "bill_leader", "question": "Refund 40?", "choices": ["yes", "no"]}),
    )])]);
    let r = builder("[ask]", &llm).build().unwrap().run("x").await.unwrap();
    assert_eq!(r.status, RunStatus::Paused, "{r:?}");
    assert_eq!((r.pending[0].to.as_str(), r.pending[0].key.as_str()), ("bill_leader", "clarify.ask.1"));
    let spec = &llm.requests.lock().unwrap()[0].tools[0];
    assert_eq!(spec.name, "ask");
    assert_eq!(spec.input_schema["properties"]["who"]["enum"], json!(["customer", "bill_leader", "lead"]));
}

/// A call the tool cannot take goes back to the model as an error, and the run goes on.
#[rstest]
#[case::no_question("ask_customer", json!({"choices": ["a"]}))]
#[case::unknown_person("ask", json!({"who": "ghost", "question": "Hi?"}))]
#[case::bad_pick("ask_customer", json!({"question": "Hi?", "choices": ["a"], "pick": "some"}))]
#[tokio::test]
async fn a_bad_call_is_an_error_result(#[case] name: &str, #[case] args: Value) {
    let llm = ScriptedLlm::new([Reply::ToolCalls(vec![(name.into(), args)]), Reply::text("sorry")]);
    let r = builder("[ask.customer, ask]", &llm).build().unwrap().run("x").await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert!(tool_result(&llm.requests.lock().unwrap(), 1)["error"].is_string());
}

/// `ask.<person>` and `say.<person>` name a declared person.
#[rstest]
#[case::ask("[ask.ghost]")]
#[case::say("[say.ghost]")]
fn an_unknown_person_fails_to_load(#[case] tools: &str) {
    let e = AgentBuilder::from_source(source(tools), None).env_map(std::iter::empty()).build().err().unwrap();
    let s = e.to_string();
    assert!(s.contains("UnknownPerson") && s.contains("steps.clarify.tools[0]"), "{s}");
}

/// In a mocked run, `mock.people` answers the call by its key.
#[tokio::test]
async fn mocked_people_answer_by_key() {
    let llm = ScriptedLlm::new([
        Reply::ToolCalls(vec![("ask_customer".into(), json!({"question": "What went wrong?"}))]),
        Reply::text("Broken."),
    ]);
    let mocks = Arc::new(Mocks::parse("people: { clarify.ask.1: it came broken }").unwrap());
    let host = Arc::new(MockHost::new(mocks));
    let r: RunResult =
        builder("[ask.customer]", &llm).host(host.clone()).answer_all(host).build().unwrap().run("x").await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(tool_result(&llm.requests.lock().unwrap(), 1), json!("it came broken"));
}

type Seen = Arc<Mutex<Vec<Value>>>;

async fn receive(State(seen): State<Seen>, Json(body): Json<Value>) -> StatusCode {
    seen.lock().unwrap().push(body);
    StatusCode::OK
}

/// A say call tells the person, with its metadata, and the run goes on.
#[rstest]
#[case::customer("say_customer", json!({"message": "On it.", "metadata": {"ticket": 7}}), "customer")]
#[case::model_picks("say", json!({"who": "lead", "message": "On it.", "metadata": {"ticket": 7}}), "lead")]
#[tokio::test]
async fn a_say_call_tells_and_goes_on(#[case] name: &str, #[case] args: Value, #[case] to: &str) {
    let seen = Seen::default();
    let app = Router::new().route("/say", post(receive)).with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/say", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let llm = ScriptedLlm::new([Reply::ToolCalls(vec![(name.into(), args)]), Reply::text("Told them.")]);
    let agent = AgentBuilder::from_source(source("[say.customer, say]"), None)
        .env_map([("LEAD_URL".to_string(), url)])
        .adapter("local", llm.clone())
        .build()
        .unwrap();
    let mut s = agent.stream("x");
    let mut said = vec![];
    while let Some(e) = s.next().await {
        if let Event::Said { to, message, metadata, .. } = e.event {
            said.push((to, message, metadata));
        }
    }
    let r = s.result().await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{r:?}");
    assert_eq!(said, [(to.to_string(), "On it.".to_string(), Some(json!({"ticket": 7})))]);
    assert_eq!(tool_result(&llm.requests.lock().unwrap(), 1), json!("delivered"));
    if to == "lead" {
        let body = seen.lock().unwrap()[0].clone();
        assert_eq!((body["message"].clone(), body["metadata"].clone()), (json!("On it."), json!({"ticket": 7})));
    }
}
