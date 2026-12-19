//! The loader's public API and behaviour that fixtures alone do not show: file names,
//! options, inline ask ids, the digest, and `$env` handling.

mod common;

use agenz_loader::{LoadOptions, PromptsFn, is_agent_file, load, validate};
use agenz_model::{AskSite, DiagCode, Next, Pattern, StepId, Ty, ValueExpr};
use rstest::rstest;
use serde_json::json;

const H: &str = "name: t\nmodel: anthropic/claude-haiku-5-5\n";

#[rstest]
#[case::suffix("support.agent.yaml", true)]
#[case::folder_file("agent.yaml", true)]
#[case::bare_suffix(".agent.yaml", false)]
#[case::plain_yaml("support.yaml", false)]
#[case::test_file("support.test.yaml", false)]
fn agent_file_names(#[case] name: &str, #[case] expected: bool) {
    assert_eq!(is_agent_file(name), expected);
}

#[test]
fn validate_returns_errors_and_warnings() {
    let src = format!("{H}steps:\n  a:\n    prompt: hi\n    next: end\n  b:\n    prompt: never\n");
    let ds = validate(&src, &LoadOptions::default());
    assert_eq!(ds.iter().map(|d| d.code).collect::<Vec<_>>(), [DiagCode::UnreachableStep]);
    let ds = validate("name: t\nsteps: {}\n", &LoadOptions::default());
    assert!(ds.iter().any(|d| d.code == DiagCode::Parse && d.path == "steps"), "{}", common::show(&ds));
}

/// A loop with no written way out is a `NoExit` warning; a written `on_max` (to a step
/// or to `end`) is a way out. A loop around parallel branches with no written way out
/// still loads, its join found.
#[rstest]
#[case::no_way_out("  poll:\n    tool: poll\n    next: poll\n", &[DiagCode::NoExit])]
#[case::on_max_end_written("  poll:\n    tool: poll\n    on_max: end\n    next: poll\n", &[])]
#[case::on_max_step_written("  poll:\n    tool: poll\n    on_max: done\n    next: poll\n  done:\n    return: ok\n", &[])]
#[case::fork_loop("  start:\n    tool: poll\n    next: [l, r]\n  l:\n    tool: poll\n    next: j\n  r:\n    tool: poll\n    next: j\n  j:\n    tool: poll\n    with: { l: $l, r: $r }\n    next: start\n", &[DiagCode::NoExit])]
fn loops_and_their_way_out(#[case] steps: &str, #[case] want: &[DiagCode]) {
    let src = format!("{H}tools:\n  poll: {{}}\nsteps:\n{steps}");
    let ds = validate(&src, &LoadOptions::default());
    assert_eq!(ds.iter().map(|d| d.code).collect::<Vec<_>>(), want, "{}", common::show(&ds));
}

#[test]
fn no_ask_block_means_an_implicit_user() {
    let l = common::load_str(&format!(
        "{H}steps:\n  ok:\n    ask: {{ user: Go on? }}\n    choices: yes/no\n    next:\n      yes: end\n      no: end\n"
    ))
    .unwrap();
    let user = &l.program.people["user"];
    assert!(user.implicit);
    assert_eq!(user.channel.kind, "pause");
    assert!(l.program.requirements.people.is_empty());
}

/// Inline asks: ids are `<step>.<path>`, a second ask in one value gets `.2`, and
/// placeholders are numbered across the whole step.
#[test]
fn inline_ask_ids_and_placeholders() {
    let src = format!(
        r#"{H}types:
  Draft: {{ title: text }}
ask:
  customer: {{}}
  admin: cli
tools:
  send: {{}}
steps:
  drafts:
    prompt: "Drafts for {{{{ $input }}}}"
    returns: list of Draft
  send:
    tool: send
    with:
      body: ask.customer("Which draft?", $drafts)
      cc: 'ask.admin("Copy the team?", yes/no) or ask.admin("Copy legal?", yes/no, default: no)'
"#
    );
    let l = common::load_str(&src).unwrap_or_else(|e| panic!("{}", common::show(&e.diagnostics)));
    let p = &l.program;
    let ids: Vec<&str> = p.asks.keys().map(|k| k.as_str()).collect();
    assert_eq!(ids, ["send.with.body", "send.with.cc", "send.with.cc.2"]);
    assert!(p.asks.values().all(|a| a.site == AskSite::Inline));
    assert_eq!(p.asks["send.with.cc.2"].default, Some(json!(false)));
    assert_eq!(p.asks["send.with.body"].choice_ty, Ty::Named("Draft".into()));

    let agenz_model::Action::Tool(t) = &p.steps[&StepId::new("send")].action else { panic!("send is a tool step") };
    let with = t.with.as_ref().expect("with");
    assert!(matches!(with, ValueExpr::Object { .. }));
    let mut placeholders = vec![];
    for expr in with.exprs() {
        placeholders.extend(expr.asks.iter().map(|(ph, id)| (ph.clone(), id.as_str().to_string())));
    }
    placeholders.sort();
    assert_eq!(
        placeholders,
        [
            ("__ask0".to_string(), "send.with.body".to_string()),
            ("__ask1".to_string(), "send.with.cc".to_string()),
            ("__ask2".to_string(), "send.with.cc.2".to_string()),
        ]
    );
}

#[rstest]
#[case::yes_no_words("yes: end\n      no: end")]
#[case::yaml_booleans("true: end\n      false: end")]
fn yes_no_cases_accept_both_spellings(#[case] cases: &str) {
    let src = format!("{H}steps:\n  a:\n    prompt: hi\n    match: has($context.x)\n    next:\n      {cases}\n");
    let l = common::load_str(&src).unwrap_or_else(|e| panic!("{}", common::show(&e.diagnostics)));
    let Next::Cases { cases } = &l.program.steps[&StepId::new("a")].next else { panic!("cases") };
    let pats: Vec<&Pattern> = cases.iter().map(|c| &c.pattern).collect();
    assert_eq!(pats, [&Pattern::Value(json!(true)), &Pattern::Value(json!(false))]);
}

fn digest(src: &str, token: &str) -> String {
    let env = move |n: &str| (n == "TOKEN").then(|| token.to_string());
    let opts = LoadOptions { env: &env, ..LoadOptions::default() };
    load(src, &opts).unwrap_or_else(|e| panic!("{}", common::show(&e.diagnostics))).program.digest.0
}

#[test]
fn digest_covers_the_file_but_not_secrets() {
    let tools =
        "tools:\n  t:\n    http:\n      url: https://example.com\n      headers: { Authorization: $env.TOKEN }\n";
    let a = format!("{H}{tools}steps:\n  a:\n    tool: t\n  b:\n    prompt: \"Sum up {{{{ $a }}}}\"\n");
    let b = a.replace("Sum up", "Summarize");
    assert_eq!(digest(&a, "one"), digest(&a, "two"), "resolved secrets are not in the digest");
    assert_ne!(digest(&a, "one"), digest(&b, "one"), "prompt text is in the digest");
}

#[rstest]
#[case::strict(true, false)]
#[case::lenient(false, true)]
fn missing_env_vars(#[case] strict_env: bool, #[case] loads: bool) {
    let src = format!(
        "{H}gateways:\n  local:\n    type: openai\n    url: $env.AGENZ_TEST_UNSET_URL\nsteps:\n  a:\n    prompt: hi\n"
    );
    let opts = LoadOptions { strict_env, ..LoadOptions::default() };
    let r = load(&src, &opts);
    assert_eq!(r.is_ok(), loads, "{:?}", r.err().map(|e| common::show(&e.diagnostics)));
}

/// A prompts folder `./prompts` holding `files`; no other folder exists.
fn folder(files: &'static [(&'static str, &'static str)]) -> Box<PromptsFn> {
    Box::new(move |dir: &str| {
        Ok((dir == "./prompts" || dir == "prompts")
            .then(|| files.iter().map(|(n, t)| (n.to_string(), t.to_string())).collect()))
    })
}

#[rstest]
#[case::default_folder_absent(&[], "", None)]
#[case::default_folder_found(&[("a.md", "Hi {{ $input }}")], "", None)]
#[case::explicit_folder_missing(&[], "prompts: ./elsewhere\n", Some(DiagCode::Parse))]
#[case::include_missing(&[("a.md", "{% include \"partials/x.md\" %}")], "", Some(DiagCode::Parse))]
#[case::folder_and_inline(&[("a.md", "Hi")], "", Some(DiagCode::PromptsBoth))]
#[case::step_file_without_step(&[("a.md", "Hi"), ("b.md", "Bye")], "", Some(DiagCode::UnusedPromptFile))]
fn prompts_folder(
    #[case] files: &'static [(&'static str, &'static str)],
    #[case] extra: &str,
    #[case] code: Option<DiagCode>,
) {
    let read = folder(files);
    let opts = LoadOptions { prompts: Some(read.as_ref()), ..LoadOptions::default() };
    let step = match code {
        Some(DiagCode::PromptsBoth) => "  a:\n    prompt: inline\n",
        _ if files.is_empty() => "  a:\n    prompt: inline\n",
        _ => "  a:\n",
    };
    let src = format!("{H}{extra}steps:\n{step}");
    let ds = validate(&src, &opts);
    match code {
        None => assert!(ds.is_empty(), "{}", common::show(&ds)),
        Some(c) => assert!(ds.iter().any(|d| d.code == c), "no {c:?}:\n{}", common::show(&ds)),
    }
}

/// A `type: classify` step: categories in order, `min_confidence` (default 0.6), and no
/// ask: classify never asks.
#[rstest]
#[case::cases_with_to("ready-classify.agent.yaml", &["charged_twice", "never_arrived", "damaged", "off_topic"], 0.6)]
#[case::bare("ready-classify-bare.agent.yaml", &["billing", "other"], 0.6)]
fn ready_classify_steps(#[case] file: &str, #[case] categories: &[&str], #[case] min_confidence: f64) {
    let l = common::load_file(&common::fixtures().join("valid").join(file))
        .unwrap_or_else(|e| panic!("{}", common::show(&e.diagnostics)));
    let p = &l.program;
    let agenz_model::Action::Ready(r) = &p.steps[&StepId::new("topic")].action else { panic!("topic is ready-made") };
    let agenz_model::Ready::Classify { categories: got, min_confidence: mc } = &r.kind else {
        panic!("topic is a classify step")
    };
    assert_eq!(got, categories);
    assert_eq!(*mc, min_confidence);
    let ValueExpr::Expr(from) = &r.from else { panic!("from is an expression") };
    assert_eq!(from.src, "$input");
    assert!(p.asks.is_empty());
}

/// `type: guard`: its result is `guard.verdict`, `safe` or `unsafe { kind }`.
#[test]
fn ready_guard_step() {
    let l = common::load_file(&common::fixtures().join("valid").join("ready-guard.agent.yaml"))
        .unwrap_or_else(|e| panic!("{}", common::show(&e.diagnostics)));
    let p = &l.program;
    let s = &p.steps[&StepId::new("screen")];
    assert!(matches!(&s.action, agenz_model::Action::Ready(r) if r.kind == agenz_model::Ready::Guard));
    assert_eq!(s.result_ty, Ty::Named("guard.verdict".into()));
    let verdict = p.types.sum("guard.verdict").expect("guard.verdict");
    assert_eq!(verdict.variants.keys().collect::<Vec<_>>(), ["safe", "unsafe"]);
    let kind = p.types.sum("guard.kind").expect("guard.kind");
    assert_eq!(kind.variants.keys().collect::<Vec<_>>(), ["injection", "abuse", "private_data"]);
}

/// `type: extract`: its result is the `returns:` record, and with `ask:` each required
/// top-level field has a free-text question.
#[test]
fn ready_extract_step() {
    let l = common::load_file(&common::fixtures().join("valid").join("ready-extract.agent.yaml"))
        .unwrap_or_else(|e| panic!("{}", common::show(&e.diagnostics)));
    let p = &l.program;
    let s = &p.steps[&StepId::new("s")];
    assert_eq!(s.result_ty, Ty::Named("OrderRef".into()));
    let agenz_model::Action::Ready(r) = &s.action else { panic!("s is ready-made") };
    let agenz_model::Ready::Extract { returns, asks, language } = &r.kind else { panic!("s is an extract step") };
    assert_eq!(returns, "OrderRef");
    assert_eq!(*language, None);
    let asks: Vec<(&str, &str)> = asks.iter().map(|(f, a)| (f.as_str(), a.as_str())).collect();
    assert_eq!(asks, [("order_id", "s.order_id")]);
    let a = &p.asks["s.order_id"];
    assert_eq!(a.site, AskSite::Ready);
    assert_eq!(a.question.src, "What is the order id?\n\n{{ $input }}");
    assert_eq!(a.choices, agenz_model::ChoiceSource::Text);
    assert!(!a.allow_other);
}

/// `type: reply` reads `$input` and its `using:` facts; `type: summarize` keeps `length:`.
#[rstest]
#[case::reply("ready-reply.agent.yaml", "reply", Some(&["$order", "$input"][..]), None)]
#[case::summarize("ready-summarize.agent.yaml", "summarize", None, Some(agenz_model::Length::Medium))]
fn ready_text_steps(
    #[case] file: &str,
    #[case] kind: &str,
    #[case] using: Option<&[&str]>,
    #[case] length: Option<agenz_model::Length>,
) {
    let l = common::load_file(&common::fixtures().join("valid").join(file))
        .unwrap_or_else(|e| panic!("{}", common::show(&e.diagnostics)));
    let s = &l.program.steps[&StepId::new("s")];
    assert_eq!(s.kind_name(), kind);
    assert_eq!(s.result_ty, Ty::String);
    let agenz_model::Action::Ready(r) = &s.action else { panic!("s is ready-made") };
    let ValueExpr::Expr(from) = &r.from else { panic!("from is an expression") };
    assert_eq!(from.src, "$input");
    match &r.kind {
        agenz_model::Ready::Reply { using: got } => {
            let got: Vec<&str> =
                got.iter().map(|v| if let ValueExpr::Expr(e) = v { e.src.as_str() } else { "?" }).collect();
            assert_eq!(Some(got.as_slice()), using);
        }
        agenz_model::Ready::Summarize { length: got } => assert_eq!(Some(*got), length),
        other => panic!("unexpected {other:?}"),
    }
}

/// `meta:` on a step: how confidence combines (default `min`) and extra fields.
#[rstest]
#[case::default("    prompt: hi\n", agenz_model::Combine::Min, &[])]
#[case::avg("    prompt: hi\n    meta: { confidence: avg }\n", agenz_model::Combine::Avg, &[])]
#[case::max("    prompt: hi\n    meta: { confidence: max }\n", agenz_model::Combine::Max, &[])]
#[case::expr_and_extra(
    "    prompt: hi\n    meta: { confidence: \"min([$input._meta.confidence, 0.5])\", source: crm }\n",
    agenz_model::Combine::Expr(agenz_model::ExprId(0)),
    &["source"]
)]
fn meta_settings(#[case] step: &str, #[case] want: agenz_model::Combine, #[case] extra: &[&str]) {
    let l = common::load_str(&format!("{H}steps:\n  a:\n{step}")).unwrap();
    let m = &l.program.steps[&StepId::new("a")].meta;
    match (&m.confidence, &want) {
        (agenz_model::Combine::Expr(_), agenz_model::Combine::Expr(_)) => {}
        (got, want) => assert_eq!(got, want),
    }
    assert_eq!(m.extra.keys().map(String::as_str).collect::<Vec<_>>(), extra);
}

/// What a step reads for its confidence: its prompt, `with:`, `from:` or action, plus
/// `$input` when it works on it by default. Not `match:` or `say:`.
#[rstest]
#[case::prompt(
    "  order:\n    prompt: find it\n  a:\n    prompt: \"Sum {{ $order }} for {{ $run.input }} and {{ $context.id }}\"\n    say: { user: \"{{ $missing_never }}\" }\n",
    &["order", "run.input", "context"]
)]
#[case::ready_default("  a:\n    type: summarize\n", &["input"])]
#[case::ready_from("  x:\n    prompt: hi\n  a:\n    type: summarize\n    from: $x\n", &["x"])]
#[case::return_record(
    "  x:\n    prompt: hi\n  y:\n    prompt: hi\n  a:\n    return: { total: \"$x + $y\" }\n",
    &["x", "y"]
)]
#[case::not_match(
    "  x:\n    prompt: hi\n  a:\n    prompt: hi\n    match: $x\n    next: { _: end }\n",
    &[]
)]
fn rated_reads(#[case] steps: &str, #[case] want: &[&str]) {
    let src = format!("{H}ask: {{ user: pause }}\nsteps:\n{steps}");
    let l = common::load_str(&src.replace("{{ $missing_never }}", "hi")).unwrap_or_else(|e| panic!("{e:?}"));
    let a = &l.program.steps[&StepId::new("a")];
    let mut got = a.rated_reads.clone();
    got.sort();
    let mut want: Vec<String> = want.iter().map(|s| s.to_string()).collect();
    want.sort();
    assert_eq!(got, want);
}
