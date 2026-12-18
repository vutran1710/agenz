//! End-to-end tests of the `agenz` binary.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use agenz::HumanReply;
use agenz::model::{AskId, AskRequest, Choice, RunId, SelectMode, StepId};
use agenz_cli::terminal::prompt;
use rstest::rstest;
use serde_json::{Value, json};

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_agenz"));
    c.env("NO_COLOR", "1").env_remove("AGENZ_LOG");
    c
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn conf(p: &str) -> PathBuf {
    let dir = root().join("conformance").join(p.split('/').next().unwrap());
    let prefix = p.split('/').nth(1).unwrap();
    std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|f| f.file_name().unwrap().to_str().unwrap().starts_with(prefix))
        .unwrap_or_else(|| panic!("no {p}"))
}

fn text(o: &Output) -> (String, String) {
    (String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
}

/// `agenz <args> <fixture>` exits with `code`, and stderr contains each of `stderr_has`.
#[rstest]
#[case::validate_valid_agent(&["validate"], "agents/05-", 0, &[])]
#[case::validate_invalid_agent(
    &["validate"],
    "invalid/unknown-step-call",
    1,
    // The diagnostic, with a caret excerpt.
    &["error[UnknownStep] steps.intake.next.then", "^"]
)]
#[case::run_lists_unmocked_tools(
    &["run", "-i", "order_id=A", "-i", "amount=1"],
    "agents/34-",
    1,
    &["missing tools: issue_refund"]
)]
fn exit_codes(#[case] args: &[&str], #[case] fixture: &str, #[case] code: i32, #[case] stderr_has: &[&str]) {
    let o = bin().args(args).arg(conf(fixture)).output().unwrap();
    let (_, err) = text(&o);
    assert_eq!(o.status.code(), Some(code), "{:?}", text(&o));
    for part in stderr_has {
        assert!(err.contains(part), "missing `{part}` in: {err}");
    }
}

/// `validate --json` reports `ok` and, when given, a diagnostic with `code`.
#[rstest]
#[case::valid_agent("agents/05-", true, None)]
#[case::unknown_step("invalid/unknown-step-call", false, Some("UnknownStep"))]
// The `http` channel's options are checked too, as creating the agent would.
#[case::http_unknown_option("invalid/parse-human-http-unknown", false, Some("Parse"))]
fn validate_json(#[case] fixture: &str, #[case] ok: bool, #[case] code: Option<&str>) {
    let j = bin().args(["validate", "--json"]).arg(conf(fixture)).output().unwrap();
    let v: Value = serde_json::from_slice(&j.stdout).unwrap();
    assert_eq!(v["ok"], ok, "{v}");
    if let Some(code) = code {
        assert!(v["diagnostics"].as_array().unwrap().iter().any(|d| d["code"] == code), "{v}");
    }
}

#[test]
fn test_command_runs_the_conformance_suite() {
    let o = bin().args(["test", "--jobs", "8"]).arg(root().join("conformance")).output().unwrap();
    let (_, err) = text(&o);
    assert_eq!(o.status.code(), Some(0), "{err}");
    assert!(err.contains("0 failed"), "{err}");
    let j = bin().args(["test", "--json", "--filter", "01-minimal"]).arg(root().join("conformance")).output().unwrap();
    let v: Value = serde_json::from_slice(&j.stdout).unwrap();
    assert!(v.as_array().unwrap().iter().all(|r| r["outcome"] == "passed"), "{v}");
}

#[test]
fn test_command_fails_on_a_failing_test() {
    let dir = tempfile::tempdir().unwrap();
    let agent = conf("agents/09-");
    let t = dir.path().join("x.agenz-test.yaml");
    std::fs::write(&t, format!("agent: {}\ninput: {{}}\nexpect: {{ status: completed }}\n", agent.display())).unwrap();
    let o = bin().arg("test").arg(&t).output().unwrap();
    assert_eq!(o.status.code(), Some(1), "{:?}", text(&o));
    assert!(text(&o).1.contains("FAIL"));
}

#[test]
fn graph_and_schema_print() {
    let o = bin().arg("graph").arg(conf("agents/15-")).output().unwrap();
    assert!(text(&o).0.starts_with("flowchart TD"));
    let o = bin().arg("schema").output().unwrap();
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(v["$schema"].as_str().unwrap().contains("json-schema.org"));
}

#[rstest]
#[case::python("py", "py", "class Output(BaseModel)")]
#[case::typescript("ts", "ts", "export interface Output")]
fn codegen_writes_python_and_typescript(#[case] lang: &str, #[case] ext: &str, #[case] needle: &str) {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join(format!("m.{ext}"));
    let o = bin().args(["codegen", "--lang", lang, "-o"]).arg(&out).arg(conf("agents/34-")).output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{:?}", text(&o));
    let code = std::fs::read_to_string(&out).unwrap();
    assert!(code.contains(needle), "{code}");
    assert!(code.contains("RefundChoice"), "{code}");
}

fn mocks_file(dir: &Path) -> PathBuf {
    let p = dir.join("mocks.yaml");
    std::fs::write(&p, "tools:\n  issue_refund: { amount: 40, refund_id: r-1 }\n").unwrap();
    p
}

#[test]
fn run_pauses_without_a_terminal_and_resumes_from_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let db = format!("sqlite://{}", dir.path().join("runs.db").display());
    let mocks = mocks_file(dir.path());
    let agent = conf("agents/34-");
    let o = bin()
        .args(["run", "--json", "-i", "order_id=A-17", "-i", "amount=40", "--checkpoints", &db, "--mocks"])
        .arg(&mocks)
        .arg(&agent)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let (out, err) = text(&o);
    assert_eq!(o.status.code(), Some(0), "{err}");
    let r: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(r["status"], "paused", "{r}");
    assert_eq!(r["pending"][0]["key"], "review.on.ask");
    let run_id = r["run_id"].as_str().unwrap().to_string();

    let o = bin()
        .args(["resume", &run_id, "--json", "--checkpoints", &db, "--answer", "review.on.ask=\"Approve\"", "--mocks"])
        .arg(&mocks)
        .arg("--agent")
        .arg(&agent)
        .output()
        .unwrap();
    let (out, err) = text(&o);
    assert_eq!(o.status.code(), Some(0), "{err}");
    let r: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["output"], json!({"status": "refunded", "refunded": 40}));
}

#[test]
fn run_with_mocked_answers_completes() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("mocks.yaml");
    std::fs::write(&p, "tools:\n  issue_refund: { amount: 15, refund_id: r-2 }\nanswers:\n  review.on.ask: { Partial: { amount: 15 } }\n").unwrap();
    let o = bin()
        .args(["run", "-q", "--input-json", r#"{"order_id": "A-1", "amount": 40}"#, "--mocks"])
        .arg(&p)
        .arg(conf("agents/34-"))
        .output()
        .unwrap();
    let (out, err) = text(&o);
    assert_eq!(o.status.code(), Some(0), "{err}");
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v, json!({"status": "refunded", "refunded": 15}));
}

fn req(choices: Vec<Choice>, select: SelectMode, custom: bool) -> AskRequest {
    AskRequest {
        ask_id: AskId::new("s.on.ask"),
        key: "s.on.ask".into(),
        run_id: RunId::new(),
        step: StepId::new("s"),
        branch: None,
        to: "caller".into(),
        question: "Pick?".into(),
        choices,
        select,
        min: 0,
        max: None,
        custom,
        answer_schema: json!({}),
        deadline_ms: None,
    }
}

fn choice(v: &str, form: Option<Value>) -> Choice {
    Choice { value: json!(v), label: v.into(), description: None, form }
}

/// Approve, or Partial with a form asking for an amount.
fn approve_or_partial() -> AskRequest {
    req(
        vec![
            choice("Approve", None),
            choice("Partial", Some(json!({"properties": {"amount": {"type": "number"}}, "required": ["amount"]}))),
        ],
        SelectMode::One,
        false,
    )
}

/// Any of a, b, c, plus free text.
fn many_with_custom() -> AskRequest {
    req(vec![choice("a", None), choice("b", None), choice("c", None)], SelectMode::Many, true)
}

/// One choice, or free text.
fn one_with_custom() -> AskRequest {
    req(vec![choice("a", None)], SelectMode::One, true)
}

#[rstest]
#[case::pick_then_fill_the_form(approve_or_partial(), "2\n15\n", HumanReply::Answer(json!({"Partial": {"amount": 15}})))]
#[case::re_asks_on_a_bad_pick(approve_or_partial(), "9\n1\n", HumanReply::Answer(json!("Approve")))]
#[case::empty_line_defers(approve_or_partial(), "\n", HumanReply::Defer)]
#[case::many_picks_and_custom_text(
    many_with_custom(),
    "1, 3, other\n",
    HumanReply::Answer(json!({"picked": ["a", "c"], "custom": "other"}))
)]
#[case::custom_text_instead_of_a_pick(
    one_with_custom(),
    "something else\n",
    HumanReply::Answer(json!({"custom": "something else"}))
)]
fn terminal_prompts(#[case] request: AskRequest, #[case] typed: &str, #[case] expected: HumanReply) {
    let mut sink = Vec::new();
    let a = prompt(&request, &mut Cursor::new(typed), &mut sink).unwrap();
    assert_eq!(a, expected);
}

/// The prompt names the person asked, unless it is whoever runs the command.
#[rstest]
#[case::the_caller("caller", "? Pick?\n")]
#[case::someone_else("admin", "? Pick?  (for admin)\n")]
fn terminal_names_who_is_asked(#[case] to: &str, #[case] first_line: &str) {
    let mut request = one_with_custom();
    request.to = to.into();
    let mut sink = Vec::new();
    prompt(&request, &mut Cursor::new("\n"), &mut sink).unwrap();
    let shown = String::from_utf8(sink).unwrap();
    assert!(shown.starts_with(&format!("\n{first_line}")), "{shown}");
}
