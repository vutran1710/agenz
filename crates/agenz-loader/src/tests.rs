use agenz_model::{Caps, DiagCode, StepKind, Ty, Value, json};
use rstest::rstest;

use super::*;

fn env(name: &str) -> Option<String> {
    match name {
        "CF_ACCOUNT_ID" => Some("acct".into()),
        "ANTHROPIC_API_KEY" => Some("sk-ant".into()),
        "OPENROUTER_API_KEY" => Some("sk-or".into()),
        "QUEUE_TOKEN" => Some("q-secret".into()),
        "QUEUE_TOKEN_URL" => Some("https://q.example/asks".into()),
        _ => None,
    }
}

fn caps(_g: &GatewayDecl, model: &str) -> Option<Caps> {
    if model.contains("tiny") {
        Some(Caps::TEXT_ONLY)
    } else if model.contains("claude") {
        Some(Caps::ALL)
    } else {
        None
    }
}

fn opts() -> LoadOptions<'static> {
    LoadOptions { env: &env, caps: Some(&caps), strict_env: true, origin: None, prompts: None }
}

fn ok(src: &str) -> Loaded {
    match load(src, &opts()) {
        Ok(l) => l,
        Err(e) => panic!("{e}"),
    }
}

fn codes(src: &str) -> Vec<DiagCode> {
    validate(src, &opts()).into_iter().map(|d| d.code).collect()
}

fn has(src: &str, code: DiagCode) {
    let ds = validate(src, &opts());
    assert!(
        ds.iter().any(|d| d.code == code),
        "expected {code}, got:\n{}",
        ds.iter().map(|d| format!("  {d}\n")).collect::<String>()
    );
}

/// Applies `(from, to)` replacements to `base`, in order.
fn edit(base: &str, edits: &[(&str, &str)]) -> String {
    edits.iter().fold(base.to_string(), |s, (from, to)| s.replace(from, to))
}

const HELLO: &str = r#"
agenz: 1
name: hello
models:
  default: { gateway: openrouter, model: anthropic/claude-haiku-5-5 }
steps:
  greet:
    type: llm
    prompt: "Say hi to {{ $input.name }}"
"#;

#[test]
fn minimal_agent_with_undeclared_input_fails() {
    // `$input.name` is not declared.
    has(HELLO, DiagCode::UnknownField);
}

#[test]
fn minimal_agent_loads() {
    let src = HELLO.replace("name: hello\n", "name: hello\ninputs: { name: string }\n");
    let l = ok(&src);
    assert_eq!(l.program.entry.as_str(), "greet");
    assert!(l.program.gateways.contains_key("openrouter"));
    assert!(l.program.outputs.is_none());
    assert!(l.program.digest.0.starts_with("sha256:"));
}

/// `HELLO` with its prompt moved out: `prompts: prompts`, and no inline `prompt`.
fn prompted(inline: &str) -> String {
    HELLO
        .replace("name: hello\n", "name: hello\ninputs: { name: string }\nprompts: prompts/\n")
        .replace("    prompt: \"Say hi to {{ $input.name }}\"\n", inline)
}

/// Load `src` with a `prompts:` directory holding `files`.
fn load_with_prompts(src: &str, files: &[(&str, &str)]) -> Result<Loaded, LoadErrors> {
    let files: Vec<(String, String)> = files.iter().map(|(n, t)| (n.to_string(), t.to_string())).collect();
    let read = move |dir: &str| -> Result<Vec<(String, String)>, String> {
        assert_eq!(dir, "prompts/");
        Ok(files.clone())
    };
    load(src, &LoadOptions { prompts: Some(&read), ..opts() })
}

#[rstest]
#[case::prompt_file(&[("greet.md", "Hi {{ $input.name }}")], "", Some("Hi {{ $input.name }}"), None)]
#[case::prompt_and_system_files(
    &[("greet.md", "Hi {{ $input.name }}"), ("greet.system.md", "Be brief.")],
    "",
    Some("Hi {{ $input.name }}"),
    Some("Be brief.")
)]
#[case::inline_prompt_file_system(
    &[("greet.system.md", "Be brief.")],
    "    prompt: \"Hello {{ $input.name }}\"\n",
    Some("Hello {{ $input.name }}"),
    Some("Be brief.")
)]
#[case::input_only(&[], "    input: $input.name\n", None, None)]
fn prompts_from_files(
    #[case] files: &[(&str, &str)],
    #[case] inline: &str,
    #[case] prompt: Option<&str>,
    #[case] system: Option<&str>,
) {
    let l = load_with_prompts(&prompted(inline), files).unwrap_or_else(|e| panic!("{e}"));
    let StepKind::Llm(llm) = &l.program.steps["greet"].kind else { panic!("not an llm step") };
    assert_eq!(llm.prompt.as_ref().map(|t| t.src.as_str()), prompt);
    assert_eq!(llm.system.as_ref().map(|t| t.src.as_str()), system);
    assert!(l.warnings.is_empty(), "{:?}", l.warnings);
}

#[rstest]
#[case::inline_prompt_and_file(
    &[("greet.md", "Hi")],
    "    prompt: \"Hello\"\n",
    DiagCode::PromptConflict,
    "steps.greet.prompt",
    "inline `prompt` and the file `prompts/greet.md`"
)]
#[case::inline_system_and_file(
    &[("greet.md", "Hi"), ("greet.system.md", "Be brief.")],
    "    system: \"Be kind.\"\n",
    DiagCode::PromptConflict,
    "steps.greet.system",
    "`prompts/greet.system.md`"
)]
#[case::no_prompt_anywhere(&[], "", DiagCode::Parse, "steps.greet", "inline, or in `prompts/greet.md`")]
#[case::unknown_field_in_file(
    &[("greet.md", "Hi\n  {{ $input.nope }}")],
    "",
    DiagCode::UnknownField,
    "steps.greet.prompt",
    "prompts/greet.md: in template: no field `nope`"
)]
#[case::syntax_error_in_file(&[("greet.md", "Hi {{ $input.name ")], "", DiagCode::Parse, "steps.greet.prompt", "prompts/greet.md")]
#[case::file_for_no_step(
    &[("greet.md", "Hi"), ("gret.md", "Hi")],
    "",
    DiagCode::UnusedPromptFile,
    "prompts",
    "`prompts/gret.md` is not used: there is no `llm` step named `gret`"
)]
#[case::system_file_for_no_step(
    &[("greet.md", "Hi"), ("other.system.md", "x")],
    "",
    DiagCode::UnusedPromptFile,
    "prompts",
    "no `llm` step named `other`"
)]
fn prompt_file_errors(
    #[case] files: &[(&str, &str)],
    #[case] inline: &str,
    #[case] code: DiagCode,
    #[case] path: &str,
    #[case] needle: &str,
) {
    let diags = match load_with_prompts(&prompted(inline), files) {
        Ok(l) => l.warnings,
        Err(e) => e.diagnostics,
    };
    assert!(
        diags.iter().any(|d| d.code == code && d.path == path && d.message.contains(needle)),
        "expected {code} at {path} containing {needle:?}, got:\n{}",
        diags.iter().map(|d| format!("  {d}\n")).collect::<String>()
    );
}

#[test]
fn readme_in_the_prompts_directory_is_ignored() {
    let l = load_with_prompts(&prompted(""), &[("greet.md", "Hi"), ("README.md", "# Prompts")]).unwrap();
    assert!(l.warnings.is_empty(), "{:?}", l.warnings);
}

#[rstest]
#[case::no_reader(None, "load the agent from a file")]
#[case::unreadable(Some("cannot read the directory"), "cannot read the directory")]
fn prompts_directory_must_be_readable(#[case] read_error: Option<&str>, #[case] needle: &str) {
    let msg = read_error.unwrap_or_default().to_string();
    let read = move |_: &str| -> Result<Vec<(String, String)>, String> { Err(msg.clone()) };
    let o = LoadOptions { prompts: read_error.map(|_| &read as &PromptsFn), ..opts() };
    let e = load(&prompted(""), &o).err().unwrap();
    assert!(e.diagnostics.iter().any(|d| d.path == "prompts" && d.message.contains(needle)), "{e}");
}

#[test]
fn prompt_files_are_in_the_digest() {
    let a = load_with_prompts(&prompted(""), &[("greet.md", "Hi {{ $input.name }}")]).unwrap().program;
    let b = load_with_prompts(&prompted(""), &[("greet.md", "Hello {{ $input.name }}")]).unwrap().program;
    assert_ne!(a.digest, b.digest);
}

const SUPPORT: &str = r#"
agenz: 1
name: support-answer
version: 1.0.0
inputs: { message: string, customer_id: string }
outputs: { reply: string }
types:
  Route: billing | tech | other
  Critique: { pass: bool, notes: string }
  Decision: |
    | Approve
    | Reject   { reason: string }
    | Escalate { to: string }
state:
  route: Route
  answer: string
  critique: Critique
  decision: Decision
  tags: set<string>
  attempts: sum<int>
  reply: string
gateways:
  cf:
    adapter: cloudflare_ai_gateway
    config:
      account_id: $env.CF_ACCOUNT_ID
      gateway_id: support-prod
      provider: anthropic
      api_key: $env.ANTHROPIC_API_KEY
models:
  smart:
    gateway: cf
    model: claude-sonnet-5-5
    params: { max_tokens: 2048 }
    timeout: 45s
    retry: { attempts: 2, backoff: exponential }
    fallback:
      - { gateway: openrouter, model: anthropic/claude-sonnet-5-5 }
  fast: { gateway: openrouter, model: anthropic/claude-haiku-5-5 }
limits:
  max_steps: 50
  timeout: { run: 5m, step: 60s }
checkpoints: { store: sqlite, path: runs.db }
humans:
  review_queue:
    http:
      url: https://queue.example.com/asks
      headers: { Authorization: "Bearer {{ $env.QUEUE_TOKEN }}" }
      retry: { attempts: 5 }
  moderator:
requires:
  tools:
    lookup_invoice:
      input: { invoice_id: string }
      output: { amount: number, status: string }
entry: route
steps:
  route:
    type: classify
    model: fast
    input: $input.message
    classes: Route
    descriptions:
      billing: "Charges, refunds, invoices"
      tech: "Bugs, errors, how-to"
      other: "Anything else"
    min_confidence: 0.7
    on_low_confidence: fallback
    output: $route
    cases:
      billing: answer
      tech: answer
      other: fallback
  answer:
    type: llm
    model: smart
    system: "Answer only from the documents."
    prompt: "{{ $input.message }}"
    output: $answer
    next: critique
  critique:
    type: llm
    model: smart
    prompt: "Critique: {{ $answer }}"
    response: { pass: bool, notes: string }
    output: $critique
    next: check
  check:
    type: match
    on: $critique.pass
    cases:
      true: decide
      false: answer
    loop:
      max_visits: 3
      on_limit: fallback
  decide:
    type: match
    on: 'ask:review_queue("How to handle {{ $input.customer_id }}?", Decision, timeout: 1h)'
    output: $decision
    cases:
      Approve: done
      Reject: rejected
      Escalate: { call: notify, then: done }
  notify:
    type: tool
    tool: lookup_invoice
    input: { invoice_id: $decision.to }
    next: return
  rejected:
    type: llm
    model: fast
    prompt: "Say sorry because {{ $decision.reason }}"
    output: $reply
    next: done2
  done2:
    type: end
  fallback:
    type: end
    output: { reply: "I don't know" }
  done:
    type: end
    output: { reply: $answer }
"#;

#[test]
fn support_agent_loads() {
    let l = ok(SUPPORT);
    let p = &l.program;
    assert_eq!(p.steps.len(), 10);
    let decide = &p.steps["decide"];
    assert_eq!(decide.asks.len(), 1);
    assert_eq!(decide.asks[0].as_str(), "decide.on.ask");
    let a = &p.asks["decide.on.ask"];
    assert_eq!(a.to, "review_queue");
    assert_eq!(a.answer_ty, Ty::Named("Decision".into()));
    assert_eq!(p.gateways["cf"].config["account_id"], "acct");
    assert_eq!(p.gateways["cf"].config_src["account_id"], "$env.CF_ACCOUNT_ID");
    assert!(p.requirements.tools.contains(&"lookup_invoice".to_string()));
    let q = p.humans["review_queue"].channel.as_ref().expect("a channel");
    assert_eq!(q.kind, "http");
    assert_eq!(q.config["url"], "https://queue.example.com/asks");
    assert_eq!(q.config["headers"]["Authorization"], "Bearer q-secret");
    assert_eq!(q.config_src["headers"]["Authorization"], "Bearer {{ $env.QUEUE_TOKEN }}");
    assert_eq!(q.config["retry"], json!({"attempts": 5}));
    assert_eq!(p.humans["moderator"].channel, None);
    let StepKind::Classify(c) = &p.steps["route"].kind else { panic!() };
    assert_eq!(c.min_confidence, Some(0.7));
    assert!(l.warnings.is_empty(), "{:?}", l.warnings);
    let m = mermaid::graph(p);
    assert!(m.contains("s_check -->|\"true\"| s_decide"), "{m}");
}

#[test]
fn digest_is_stable_across_key_rotation() {
    let a = ok(SUPPORT).program.digest;
    let other = |n: &str| if n == "ANTHROPIC_API_KEY" { Some("rotated".into()) } else { env(n) };
    let o = LoadOptions { env: &other, caps: Some(&caps), strict_env: true, origin: None, prompts: None };
    let b = load(SUPPORT, &o).unwrap().program.digest;
    assert_eq!(a, b);
}

#[test]
fn payload_outside_case_is_rejected() {
    // `rejected` is reachable only through the Reject case; make it reachable otherwise.
    let src = SUPPORT.replace("      tech: answer\n", "      tech: rejected\n");
    has(&src, DiagCode::TypeMismatch);
}

#[rstest]
#[case::unsupported_version(&[("agenz: 1", "agenz: 2")], DiagCode::Parse)]
#[case::unknown_top_level_key(&[("name: support-answer", "name: support-answer\nbogus: 1")], DiagCode::Parse)]
#[case::missing_match_case(&[("      false: answer\n", "")], DiagCode::NonExhaustiveMatch)]
#[case::case_targets_unknown_step(&[("      false: answer\n", "      false: nowhere\n")], DiagCode::UnknownStep)]
#[case::cycle_without_loop_limit(
    &[("    loop:\n      max_visits: 3\n      on_limit: fallback\n", "")],
    DiagCode::UnboundedCycle
)]
#[case::reserved_state_name(&[("  tags: set<string>", "  run: string")], DiagCode::ReservedName)]
#[case::sum_reducer_of_string(&[("  attempts: sum<int>", "  attempts: sum<string>")], DiagCode::InvalidReducer)]
#[case::unknown_state_type(&[("  critique: Critique", "  critique: Critic")], DiagCode::UnknownType)]
#[case::ask_unknown_human(&[("ask:review_queue(", "ask:reviewer(")], DiagCode::UnknownHuman)]
#[case::ask_without_humans(&[("  review_queue:\n", "  queue:\n")], DiagCode::UnknownHuman)]
#[case::old_human_hook(&[("humans:\n", "human_hook: review_queue\nhumans:\n")], DiagCode::Parse)]
#[case::old_via(&[("ask:review_queue(", "ask("), ("timeout: 1h)", "timeout: 1h, via: review_queue)")], DiagCode::Parse)]
#[case::human_named_caller(&[("  moderator:\n", "  caller:\n")], DiagCode::Parse)]
#[case::two_channels(
    &[("  moderator:\n", "  moderator: { http: { url: https://a.example }, slack: { channel: x } }\n")],
    DiagCode::Parse
)]
#[case::http_without_url(&[("      url: https://queue.example.com/asks\n", "")], DiagCode::Parse)]
#[case::http_url_not_http(&[("https://queue.example.com/asks", "ftp://queue.example.com/asks")], DiagCode::Parse)]
#[case::http_url_not_a_string(&[("url: https://queue.example.com/asks", "url: [a]")], DiagCode::Parse)]
#[case::http_shorthand_not_http(&[("  moderator:\n", "  moderator: { http: mailto:x }\n")], DiagCode::Parse)]
#[case::bad_channel_kind(&[("  moderator:\n", "  moderator: { Slack!: { channel: x } }\n")], DiagCode::Parse)]
#[case::plugin_config_missing_env(
    &[("  moderator:\n", "  moderator: { slack: { token: $env.NOPE } }\n")],
    DiagCode::UnknownField
)]
#[case::end_output_mismatch(
    &[("    output: { reply: $answer }", "    output: { answer: $answer }")],
    DiagCode::OutputsMismatch
)]
#[case::unknown_input_in_prompt(
    &[("prompt: \"{{ $input.message }}\"", "prompt: \"{{ $input.nope }}\"")],
    DiagCode::UnknownField
)]
#[case::tool_input_type_mismatch(
    &[("input: { invoice_id: $decision.to }", "input: { invoice_id: 3 }")],
    DiagCode::TypeMismatch
)]
#[case::unreachable_step(
    &[("    next: return\n", "    next: return\n  orphan:\n    type: end\n")],
    DiagCode::UnreachableStep
)]
#[case::pausable_with_memory_store(
    &[("checkpoints: { store: sqlite, path: runs.db }\n", "checkpoints: { store: memory }\n")],
    DiagCode::PausableWithMemoryStore
)]
#[case::model_missing_capability(&[("model: claude-sonnet-5-5", "model: tiny-model")], DiagCode::MissingCapability)]
#[case::model_with_unknown_caps(&[("model: claude-sonnet-5-5", "model: mystery-model")], DiagCode::UnknownModelCaps)]
#[case::ask_min_without_many(&[("timeout: 1h)", "timeout: 1h, min: 1)")], DiagCode::AskOptionsInvalid)]
#[case::custom_answer_into_typed_output(
    &[
        ("timeout: 1h)", "custom: true)"),
        ("      Escalate: { call: notify, then: done }\n", "      Escalate: { call: notify, then: done }\n      custom: done\n"),
    ],
    DiagCode::TypeMismatch
)]
#[case::custom_answer_without_custom_case(
    &[("timeout: 1h)", "custom: true)"), ("    output: $decision\n", "")],
    DiagCode::NonExhaustiveMatch
)]
fn spec_errors(#[case] edits: &[(&str, &str)], #[case] code: DiagCode) {
    has(&edit(SUPPORT, edits), code);
}

/// Memory is the default store and needs no warning; only a file that pins it while
/// it can pause is warned.
#[rstest]
#[case::no_checkpoints_block("", false)]
#[case::pinned_memory("checkpoints: { store: memory }\n", true)]
#[case::sqlite_without_path("checkpoints: { store: sqlite }\n", false)]
fn memory_store_warning(#[case] checkpoints: &str, #[case] warned: bool) {
    let src = edit(SUPPORT, &[("checkpoints: { store: sqlite, path: runs.db }\n", checkpoints)]);
    assert_eq!(codes(&src).contains(&DiagCode::PausableWithMemoryStore), warned);
}

#[rstest]
#[case::plain_ask_asks_the_caller(&[("ask:review_queue(", "ask(")], "caller")]
#[case::host_answered_human(&[("ask:review_queue(", "ask:moderator(")], "moderator")]
fn who_is_asked(#[case] edits: &[(&str, &str)], #[case] to: &str) {
    let l = ok(&edit(SUPPORT, edits));
    assert_eq!(l.program.asks["decide.on.ask"].to, to);
}

/// The key under a person names its channel kind; the config is opaque to the loader
/// (the channel checks it when the agent is built), kept as written and with `$env`
/// resolved. `http` is no different.
#[rstest]
#[case::http_url_and_extras(
    "http: { url: $env.QUEUE_TOKEN_URL, method: PUT, params: { team: ops }, timeout: 30 }",
    "http",
    json!({"url": "https://q.example/asks", "method": "PUT", "params": {"team": "ops"}, "timeout": 30}),
    json!({"url": "$env.QUEUE_TOKEN_URL", "method": "PUT", "params": {"team": "ops"}, "timeout": 30})
)]
#[case::http_shorthand(
    "http: $env.QUEUE_TOKEN_URL",
    "http",
    json!({"url": "https://q.example/asks"}),
    json!({"url": "$env.QUEUE_TOKEN_URL"})
)]
#[case::map_config("slack: { channel: \"#ops\", token: $env.QUEUE_TOKEN }", "slack", json!({"channel": "#ops", "token": "q-secret"}), json!({"channel": "#ops", "token": "$env.QUEUE_TOKEN"}))]
#[case::template_in_config("telegram: { chat: \"ops-{{ $env.QUEUE_TOKEN }}\" }", "telegram", json!({"chat": "ops-q-secret"}), json!({"chat": "ops-{{ $env.QUEUE_TOKEN }}"}))]
#[case::scalar_config("whatsapp: \"+15550100\"", "whatsapp", json!("+15550100"), json!("+15550100"))]
#[case::no_config("email:", "email", Value::Null, Value::Null)]
fn plugin_channels(#[case] channel: &str, #[case] kind: &str, #[case] config: Value, #[case] src: Value) {
    let p = ok(&edit(SUPPORT, &[("  moderator:\n", &format!("  moderator:\n    {channel}\n"))])).program;
    let m = &p.humans["moderator"];
    assert_eq!(m.channel_kind(), Some(kind));
    let c = m.channel.as_ref().expect("a channel");
    assert_eq!((&c.config, &c.config_src), (&config, &src));
}

#[test]
fn channel_secrets_stay_out_of_the_digest() {
    let src = edit(SUPPORT, &[("  moderator:\n", "  moderator:\n    slack: { token: $env.QUEUE_TOKEN }\n")]);
    let a = ok(&src).program;
    let other = |n: &str| if n == "QUEUE_TOKEN" { Some("rotated".into()) } else { env(n) };
    let o = LoadOptions { env: &other, caps: Some(&caps), strict_env: true, origin: None, prompts: None };
    let b = load(&src, &o).unwrap().program;
    for who in ["review_queue", "moderator"] {
        assert_ne!(a.humans[who].channel, b.humans[who].channel, "{who}");
    }
    assert_eq!(a.digest, b.digest);
    let shown = format!("{:?}", a.humans);
    assert!(!shown.contains("q-secret"), "{shown}");
    assert!(!serde_json::to_string(&a).unwrap().contains("q-secret"));
}

#[test]
fn custom_answer_with_custom_case_loads() {
    ok(&SUPPORT
        .replace("timeout: 1h)", "custom: true)")
        .replace("    output: $decision\n", "")
        .replace("      Escalate: { call: notify, then: done }\n", "      Escalate: done\n      custom: done\n")
        .replace("Say sorry because {{ $decision.reason }}", "Say sorry")
        .replace("$decision.to", "\"x\""));
}

#[test]
fn missing_env_is_reported() {
    let src = SUPPORT.replace("$env.CF_ACCOUNT_ID", "$env.NOPE");
    has(&src, DiagCode::UnknownField);
    let src2 = SUPPORT.replace("$env.CF_ACCOUNT_ID", "$env.NOPE ?? \"fallback\"");
    let l = ok(&src2);
    assert_eq!(l.program.gateways["cf"].config["account_id"], "fallback");
}

const CALLS: &str = r#"
agenz: 1
name: calls
state: { n: sum<int>, seen: list<string> }
entry: a
steps:
  a:
    type: custom
    handler: h
    next: { call: sub, then: b }
  sub:
    type: custom
    handler: h2
    next: return
  b:
    type: end
"#;

#[test]
fn calls_and_returns() {
    let l = ok(CALLS);
    assert_eq!(l.program.requirements.handlers, vec!["h".to_string(), "h2".to_string()]);
}

#[rstest]
#[case::return_without_call(&[("next: { call: sub, then: b }", "next: return")], DiagCode::ReturnWithoutCall)]
#[case::call_without_then(&[("next: { call: sub, then: b }", "next: { call: sub }")], DiagCode::MissingReturn)]
#[case::callee_never_returns(&[("    next: return\n", "")], DiagCode::MissingReturn)]
fn call_errors(#[case] edits: &[(&str, &str)], #[case] code: DiagCode) {
    has(&edit(CALLS, edits), code);
}

const PAR: &str = r#"
agenz: 1
name: par
types: { Doc: { title: string } }
state:
  docs: list<Doc>
  summaries: list<string>
  seen: set<string>
  log: list<string>
  total: sum<int>
models:
  default: { gateway: anthropic, model: claude-haiku-5-5 }
requires:
  tools:
    a: { input: {}, output: string }
    b: { input: {}, output: string }
entry: fork
steps:
  fork:
    type: parallel
    branches: [ta, tb]
    join: all
    next: each
  ta:
    type: tool
    tool: a
    output: $seen
  tb:
    type: tool
    tool: b
    output: $seen
  each:
    type: map
    over: $docs
    as: $doc
    do: { call: summarize }
    max_concurrency: 2
    output: $summaries
  summarize:
    type: llm
    prompt: "Summarize {{ $doc.title }}"
    next: return
"#;

#[test]
fn forks() {
    let l = ok(PAR);
    let StepKind::Map(m) = &l.program.steps["each"].kind else { panic!() };
    assert_eq!(m.result_ty, Ty::String);
    assert_eq!(m.binding, "doc");
}

#[rstest]
#[case::branches_write_non_commutative_field(
    &[("output: $seen\n  tb:", "output: $log\n  tb:"), ("    output: $seen\n  each:", "    output: $log\n  each:")],
    DiagCode::NonCommutativeParallel
)]
#[case::map_body_reaches_end(&[("    next: return\n", "    next: end\n")], DiagCode::BranchReachesEnd)]
#[case::branch_continues_into_map(
    &[("    tool: a\n    output: $seen", "    tool: a\n    output: $seen\n    next: each")],
    DiagCode::NestedParallel
)]
// The map binding is not visible outside the body.
#[case::map_binding_outside_body(
    &[("    next: each\n", "    next: show\n  show:\n    type: llm\n    prompt: \"{{ $doc.title }}\"\n    next: each\n")],
    DiagCode::UnknownField
)]
fn fork_errors(#[case] edits: &[(&str, &str)], #[case] code: DiagCode) {
    has(&edit(PAR, edits), code);
}

#[test]
fn reports_spans() {
    let src = SUPPORT.replace("      false: answer\n", "      false: nowhere\n");
    let ds = validate(&src, &opts());
    let d = ds.iter().find(|d| d.code == DiagCode::UnknownStep).unwrap();
    let span = d.span.unwrap();
    let line = src.lines().nth(span.line as usize - 1).unwrap();
    assert!(line.contains("nowhere"), "{line}");
    assert_eq!(d.path, "steps.check.cases.false");
}

#[test]
fn multiple_errors_at_once() {
    let src = SUPPORT
        .replace("      false: answer\n", "      false: nowhere\n")
        .replace("  attempts: sum<int>", "  attempts: sum<string>");
    let c = codes(&src);
    assert!(c.contains(&DiagCode::UnknownStep) && c.contains(&DiagCode::InvalidReducer), "{c:?}");
}
