//! The spec's two reference agents (conformance 47 and 48), loaded verbatim: A (support agent, prompts inline and
//! from `_system.md`) and B (research report, every prompt from a prompts folder).

mod common;

use agenz_loader::Loaded;
use agenz_model::{
    Action, AskSite, ChoiceSource, DiagCode, FieldType, Need, Next, Pick, Ready, StepId, StoreKind, Target, ToolRunner,
    Ty, ValueExpr, Wait,
};
use rstest::{fixture, rstest};
use serde_json::json;

fn load(file: &str) -> Loaded {
    let path = common::fixtures().join(file);
    common::load_file(&path).unwrap_or_else(|e| panic!("{file}:\n{}", common::show(&e.diagnostics)))
}

#[fixture]
fn support() -> Loaded {
    load("spec-a/support.agent.yaml")
}

#[fixture]
fn research() -> Loaded {
    load("spec-b/research-report.agent.yaml")
}

fn step<'a>(l: &'a Loaded, id: &str) -> &'a agenz_model::Step {
    &l.program.steps[&StepId::new(id)]
}

/// The parallel target leaving `from` (through any case), as (branches, join, may_write).
fn fork(l: &Loaded, from: &str) -> (Vec<String>, String, Vec<Vec<String>>) {
    let targets: Vec<&Target> = match &step(l, from).next {
        Next::To { target } => vec![target],
        Next::Cases { cases } => cases.iter().map(|c| &c.target).collect(),
        Next::Default { .. } => vec![],
    };
    targets
        .into_iter()
        .find_map(|t| match t {
            Target::Parallel { branches, join, may_write, .. } => Some((
                branches.iter().map(|b| b.as_str().to_string()).collect(),
                join.as_str().to_string(),
                may_write.clone(),
            )),
            _ => None,
        })
        .unwrap_or_else(|| panic!("`{from}` has no parallel target"))
}

#[rstest]
#[case::support("spec-a/support.agent.yaml", "topic", &["invoice", "history"], "refund", &[&["invoice"][..], &["history"]])]
#[case::research("spec-b/research-report.agent.yaml", "draft", &["fact_check", "style_check"], "review", &[&["fact_check"][..], &["style_check"]])]
fn joins(
    #[case] file: &str,
    #[case] from: &str,
    #[case] branches: &[&str],
    #[case] join: &str,
    #[case] may_write: &[&[&str]],
) {
    let l = load(file);
    let (b, j, w) = fork(&l, from);
    assert_eq!(b, branches);
    assert_eq!(j, join);
    let want: Vec<Vec<String>> = may_write.iter().map(|w| w.iter().map(|s| s.to_string()).collect()).collect();
    assert_eq!(w, want);
}

#[rstest]
#[case::support("spec-a/support.agent.yaml", &[("tags", DiagCode::FallthroughAfterBranch), ("send", DiagCode::FallthroughAfterBranch)])]
#[case::research("spec-b/research-report.agent.yaml", &[("publish", DiagCode::FallthroughAfterBranch)])]
fn warnings(#[case] file: &str, #[case] want: &[(&str, DiagCode)]) {
    let l = load(file);
    let got: Vec<(String, DiagCode)> = l.warnings.iter().map(|d| (d.path.clone(), d.code)).collect();
    let want: Vec<(String, DiagCode)> = want.iter().map(|(s, c)| (format!("steps.{s}"), *c)).collect();
    assert_eq!(got, want, "{}", common::show(&l.warnings));
}

#[rstest]
#[case::support("spec-a/support.agent.yaml", &[
    ("messages", "list"), ("tags", "set"), ("cost", "sum"), ("best_score", "max"),
    ("topic", "last"), ("refund", "last"), ("review", "last"), ("reply", "last"),
])]
#[case::research("spec-b/research-report.agent.yaml", &[
    ("findings", "list"), ("cost", "sum"), ("plan", "last"), ("draft", "last"),
    ("fact_check", "last"), ("style_check", "last"), ("editor", "last"), ("publish", "last"),
])]
fn state(#[case] file: &str, #[case] fields: &[(&str, &str)]) {
    let l = load(file);
    for (f, reducer) in fields {
        let ft = l.program.state.get(*f).unwrap_or_else(|| panic!("no state field `{f}`"));
        assert_eq!(serde_json::to_value(ft).unwrap()["reducer"], json!(reducer), "`{f}`");
    }
    // Steps saved nowhere else: no field for return or routing steps.
    for s in ["done", "published", "rejected", "review"] {
        if let Some(st) = l.program.steps.get(&StepId::new(s))
            && matches!(st.action, Action::Return { .. } | Action::Route)
        {
            assert!(!l.program.state.contains_key(s), "`{s}` should not be a state field");
        }
    }
}

#[rstest]
fn support_asks(support: Loaded) {
    let asks = &support.program.asks;
    assert_eq!(asks.keys().map(|k| k.as_str()).collect::<Vec<_>>(), ["confirm:issue_refund", "refund"]);

    let refund = &asks["refund"];
    assert_eq!(refund.site, AskSite::Step);
    assert_eq!(refund.people, ["billing_lead"]);
    assert_eq!(refund.need, Need::Any);
    assert_eq!(refund.choices, ChoiceSource::Type { name: "Refund".into() });
    assert_eq!(refund.pick, Pick::One);
    assert!(refund.allow_other);
    assert_eq!(refund.default, Some(json!("reject")));
    assert_eq!(refund.timeout.map(|d| d.as_millis() / 1000), Some(24 * 3600));
    assert_eq!(refund.result_ty, Ty::OrCustom(Box::new(Ty::Named("Refund".into()))));

    let confirm = &asks["confirm:issue_refund"];
    assert_eq!(confirm.site, AskSite::Confirm { tool: "issue_refund".into() });
    assert_eq!(confirm.people, ["admin"]);
    assert_eq!(confirm.choices, ChoiceSource::YesNo);
    assert!(confirm.question.src.contains("issue_refund"), "{}", confirm.question.src);
    assert_eq!(
        support.program.tools["issue_refund"].confirm.as_ref().map(|a| a.as_str()),
        Some("confirm:issue_refund")
    );
}

#[rstest]
fn support_declarations(support: Loaded) {
    let p = &support.program;
    // `model: x` is one model named `default` through openrouter.
    assert_eq!(p.models.keys().collect::<Vec<_>>(), ["default"]);
    assert_eq!(p.models["default"].gateway, "openrouter");
    assert_eq!(p.models["default"].retries, 2);
    assert_eq!(p.gateways.keys().collect::<Vec<_>>(), ["openrouter"]);
    assert_eq!(p.gateways["openrouter"].config.get("api_key"), Some(&json!("or-key")));

    // People: the channel kinds, and `{}` is the app.
    let kinds: Vec<(&str, &str)> = p.people.values().map(|h| (h.name.as_str(), h.channel.kind.as_str())).collect();
    assert_eq!(kinds, [("admin", "http"), ("billing_lead", "email"), ("customer", "app")]);
    assert!(p.people.values().all(|h| !h.implicit));

    // Tools: runners, and `$env` inside a template string resolves into `config` only.
    let runners: Vec<(&str, ToolRunner)> = p.tools.values().map(|t| (t.name.as_str(), t.runner)).collect();
    assert_eq!(
        runners,
        [
            ("lookup_invoice", ToolRunner::Command),
            ("issue_refund", ToolRunner::Http),
            ("search_docs", ToolRunner::Mcp),
            ("send_email", ToolRunner::App),
        ]
    );
    let refund_tool = &p.tools["issue_refund"];
    assert_eq!(refund_tool.config["headers"]["Authorization"], json!("Bearer secret-billing-token"));
    assert_eq!(refund_tool.config_src["headers"]["Authorization"], json!("Bearer {{ $env.BILLING_TOKEN }}"));
    let wire = serde_json::to_string(p).unwrap();
    assert!(!wire.contains("secret-billing-token"), "resolved secrets must not be serialized");

    assert_eq!(p.requirements.tools, ["send_email"]);
    assert_eq!(p.requirements.handlers, ["log_conversation"]);
    assert_eq!(p.requirements.people, ["customer"]);
    assert_eq!(p.checkpoints.as_ref().map(|c| c.store), Some(StoreKind::Sqlite));
}

#[rstest]
fn support_steps(support: Loaded) {
    // Classify: a ready-made step; the categories are the case names, in order.
    let Action::Ready(r) = &step(&support, "topic").action else { panic!("topic is a ready-made step") };
    let Ready::Classify { categories, min_confidence } = &r.kind else { panic!("topic is classify") };
    assert_eq!(categories, &["billing", "tech", "other"]);
    assert_eq!(*min_confidence, 0.7);
    let ValueExpr::Expr(from) = &r.from else { panic!("from is an expression") };
    assert_eq!(from.src, "$input");
    assert_eq!(r.model, "default");

    // Check rules: a type, then a condition on `$_`.
    let checks = &step(&support, "full_refund").checks;
    let rules: Vec<&str> = checks.iter().map(|c| c.rule.as_str()).collect();
    assert_eq!(rules, ["text", "number > 0"]);
    assert_eq!(checks[1].cond.as_ref().map(|c| c.src.as_str()), Some("$_ > 0"));

    // Loops: `review` sends the run back to `reply` while it has run fewer than three
    // times, then on to `log`.
    let reply = step(&support, "reply");
    let review = step(&support, "review");
    let targets: Vec<(&str, &Target)> = match &review.next {
        Next::Cases { cases } => cases.iter().map(|c| (c.label.as_str(), &c.target)).collect(),
        _ => panic!("review has cases"),
    };
    let to = |s: &str| Target::Step { step: StepId::new(s) };
    assert_eq!(targets, [("yes, _", &to("log")), ("no, yes", &to("reply")), ("no, no", &to("log"))]);

    // A step's own `system:` wins; other prompt steps get prompts/_system.md.
    let Action::Prompt(pa) = &reply.action else { panic!("reply is a prompt step") };
    let system = pa.system.as_ref().expect("reply has a system prompt");
    assert!(system.file.is_none() && system.src.starts_with("Be brief"), "{system:?}");
    assert!(pa.prompt.file.is_none(), "reply's prompt is inline");
    let Action::Prompt(review) = &step(&support, "review").action else { panic!("review is a prompt step") };
    assert_eq!(review.system.as_ref().and_then(|s| s.file.as_deref()), Some("prompts/_system.md"));

    // Reads drive waiting: `refund` reads both branches.
    assert_eq!(step(&support, "refund").reads, ["history", "invoice"]);
}

#[rstest]
fn research_prompts(research: Loaded) {
    for (s, file) in [
        ("plan", "plan.md"),
        ("research", "research.md"),
        ("draft", "draft.md"),
        ("fact_check", "fact_check.md"),
        ("style_check", "style_check.md"),
    ] {
        let Action::Prompt(pa) = &step(&research, s).action else { panic!("{s} is a prompt step") };
        assert_eq!(pa.prompt.file.as_deref(), Some(format!("prompts/{file}").as_str()), "{s}");
        assert_eq!(pa.system.as_ref().and_then(|t| t.file.as_deref()), Some("prompts/_system.md"), "{s}");
    }
    // `{% include %}` is expanded from the folder before compiling.
    let Action::Prompt(draft) = &step(&research, "draft").action else { unreachable!() };
    assert!(!draft.prompt.src.contains("{% include"), "{}", draft.prompt.src);
    let partial = std::fs::read_to_string(common::fixtures().join("spec-b/prompts/partials/report-format.md")).unwrap();
    assert!(draft.prompt.src.contains(partial.trim()), "{}", draft.prompt.src);
}

#[rstest]
fn research_flow(research: Loaded) {
    let p = &research.program;
    // Two models; `smart` falls back to `fast`; both default gateways are used.
    assert_eq!(p.models["smart"].gateway, "anthropic");
    assert_eq!(p.models["smart"].fallback, ["fast"]);
    assert_eq!(p.gateways.keys().collect::<Vec<_>>(), ["openrouter", "anthropic"]);

    // `research` saves into the `findings` list.
    assert_eq!(step(&research, "research").save.as_deref(), Some("findings"));
    assert_eq!(p.state["findings"], FieldType::List { of: Ty::Named("Finding".into()) });

    // The routing step matches a tuple; it waits for everything by default.
    let review = step(&research, "review");
    assert!(matches!(review.action, Action::Route));
    assert_eq!(review.wait, Wait::All);
    let labels: Vec<&str> = match &review.next {
        Next::Cases { cases } => cases.iter().map(|c| c.label.as_str()).collect(),
        _ => panic!("review has cases"),
    };
    assert_eq!(labels, ["yes, yes, _", "no, _, yes", "yes, no, yes", "_, _, no"]);

    // The editor's ask, with its timeout and default.
    let editor = &p.asks["editor"];
    assert_eq!(editor.people, ["editor"]);
    assert_eq!(editor.choices, ChoiceSource::Type { name: "EditorDecision".into() });
    assert_eq!(editor.default, Some(json!("reject")));
    assert_eq!(p.people["editor"].channel.kind, "slack");
    assert_eq!(p.people["editor"].channel.config["token"], json!("xoxb-test"));

    assert_eq!(p.requirements.tools, ["publish"]);
}

#[rstest]
#[case::support("spec-a/support.agent.yaml", &[
    "s_topic ==>|\"billing · parallel\"| s_invoice",
    "s_topic -. \"joins at\" .-> s_refund",
    "s_refund -->|\"partial\"| s_partial_refund",
    "s_review -->|\"no, yes\"| s_reply",
    "s_tags --> s_tips",
])]
#[case::research("spec-b/research-report.agent.yaml", &[
    "s_draft ==>|\"parallel\"| s_fact_check",
    "s_draft -. \"joins at\" .-> s_review",
    "s_review -->|\"no, _, yes\"| s_research",
    "s_published --> end_((end))",
])]
fn mermaid(#[case] file: &str, #[case] lines: &[&str]) {
    let g = agenz_loader::mermaid::graph(&load(file).program);
    for l in lines {
        assert!(g.lines().any(|x| x.trim() == *l), "missing `{l}` in:\n{g}");
    }
}
