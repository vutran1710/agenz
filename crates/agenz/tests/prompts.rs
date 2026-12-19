//! The prompts folder (spec "Prompts"): a step's prompt can live in `<folder>/<step>.md`,
//! its system prompt in `<step>.system.md`, every step's in `_system.md`, and shared text
//! in `partials/`. The folder is `prompts:` (default `./prompts` when it exists),
//! relative to the agent file, and the text reaches the model as written.

use std::path::Path;
use std::sync::{Arc, Mutex};

use agenz::model::{ChatResponse, Finish, Message, Role};
use agenz::{AgentBuilder, AgentError, RunStatus};
use rstest::rstest;
use serde_json::json;

/// `PROMPTS` is the `prompts:` line; `GREET` the body of the `greet` step.
const AGENT: &str = r#"
name: greeter
gateways:
  local: { type: custom }
models:
  echo: { use: echo-1, via: local }
PROMPTS
steps:
  greet:GREET
"#;

fn write(root: &Path, rel: &str, text: &str) {
    let path = root.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The (role, text) messages the model received.
type Seen = Arc<Mutex<Vec<(Role, String)>>>;

fn build(file: &Path, seen: &Seen) -> Result<agenz::Agent, AgentError> {
    let seen = seen.clone();
    AgentBuilder::from_file(file)
        .env_map(std::iter::empty())
        .llm("local", move |req, _cx| {
            let seen = seen.clone();
            async move {
                // The rating instruction the engine adds is checked elsewhere.
                let rate = format!("\n\n{}", agenz::model::ready::RATE_TEXT);
                *seen.lock().unwrap() = req
                    .messages
                    .iter()
                    .map(|m| (m.role, m.joined_text()))
                    .map(|(r, t)| (r, t.strip_suffix(&rate).unwrap_or(&t).to_string()))
                    .filter(|(r, t)| !(*r == Role::System && t == agenz::model::ready::RATE_TEXT))
                    .collect();
                Ok(ChatResponse { message: Message::assistant("hi"), usage: None, finish: Finish::Stop, model: None })
            }
        })
        .build()
}

fn source(prompts: &str, greet: &str) -> String {
    let greet = if greet.is_empty() { " {}".to_string() } else { format!("\n{greet}") };
    AGENT.replace("PROMPTS", prompts).replace("GREET", &greet)
}

#[rstest]
#[case::prompt_file("prompts: ./prompts", "", &[("prompts/greet.md", "Greet {{ $input }}.")], &[(Role::User, "Greet Ada.")])]
#[case::the_default_folder("", "", &[("prompts/greet.md", "Greet {{ $input }}.")], &[(Role::User, "Greet Ada.")])]
#[case::prompt_and_system_files(
    "prompts: ./prompts",
    "",
    &[("prompts/greet.md", "Greet {{ $input }}."), ("prompts/greet.system.md", "Be brief.")],
    &[(Role::System, "Be brief."), (Role::User, "Greet Ada.")]
)]
#[case::a_system_prompt_for_every_step(
    "",
    "",
    &[("prompts/greet.md", "Greet {{ $input }}."), ("prompts/_system.md", "You are polite.")],
    &[(Role::System, "You are polite."), (Role::User, "Greet Ada.")]
)]
#[case::inline_prompt_with_system_file(
    "",
    "    prompt: \"Wave at {{ $input }}.\"",
    &[("prompts/greet.system.md", "Be brief.")],
    &[(Role::System, "Be brief."), (Role::User, "Wave at Ada.")]
)]
#[case::a_partial(
    "",
    "",
    &[("prompts/greet.md", "Greet {{ $input }}. {% include \"partials/tone.md\" %}"), ("prompts/partials/tone.md", "Warmly.")],
    &[(Role::User, "Greet Ada. Warmly.")]
)]
#[case::nested_folder("prompts: ./text/en", "", &[("text/en/greet.md", "Greet {{ $input }}.")], &[(Role::User, "Greet Ada.")])]
#[case::no_folder("", "    prompt: \"Greet {{ $input }}.\"", &[], &[(Role::User, "Greet Ada.")])]
#[tokio::test]
async fn the_model_gets_the_file_text(
    #[case] prompts: &str,
    #[case] greet: &str,
    #[case] files: &[(&str, &str)],
    #[case] want: &[(Role, &str)],
) {
    let dir = tempfile::tempdir().unwrap();
    // The agent lives in a subfolder: `prompts:` is relative to it, not to the
    // working directory.
    write(dir.path(), "agents/greeter.agent.yaml", &source(prompts, greet));
    for (rel, text) in files {
        write(&dir.path().join("agents"), rel, text);
    }
    let seen = Seen::default();
    let agent = build(&dir.path().join("agents/greeter.agent.yaml"), &seen).unwrap();
    let r = agent.run("Ada").await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{:?}", r.error);
    assert_eq!(r.output, Some(json!("hi")));
    let got = seen.lock().unwrap().clone();
    let want: Vec<(Role, String)> = want.iter().map(|(r, t)| (*r, t.to_string())).collect();
    assert_eq!(got, want);
}

#[rstest]
#[case::inline_and_file("    prompt: \"Hi\"", &[("prompts/greet.md", "Hi")], "PromptsBoth")]
#[case::no_prompt_anywhere("", &[("prompts/other.md", "Hi")], "greet")]
#[tokio::test]
async fn the_agent_does_not_load(#[case] greet: &str, #[case] files: &[(&str, &str)], #[case] needle: &str) {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "greeter.agent.yaml", &source("", greet));
    for (rel, text) in files {
        write(dir.path(), rel, text);
    }
    let Err(AgentError::Load(e)) = build(&dir.path().join("greeter.agent.yaml"), &Seen::default()) else {
        panic!("expected a load error");
    };
    let all =
        e.diagnostics.iter().map(|d| format!("{} {} {}", d.code, d.path, d.message)).collect::<Vec<_>>().join("\n");
    assert!(all.contains(needle), "{all}");
}
