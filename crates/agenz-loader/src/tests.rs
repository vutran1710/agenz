use agenz_model::{Caps, DiagCode, StepKind, Ty};
use rstest::rstest;

use super::*;

fn env(name: &str) -> Option<String> {
    match name {
        "CF_ACCOUNT_ID" => Some("acct".into()),
        "ANTHROPIC_API_KEY" => Some("sk-ant".into()),
        "OPENROUTER_API_KEY" => Some("sk-or".into()),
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
    LoadOptions { env: &env, caps: Some(&caps), strict_env: true, origin: None }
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
human_hook: review_queue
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
    on: 'ask("How to handle {{ $input.customer_id }}?", Decision, timeout: 1h)'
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
    assert_eq!(a.via, "review_queue");
    assert_eq!(a.answer_ty, Ty::Named("Decision".into()));
    assert_eq!(p.gateways["cf"].config["account_id"], "acct");
    assert_eq!(p.gateways["cf"].config_src["account_id"], "$env.CF_ACCOUNT_ID");
    assert!(p.requirements.tools.contains(&"lookup_invoice".to_string()));
    assert_eq!(p.requirements.hooks, vec!["review_queue".to_string()]);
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
    let o = LoadOptions { env: &other, caps: Some(&caps), strict_env: true, origin: None };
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
#[case::ask_without_human_hook(&[("human_hook: review_queue\n", "")], DiagCode::MissingHook)]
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
    &[("checkpoints: { store: sqlite, path: runs.db }\n", "")],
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
