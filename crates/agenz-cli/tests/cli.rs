//! End-to-end tests of the `agenz` binary.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use agenz::HumanReply;
use agenz::model::program::Pick;
use agenz::model::{AskId, AskKind, AskRequest, Choice, RunId, StepId};
use agenz_cli::terminal::prompt;
use rstest::rstest;
use serde_json::{Value, json};

/// The binary, with the default gateway's key set (keys are resolved at load).
fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_agenz"));
    c.env("NO_COLOR", "1").env("OPENROUTER_API_KEY", "test").env_remove("AGENZ_LOG");
    c
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The conformance file or folder whose name starts with `prefix`, e.g. `agents/27-`.
fn conf(p: &str) -> PathBuf {
    let (dir, prefix) = p.split_once('/').unwrap();
    std::fs::read_dir(root().join("conformance").join(dir))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|f| f.file_name().unwrap().to_str().unwrap().starts_with(prefix))
        .unwrap_or_else(|| panic!("no {p}"))
}

fn text(o: &Output) -> (String, String) {
    (String::from_utf8_lossy(&o.stdout).into_owned(), String::from_utf8_lossy(&o.stderr).into_owned())
}

fn write(dir: &Path, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, body).unwrap();
    p
}

/// `agenz <args> <fixture>` exits with `code`, and stderr contains each of `stderr_has`.
#[rstest]
#[case::validate_valid_agent(&["validate"], "agents/01-", 0, &["ok "])]
#[case::validate_a_folder_agent(&["validate", "--lenient-env"], "agents/47-", 0, &["ok "])]
// Only the missing variable is reported, not the steps using the tool it configures.
#[case::validate_reports_a_missing_variable_once(
    &["validate"],
    "agents/47-",
    1,
    &["environment variable `BILLING_TOKEN`", ": 1 errors"]
)]
#[case::validate_invalid_agent(
    &["validate"],
    "invalid/unknown-step-next",
    1,
    // The diagnostic, with a caret excerpt.
    &["error[UnknownStep] steps.draft.next", "^"]
)]
#[case::run_lists_unmocked_tools(&["run"], "agents/06-", 1, &["missing tools: find_order", "--mocks"])]
#[case::migrate_a_current_file(&["migrate"], "agents/27-", 0, &["already in the current format"])]
#[case::migrate_a_broken_file(&["migrate"], "invalid/unknown-step-next", 1, &["does not load"])]
fn exit_codes(#[case] args: &[&str], #[case] fixture: &str, #[case] code: i32, #[case] stderr_has: &[&str]) {
    let o = bin().args(args).arg(conf(fixture)).output().unwrap();
    let (_, err) = text(&o);
    assert_eq!(o.status.code(), Some(code), "{:?}", text(&o));
    for part in stderr_has {
        assert!(err.contains(part), "missing `{part}` in: {err}");
    }
}

const BAD_HTTP: &str = "name: bad-http\nmodel: anthropic/claude-haiku-5-5\nask:\n  admin:\n    http: { url: \"https://x.test/asks\", verify_ssl: maybe }\nsteps:\n  decide:\n    ask: { admin: ok? }\n    choices: yes/no\n";

/// `validate --json` reports `ok` and, when given, a diagnostic with `code` at `path`.
#[rstest]
#[case::valid_agent(Some("agents/01-"), None, true, None)]
#[case::unknown_step(Some("invalid/unknown-step-next"), None, false, Some(("UnknownStep", "steps.draft.next")))]
// A person's `http` channel options are checked too, as creating the agent would.
#[case::http_channel_option(None, Some(BAD_HTTP), false, Some(("Parse", "ask.admin.http")))]
fn validate_json(
    #[case] fixture: Option<&str>,
    #[case] src: Option<&str>,
    #[case] ok: bool,
    #[case] diag: Option<(&str, &str)>,
) {
    let dir = tempfile::tempdir().unwrap();
    let file = match (fixture, src) {
        (Some(f), _) => conf(f),
        (None, Some(s)) => write(dir.path(), "a.agent.yaml", s),
        _ => unreachable!(),
    };
    let j = bin().args(["validate", "--json"]).arg(file).output().unwrap();
    let v: Value = serde_json::from_slice(&j.stdout).unwrap();
    assert_eq!(v["ok"], ok, "{v}");
    if let Some((code, path)) = diag {
        let found = v["diagnostics"].as_array().unwrap().iter().any(|d| d["code"] == code && d["path"] == path);
        assert!(found, "{v}");
    }
}

#[test]
fn test_command_runs_the_conformance_suite() {
    let o = bin().args(["test", "--jobs", "8"]).arg(root().join("conformance")).output().unwrap();
    let (_, err) = text(&o);
    assert_eq!(o.status.code(), Some(0), "{err}");
    assert!(err.contains(" 0 failed"), "{err}");
    let j = bin().args(["test", "--json", "--filter", "01-smallest"]).arg(root().join("conformance")).output().unwrap();
    let v: Value = serde_json::from_slice(&j.stdout).unwrap();
    let reports = v.as_array().unwrap();
    assert!(!reports.is_empty() && reports.iter().all(|r| r["outcome"] == "passed"), "{v}");
}

#[test]
fn test_command_fails_on_a_failing_test() {
    let dir = tempfile::tempdir().unwrap();
    let body = format!(
        "agent: {}\nenv: {{ OPENROUTER_API_KEY: test }}\ninput: Ada\nmock:\n  steps:\n    greet: Hi\nexpect:\n  output: Bye\n",
        conf("agents/01-").display()
    );
    let t = write(dir.path(), "x.test.yaml", &body);
    let o = bin().arg("test").arg(&t).output().unwrap();
    assert_eq!(o.status.code(), Some(1), "{:?}", text(&o));
    assert!(text(&o).1.contains("FAIL"));
}

#[test]
fn graph_and_schema_print() {
    let o = bin().arg("graph").arg(conf("agents/14-")).output().unwrap();
    assert!(text(&o).0.starts_with("flowchart TD"), "{:?}", text(&o));
    let o = bin().arg("schema").output().unwrap();
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(v["$schema"].as_str().unwrap().contains("json-schema.org"));
}

/// A written `on_max` is drawn as a dotted edge with the step's limit; the default one
/// (to the end) is not drawn.
#[rstest]
#[case::written("agents/59-", "s_poll -. \"after 2 runs (tells user)\" .-> s_give_up", true)]
#[case::default_not_drawn("agents/56-", "after 5 runs", false)]
#[case::written_end("agents/63-", "s_join -. \"after 1 run (tells customer)\" .-> end_((end))", true)]
#[case::tool_rounds("agents/64-", "s_answer -. \"after 2 tool rounds (tells user)\" .-> s_write", true)]
#[case::tool_rounds_end("agents/65-", "s_answer -. \"after 1 tool round\" .-> end_((end))", true)]
#[case::tool_rounds_not_written("agents/66-", "tool round", false)]
fn graph_draws_on_max(#[case] agent: &str, #[case] line: &str, #[case] drawn: bool) {
    let o = bin().arg("graph").arg(conf(agent)).output().unwrap();
    let g = text(&o).0;
    assert_eq!(g.lines().any(|l| l.contains(line)), drawn, "`{line}` in:\n{g}");
}

/// A `split:` draws one parallel edge per branch, labelled with what the branch gets.
#[rstest]
#[case::billing("s_sort_asks ==>|\"split: $output.billing\"| s_billing")]
#[case::shipping("s_sort_asks ==>|\"split: $output.shipping\"| s_shipping")]
#[case::join("s_sort_asks -. \"joins at\" .-> s_reply")]
fn graph_draws_split(#[case] line: &str) {
    let o = bin().arg("graph").arg(conf("agents/67-")).output().unwrap();
    let g = text(&o).0;
    assert!(g.lines().any(|l| l.contains(line)), "`{line}` not in:\n{g}");
}

/// The generated module has the agent's types, the final result and typed registration
/// for the tools the app provides.
#[rstest]
#[case::python("py", &["class OrderQuery(BaseModel)", "Output = str", "def tool_find_order(self, fn: Callable[[OrderQuery], Any])"])]
#[case::typescript("ts", &["export interface OrderQuery", "export type Output = string;", "find_order: (input: OrderQuery"])]
fn codegen_writes_python_and_typescript(#[case] lang: &str, #[case] needles: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join(format!("m.{lang}"));
    let o = bin().args(["codegen", "--lang", lang, "-o"]).arg(&out).arg(conf("agents/06-")).output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{:?}", text(&o));
    let code = std::fs::read_to_string(&out).unwrap();
    for n in needles {
        assert!(code.contains(n), "missing `{n}` in:\n{code}");
    }
}

/// A classify step's categories get a type, and several ends make a union.
#[test]
fn codegen_names_categories_and_unions_final_results() {
    let dir = tempfile::tempdir().unwrap();
    let src = "name: router\nmodel: anthropic/claude-haiku-5-5\ntypes:\n  Reply: { text: text }\nsteps:\n  topic:\n    type: classify\n    next:\n      billing: answer\n      other: end\n  answer:\n    prompt: hi\n    returns: Reply\n";
    let file = write(dir.path(), "router.agent.yaml", src);
    let o = bin().args(["codegen", "--lang", "py"]).arg(&file).output().unwrap();
    let (code, err) = text(&o);
    assert_eq!(o.status.code(), Some(0), "{err}");
    assert!(code.contains("TopicCategories = Literal[\"billing\", \"other\"]"), "{code}");
    assert!(code.contains("Output = Union[TopicCategories, Reply]"), "{code}");
}

/// `steps.plan` mocked; nobody at the terminal (stdin is not one), so asks pause.
const PLAN_MOCKS: &str = "steps:\n  plan: \"Two days by the lake\"\n";

fn run_json(args: &[&str], mocks: &Path, agent: &Path) -> Value {
    let o = bin()
        .arg("run")
        .args(["--json", "--mocks"])
        .arg(mocks)
        .arg(agent)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let (out, err) = text(&o);
    assert_eq!(o.status.code(), Some(0), "{err}");
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"))
}

fn resume_json(run_id: &str, answer: &str, db: &str, agent: &Path) -> Value {
    let o = bin()
        .args(["resume", run_id, "--json", "--checkpoints", db, "--answer", answer, "--agent"])
        .arg(agent)
        .output()
        .unwrap();
    let (out, err) = text(&o);
    assert_eq!(o.status.code(), Some(0), "{err}");
    serde_json::from_str(&out).unwrap()
}

#[test]
fn run_pauses_without_a_terminal_and_resumes_from_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let db = format!("sqlite://{}", dir.path().join("runs.db").display());
    let mocks = write(dir.path(), "mocks.yaml", PLAN_MOCKS);
    let agent = conf("agents/27-");

    let r = run_json(&["team of 8", "--checkpoints", &db], &mocks, &agent);
    assert_eq!(r["status"], "paused", "{r}");
    assert_eq!(r["pending"][0]["key"], "budget");
    let run_id = r["run_id"].as_str().unwrap().to_string();

    // A bare word is text; the second answer is JSON.
    let r = resume_json(&run_id, "budget=high", &db, &agent);
    assert_eq!(r["status"], "paused", "{r}");
    assert_eq!(r["pending"][0]["key"], "approval");
    let r = resume_json(&run_id, "approval=true", &db, &agent);
    assert_eq!(r["status"], "completed", "{r}");
    assert_eq!(r["output"], json!({"status": "booked", "budget": "high"}));
}

#[test]
fn resuming_needs_a_lasting_store() {
    let o = bin()
        .args(["resume", &RunId::new().to_string(), "--answer", "budget=low", "--agent"])
        .arg(conf("agents/27-"))
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2), "{:?}", text(&o));
    assert!(text(&o).1.contains("--checkpoints sqlite"), "{:?}", text(&o));
}

#[test]
fn run_with_mocked_answers_completes() {
    let dir = tempfile::tempdir().unwrap();
    let mocks = write(dir.path(), "mocks.yaml", &format!("{PLAN_MOCKS}people:\n  budget: low\n  approval: false\n"));
    let r = run_json(&["team of 8"], &mocks, &conf("agents/27-"));
    assert_eq!(r["output"], json!({"status": "cancelled", "budget": "low"}), "{r}");
}

/// The text is `$input`; `--context` values are JSON when they parse, else text. A text
/// result prints as text.
#[rstest]
#[case::text_result(
    "steps:\n  out:\n    return: \"{{ $input }} for {{ $context.customer_id }}\"\n",
    &["--context", "customer_id=c1"],
    "hello for c1\n"
)]
#[case::json_context(
    "steps:\n  out:\n    return: { text: $input, id: $context.id, vip: $context.vip }\n",
    &["--context", "id=7", "--context-json", "{\"vip\": true}"],
    "{\"text\": \"hello\", \"id\": 7, \"vip\": true}"
)]
fn run_takes_text_and_context(#[case] steps: &str, #[case] args: &[&str], #[case] stdout: &str) {
    let dir = tempfile::tempdir().unwrap();
    let file = write(dir.path(), "ctx.agent.yaml", &format!("name: ctx\nmodel: anthropic/claude-haiku-5-5\n{steps}"));
    let o = bin().args(["run", "-q"]).arg(&file).arg("hello").args(args).output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{:?}", text(&o));
    let out = text(&o).0;
    match serde_json::from_str::<Value>(stdout) {
        Ok(want) => assert_eq!(serde_json::from_str::<Value>(&out).unwrap(), want),
        Err(_) => assert_eq!(out, stdout),
    }
}

#[test]
fn init_writes_a_level_one_agent_that_runs() {
    let dir = tempfile::tempdir().unwrap();
    let o = bin().args(["init", "greeter", "--dir"]).arg(dir.path()).output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{:?}", text(&o));
    let file = dir.path().join("greeter.agent.yaml");
    let src = std::fs::read_to_string(&file).unwrap();
    assert!(src.contains("\nname: greeter "), "{src}");
    // Every optional top-level field is there, commented out.
    for field in [
        "version",
        "description",
        "models",
        "gateways",
        "prompts",
        "types",
        "tools",
        "ask",
        "state",
        "limits",
        "checkpoints",
    ] {
        assert!(src.contains(&format!("\n# {field}:")), "no commented `{field}:` in\n{src}");
    }
    let o = bin().arg("validate").arg(&file).output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{:?}", text(&o));
    // A ready-made step, commented out; uncommented, the file still validates.
    assert!(src.contains("\n  #   type: summarize"), "no commented ready-made step in\n{src}");
    let ready = write(dir.path(), "ready.agent.yaml", &src.replace("\n  # ", "\n  "));
    let o = bin().arg("validate").arg(&ready).output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{:?}", text(&o));
    let mocks = write(dir.path(), "mocks.yaml", "steps:\n  greet: Hi Ada!\n");
    let o = bin().args(["run", "-q", "--mocks"]).arg(&mocks).arg(&file).arg("Ada").output().unwrap();
    assert_eq!(text(&o).0, "Hi Ada!\n", "{:?}", text(&o));
    // It never overwrites a file.
    let o = bin().args(["init", "greeter", "--dir"]).arg(dir.path()).output().unwrap();
    assert_eq!(o.status.code(), Some(1));
    assert!(text(&o).1.contains("already exists"));
}

#[rstest]
#[case::uppercase("Greeter")]
#[case::underscore("my_agent")]
#[case::leading_digit("1st")]
fn init_rejects_bad_names(#[case] name: &str) {
    let dir = tempfile::tempdir().unwrap();
    let o = bin().args(["init", name, "--dir"]).arg(dir.path()).output().unwrap();
    assert_eq!(o.status.code(), Some(2), "{:?}", text(&o));
}

#[test]
fn migrate_reports_a_file_in_an_older_syntax() {
    let dir = tempfile::tempdir().unwrap();
    let old = "agenz: 1\nname: old\ninputs: { q: string }\nentry: a\nsteps:\n  a:\n    type: end\n";
    let file = write(dir.path(), "old.agent.yaml", old);
    let o = bin().arg("migrate").arg(&file).output().unwrap();
    assert_eq!(o.status.code(), Some(1), "{:?}", text(&o));
    assert!(text(&o).1.contains("error[Parse]"), "{:?}", text(&o));
}

fn req(choices: Vec<Choice>, pick: Pick, allow_other: bool) -> AskRequest {
    AskRequest {
        ask_id: AskId::new("s"),
        key: "s".into(),
        run_id: RunId::new(),
        step: StepId::new("s"),
        to: "user".into(),
        kind: AskKind::Ask,
        question: "Pick?".into(),
        choices,
        pick,
        min: 0,
        max: None,
        allow_other,
        answer_schema: json!({}),
        deadline_ms: None,
    }
}

fn choice(v: &str, form: Option<Value>) -> Choice {
    Choice { value: json!(v), label: v.into(), description: None, form }
}

/// approve, or partial with a form asking for an amount.
fn approve_or_partial() -> AskRequest {
    req(
        vec![
            choice("approve", None),
            choice("partial", Some(json!({"properties": {"amount": {"type": "number"}}, "required": ["amount"]}))),
        ],
        Pick::One,
        false,
    )
}

#[rstest]
#[case::pick_then_fill_the_form(approve_or_partial(), "2\n15\n", HumanReply::Answer(json!({"partial": {"amount": 15}})))]
#[case::re_asks_on_a_bad_pick(approve_or_partial(), "9\n1\n", HumanReply::Answer(json!("approve")))]
#[case::empty_line_defers(approve_or_partial(), "\n", HumanReply::Defer)]
#[case::end_of_input_defers(approve_or_partial(), "", HumanReply::Defer)]
#[case::many_picks_and_other_text(
    req(vec![choice("a", None), choice("b", None), choice("c", None)], Pick::Many, true),
    "1, 3, something\n",
    HumanReply::Answer(json!({"picked": ["a", "c"], "other": "something"}))
)]
#[case::many_picks(
    req(vec![choice("a", None), choice("b", None)], Pick::Many, false),
    "2\n",
    HumanReply::Answer(json!({"picked": ["b"]}))
)]
#[case::other_text_instead_of_a_pick(
    req(vec![choice("a", None)], Pick::One, true),
    "something else\n",
    HumanReply::Answer(json!({"other": "something else"}))
)]
#[case::free_text_without_choices(req(vec![], Pick::One, false), "Ada Lovelace\n", HumanReply::Answer(json!("Ada Lovelace")))]
fn terminal_prompts(#[case] request: AskRequest, #[case] typed: &str, #[case] expected: HumanReply) {
    let mut sink = Vec::new();
    let a = prompt(&request, &mut Cursor::new(typed), &mut sink).unwrap();
    assert_eq!(a, expected);
}

/// The prompt names the person asked, unless it is the implicit `user`, and shows what
/// a confirmed tool call would do.
#[rstest]
#[case::the_user("user", AskKind::Ask, "? Pick?\n")]
#[case::someone_else("admin", AskKind::Ask, "? Pick?  (for admin)\n")]
#[case::a_tool_confirmation(
    "admin",
    AskKind::Confirm { tool: "pay".into(), input: json!({"amount": 40}) },
    "? Pick? (calls `pay` with {\"amount\":40})  (for admin)\n"
)]
fn terminal_shows_the_question(#[case] to: &str, #[case] kind: AskKind, #[case] first_line: &str) {
    let mut request = req(vec![choice("a", None)], Pick::One, false);
    request.to = to.into();
    request.kind = kind;
    let mut sink = Vec::new();
    prompt(&request, &mut Cursor::new("\n"), &mut sink).unwrap();
    let shown = String::from_utf8(sink).unwrap();
    assert!(shown.starts_with(&format!("\n{first_line}")), "{shown}");
}

/// A small agent with ready-made and plain steps, for `agenz explain`.
const EXPLAIN_SRC: &str = "name: desk\nmodel: anthropic/claude-haiku-5-5\nask:\n  customer: pause\nsteps:\n  topic:\n    type: classify\n    next:\n      refund: notes\n      other: { to: end, say: { customer: Only refunds. } }\n  notes:\n    type: summarize\n    length: medium\n    next: answer\n  answer:\n    prompt: \"Answer: {{ $input }}\"\n    say_before: { customer: Looking into it. }\n    say: { customer: \"Answered: {{ $answer }}\" }\n  told:\n    type: reply\n    from: $run.input\n    max_runs: 2\n    on_max: { to: answer, say: { customer: Trying again. } }\n";

/// `agenz explain <file> <step>`: a ready-made step shows its settings (defaults
/// marked), its fixed prompt and each ask's question; a plain step its kind; an
/// unknown step exits 1 with a suggestion.
#[rstest]
#[case::explain_ready_classify("topic", 0, &[
    "step topic: type classify",
    "min_confidence: (default) 0.6",
    "from: (default) $input",
    "when unsure: the last case, other (classify never asks)",
    agenz::model::ready::system_prompt(agenz::model::ReadyKind::Classify),
])]
#[case::explain_ready_summarize_fills_length("notes", 0, &["step notes: type summarize", "length: medium", "one paragraph"])]
#[case::explain_reply_shows_from("told", 0, &["step told: type reply", "from: $run.input"])]
#[case::explain_plain_step("answer", 0, &["step answer: prompt", "Answer: {{ $input }}"])]
#[case::explain_shows_the_rating("notes", 0, &["End your reply with one last line `confidence: <a number from 0 to 1>`"])]
#[case::explain_plain_step_shows_the_rating("answer", 0, &["added to the system text:", "End your reply with one last line"])]
#[case::explain_unknown_step_exits_1("topc", 1, &["no step named `topc`", "topic"])]
#[case::explain_shows_hooks("answer", 0, &["say_before customer:", "Looking into it.", "say customer:", "Answered: {{ $answer }}"])]
#[case::explain_shows_case_hooks("topic", 0, &["case other → end, says to customer:", "Only refunds."])]
#[case::explain_shows_the_run_limit("answer", 0, &["max_runs: (default) 5", "on_max: (default) end"])]
#[case::explain_shows_a_written_run_limit("told", 0, &["max_runs: 2", "on_max: answer", "on_max → answer, says to customer:", "Trying again."])]
fn explain(#[case] step: &str, #[case] code: i32, #[case] has: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let file = write(dir.path(), "desk.agent.yaml", EXPLAIN_SRC);
    let o = bin().arg("explain").arg(&file).arg(step).output().unwrap();
    let (out, err) = text(&o);
    assert_eq!(o.status.code(), Some(code), "{out}{err}");
    let all = format!("{out}{err}");
    for h in has {
        assert!(all.contains(h), "missing `{h}` in:\n{all}");
    }
    if step == "notes" {
        assert!(!all.contains("{length}"), "{all}");
    }
}

/// A prompt step shows its tool-round limit and its way out there: failing, unless
/// `on_max_tool_rounds:` is written (with that edge's messages).
#[rstest]
#[case::written("agents/64-", &["max_tool_rounds: 2", "on_max_tool_rounds: write", "on_max_tool_rounds → write, says to user:", "Looked up {{ $input.calls[0].with.id }}"])]
#[case::not_written("agents/66-", &["max_tool_rounds: 1", "on_max_tool_rounds: (default) fail"])]
fn explain_tool_rounds(#[case] agent: &str, #[case] has: &[&str]) {
    let o = bin().arg("explain").arg(conf(agent)).arg("answer").output().unwrap();
    let (out, err) = text(&o);
    assert_eq!(o.status.code(), Some(0), "{out}{err}");
    for h in has {
        assert!(out.contains(h), "missing `{h}` in:\n{out}");
    }
}

/// A `split:` step lists what each branch gets.
#[rstest]
#[case::billing("split → billing: $output.billing")]
#[case::shipping("split → shipping: $output.shipping")]
fn explain_split(#[case] line: &str) {
    let o = bin().arg("explain").arg(conf("agents/67-")).arg("sort_asks").output().unwrap();
    let (out, err) = text(&o);
    assert_eq!(o.status.code(), Some(0), "{out}{err}");
    assert!(out.contains(line), "missing `{line}` in:\n{out}");
}

/// Ready-made results get types in generated code: guard's verdict and kind, and a
/// classify step's categories.
#[rstest]
#[case::guard("agents/50-", &["GuardVerdict", "GuardKind"])]
#[case::classify("agents/49-", &["TopicCategories"])]
fn codegen_ts_types_ready_results(#[case] agent: &str, #[case] has: &[&str]) {
    let o = bin().args(["codegen", "--lang", "ts"]).arg(conf(agent)).output().unwrap();
    let (code, err) = text(&o);
    assert_eq!(o.status.code(), Some(0), "{err}");
    for h in has {
        assert!(code.contains(h), "missing `{h}` in:\n{code}");
    }
}

/// A live test reads the process environment (its own `env:` wins), so
/// `OPENROUTER_API_KEY=… agenz test live/` reaches the model; a mocked test sees only
/// its `env:`.
#[rstest]
#[case::live_reads_the_process("live: true\n", "from the process")]
#[case::live_file_env_wins("live: true\nenv: { AGENZ_PROBE: from the file }\n", "from the file")]
#[case::mocked_is_hermetic("env: { AGENZ_PROBE: from the file }\n", "from the file")]
fn test_env(#[case] head: &str, #[case] want: &str) {
    let dir = tempfile::tempdir().unwrap();
    write(
        dir.path(),
        "probe.agent.yaml",
        "name: probe\nmodel: anthropic/claude-haiku-5-5\nsteps:\n  s:\n    return: $env.AGENZ_PROBE\n",
    );
    let t = format!("agent: probe.agent.yaml\n{head}expect:\n  output: {want}\n");
    let test = write(dir.path(), "probe.test.yaml", &t);
    let o = bin().arg("test").arg(&test).env("AGENZ_PROBE", "from the process").output().unwrap();
    assert_eq!(o.status.code(), Some(0), "{:?}", text(&o));
}
