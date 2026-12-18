//! `prompts: <dir>`: an `llm` step's prompt can live in `<dir>/<step>.md` (and its system
//! prompt in `<dir>/<step>.system.md`) instead of the agent file. The directory is
//! relative to the agent file, and the text reaches the model as written.

use std::path::Path;
use std::sync::{Arc, Mutex};

use agenz::model::{ChatResponse, Finish, Message, Role};
use agenz::{AgentBuilder, AgentError, RunStatus};
use rstest::rstest;
use serde_json::json;

/// `PROMPTS` is the `prompts:` line; `INLINE` holds inline `prompt`/`system` lines.
const AGENT: &str = r#"
agenz: 1
name: greeter
inputs: { name: string }
outputs: { reply: string }
state: { reply: string }
gateways:
  local: { adapter: custom, handler: echo }
models:
  default: { gateway: local, model: echo-1 }
PROMPTS
entry: greet
steps:
  greet:
    type: llm
INLINE
    output: $reply
    next: done
  done:
    type: end
    output: { reply: $reply }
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
        .llm("echo", move |req, _cx| {
            let seen = seen.clone();
            async move {
                *seen.lock().unwrap() = req.messages.iter().map(|m| (m.role, m.joined_text())).collect();
                Ok(ChatResponse { message: Message::assistant("hi"), usage: None, finish: Finish::Stop, model: None })
            }
        })
        .build()
}

#[rstest]
#[case::prompt_file(
    "prompts: prompts", "", &[("prompts/greet.md", "Greet {{ $input.name }}.")],
    &[(Role::User, "Greet Ada.")]
)]
#[case::prompt_and_system_files(
    "prompts: prompts",
    "",
    &[("prompts/greet.md", "Greet {{ $input.name }}."), ("prompts/greet.system.md", "Be brief.")],
    &[(Role::System, "Be brief."), (Role::User, "Greet Ada.")]
)]
#[case::inline_prompt_with_system_file(
    "prompts: prompts",
    "    prompt: \"Wave at {{ $input.name }}.\"",
    &[("prompts/greet.system.md", "Be brief.")],
    &[(Role::System, "Be brief."), (Role::User, "Wave at Ada.")]
)]
#[case::nested_directory(
    "prompts: ./text/en",
    "",
    &[("text/en/greet.md", "Greet {{ $input.name }}.")],
    &[(Role::User, "Greet Ada.")]
)]
#[case::without_prompts_directory(
    "",
    "    prompt: \"Greet {{ $input.name }}.\"",
    &[],
    &[(Role::User, "Greet Ada.")]
)]
#[tokio::test]
async fn the_model_gets_the_file_text(
    #[case] prompts: &str,
    #[case] inline: &str,
    #[case] files: &[(&str, &str)],
    #[case] want: &[(Role, &str)],
) {
    let dir = tempfile::tempdir().unwrap();
    // The agent lives in a subdirectory: `prompts:` is relative to it, not to the
    // working directory.
    let src = AGENT.replace("PROMPTS", prompts).replace("INLINE\n", &format!("{inline}\n"));
    write(dir.path(), "agents/greeter.agenz.yaml", &src);
    for (rel, text) in files {
        write(&dir.path().join("agents"), rel, text);
    }
    let seen = Seen::default();
    let agent = build(&dir.path().join("agents/greeter.agenz.yaml"), &seen).unwrap();
    let r = agent.run(json!({"name": "Ada"})).await.unwrap();
    assert_eq!(r.status, RunStatus::Completed, "{:?}", r.error);
    assert_eq!(r.output.unwrap()["reply"], "hi");
    let got = seen.lock().unwrap().clone();
    let want: Vec<(Role, String)> = want.iter().map(|(r, t)| (*r, t.to_string())).collect();
    assert_eq!(got, want);
}

#[rstest]
#[case::inline_and_file(
    "    prompt: \"Hi\"",
    &[("prompts/greet.md", "Hi")],
    "PromptConflict"
)]
#[case::missing_directory("", &[], "cannot read the prompts directory")]
#[case::no_prompt_anywhere("", &[("prompts/other.md", "Hi")], "needs `prompt` (inline, or in `prompts/greet.md`)")]
#[tokio::test]
async fn the_agent_does_not_load(#[case] inline: &str, #[case] files: &[(&str, &str)], #[case] needle: &str) {
    let dir = tempfile::tempdir().unwrap();
    let src = AGENT.replace("PROMPTS", "prompts: prompts").replace("INLINE\n", &format!("{inline}\n"));
    write(dir.path(), "greeter.agenz.yaml", &src);
    for (rel, text) in files {
        write(dir.path(), rel, text);
    }
    let Err(AgentError::Load(e)) = build(&dir.path().join("greeter.agenz.yaml"), &Seen::default()) else {
        panic!("expected a load error");
    };
    let all = e.diagnostics.iter().map(|d| format!("{} {}", d.code, d.message)).collect::<Vec<_>>().join("\n");
    assert!(all.contains(needle), "{all}");
}
