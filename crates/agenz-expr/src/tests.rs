use std::borrow::Cow;

use agenz_model::{RecordTy, SumTy, Ty, TypeDef, TypeTable};
use indexmap::{IndexMap, IndexSet};
use rstest::rstest;
use serde_json::{Map, Value, json};

use super::*;

struct S {
    state: Map<String, Value>,
    input: Value,
    locals: Map<String, Value>,
}

impl Scope for S {
    fn field(&self, name: &str) -> Option<Cow<'_, Value>> {
        self.state.get(name).map(Cow::Borrowed)
    }
    fn input(&self) -> &Value {
        &self.input
    }
    fn run_id(&self) -> String {
        "r1".into()
    }
    fn steps(&self) -> u32 {
        4
    }
    fn caller(&self) -> Option<String> {
        Some("main".into())
    }
    fn visits(&self, step: &str) -> u32 {
        if step == "check" { 2 } else { 0 }
    }
    fn all_visits(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("check".into(), json!(2));
        m
    }
    fn env(&self, name: &str) -> Option<String> {
        (name == "REGION").then(|| "eu".to_string())
    }
    fn local(&self, name: &str) -> Option<Cow<'_, Value>> {
        self.locals.get(name).map(Cow::Borrowed)
    }
}

fn types() -> TypeTable {
    let mut defs = IndexMap::new();
    defs.insert(
        "Doc".to_string(),
        TypeDef::Record(RecordTy {
            fields: [("title".to_string(), Ty::String), ("score".to_string(), Ty::Number)].into_iter().collect(),
        }),
    );
    defs.insert(
        "Decision".to_string(),
        TypeDef::Sum(SumTy {
            variants: [
                ("Approve".to_string(), None),
                (
                    "Reject".to_string(),
                    Some(RecordTy { fields: [("reason".to_string(), Ty::String)].into_iter().collect() }),
                ),
            ]
            .into_iter()
            .collect(),
        }),
    );
    TypeTable { defs }
}

struct Fixture {
    types: TypeTable,
    state: IndexMap<String, Ty>,
    inputs: IndexMap<String, Ty>,
    steps: IndexSet<String>,
}

fn fixture() -> Fixture {
    let state: IndexMap<String, Ty> = [
        ("critique".to_string(), Ty::record([("pass".to_string(), Ty::Bool), ("notes".to_string(), Ty::String)])),
        ("docs".to_string(), Ty::list(Ty::Named("Doc".into()))),
        ("total".to_string(), Ty::Int),
        ("tier".to_string(), Ty::String),
        ("decision".to_string(), Ty::Named("Decision".into())),
        ("maybe".to_string(), Ty::optional(Ty::String)),
        ("blob".to_string(), Ty::Json),
        ("tags".to_string(), Ty::list(Ty::String)),
    ]
    .into_iter()
    .collect();
    let inputs: IndexMap<String, Ty> = [("message".to_string(), Ty::String)].into_iter().collect();
    let steps: IndexSet<String> = ["check".to_string(), "answer".to_string()].into_iter().collect();
    Fixture { types: types(), state, inputs, steps }
}

fn scope() -> S {
    let state = json!({
        "critique": {"pass": false, "notes": "no source"},
        "docs": [{"title": "a", "score": 0.5}, {"title": "b", "score": 0.9}],
        "total": 120,
        "tier": "gold",
        "decision": {"Reject": {"reason": "dup"}},
        "maybe": null,
        "blob": {"x": [1, 2, 3]},
        "tags": ["b", "a"],
    });
    S { state: state.as_object().unwrap().clone(), input: json!({"message": "refund order 123"}), locals: Map::new() }
}

fn run(src: &str) -> Value {
    let f = fixture();
    let env = TypeEnv::new(&f.types, &f.state, &f.inputs, &f.steps);
    let mut c = Compiler::new();
    let (id, _) = c.expr(src, &env).unwrap_or_else(|e| panic!("{src}: {e}"));
    let compiled = c.finish();
    compiled.eval(id, &scope()).unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn ty(src: &str) -> Result<Ty, ExprDiag> {
    let f = fixture();
    let env = TypeEnv::new(&f.types, &f.state, &f.inputs, &f.steps);
    check_expr(src, &env)
}

#[rstest]
#[case::and_short_circuits_false("$critique.pass && $run.visits.check < 3", json!(false))]
#[case::negated_and("!$critique.pass && $run.visits.check < 3", json!(true))]
#[case::comparison_and_membership(r#"$total > 100 && $tier in ["gold", "vip"]"#, json!(true))]
fn evaluates_spec_examples(#[case] src: &str, #[case] expected: Value) {
    assert_eq!(run(src), expected);
}

#[rstest]
#[case::int_addition("$total + 1", json!(121))]
#[case::int_division_truncates("$total / 7", json!(17))]
#[case::float_division("$total / 7.0 > 17.1", json!(true))]
#[case::modulo("$total % 7", json!(1))]
#[case::string_concat("'a' + 'b'", json!("ab"))]
#[case::contains("$input.message.contains('refund')", json!(true))]
#[case::starts_and_ends_with("$input.message.startsWith('ref') && $input.message.endsWith('123')", json!(true))]
#[case::regex_matches("$input.message.matches('[0-9]+')", json!(true))]
#[case::string_size("size($input.message)", json!(16))]
#[case::upper_ascii("$tier.upperAscii()", json!("GOLD"))]
#[case::join("$tags.join(',')", json!("b,a"))]
fn arithmetic_and_strings(#[case] src: &str, #[case] expected: Value) {
    assert_eq!(run(src), expected);
}

#[rstest]
#[case::all("$docs.all(d, d.score > 0.1)", json!(true))]
#[case::exists("$docs.exists(d, d.title == 'b')", json!(true))]
#[case::exists_one("$docs.exists_one(d, d.score > 0.4)", json!(false))]
#[case::map("$docs.map(d, d.title)", json!(["a", "b"]))]
#[case::filter_then_map("$docs.filter(d, d.score > 0.6).map(d, d.title)", json!(["b"]))]
#[case::map_with_filter("$docs.map(d, d.score > 0.6, d.title)", json!(["b"]))]
#[case::has("has($critique.notes)", json!(true))]
fn macros(#[case] src: &str, #[case] expected: Value) {
    assert_eq!(run(src), expected);
}

#[rstest]
#[case::null_field_falls_back("$maybe ?? 'none'", json!("none"))]
#[case::set_env_wins("$env.REGION ?? 'us'", json!("eu"))]
#[case::missing_env_falls_back("$env.MISSING ?? 'us'", json!("us"))]
#[case::null_equals_null("$maybe == null", json!(true))]
fn coalesce_and_optionals(#[case] src: &str, #[case] expected: Value) {
    assert_eq!(run(src), expected);
}

#[rstest]
#[case::id("$run.id", json!("r1"))]
#[case::steps("$run.steps", json!(4))]
#[case::caller("$run.caller", json!("main"))]
#[case::unvisited_step("$run.visits.answer", json!(0))]
fn run_metadata(#[case] src: &str, #[case] expected: Value) {
    assert_eq!(run(src), expected);
}

#[rstest]
#[case::matching_variant(r#"is($decision, "Reject")"#, json!(true))]
#[case::other_variant(r#"is($decision, "Approve")"#, json!(false))]
fn sum_types(#[case] src: &str, #[case] expected: Value) {
    assert_eq!(run(src), expected);
}

#[test]
fn payload_needs_narrowing() {
    let f = fixture();
    let mut env = TypeEnv::new(&f.types, &f.state, &f.inputs, &f.steps);
    let e = check_expr("$decision.reason", &env).unwrap_err();
    assert!(e.message.contains("only available inside a `match` case"), "{}", e.message);
    env.narrowed.insert("decision".into(), "Reject".into());
    let mut c = Compiler::new();
    let (id, t) = c.expr("$decision.reason", &env).unwrap();
    assert_eq!(t, Ty::String);
    assert_eq!(c.finish().eval(id, &scope()).unwrap(), json!("dup"));
}

/// `kind: None` means the expression must be rejected, whatever the diagnostic kind.
#[rstest]
#[case::unknown_state_field("$nope", Some(DiagKind::UnknownField))]
#[case::unknown_record_field("$critique.missing", Some(DiagKind::UnknownField))]
#[case::unknown_step("$run.visits.nostep", Some(DiagKind::UnknownStep))]
#[case::int_plus_string("$total + 'x'", Some(DiagKind::TypeMismatch))]
#[case::string_in_and("$tier && true", Some(DiagKind::TypeMismatch))]
#[case::bare_identifier("nope", None)]
#[case::unknown_function("unknownfn(1)", None)]
#[case::invalid_regex_literal("$tier.matches('[')", None)]
#[case::unknown_sum_variant(r#"is($decision, "Maybe")"#, None)]
fn type_errors(#[case] src: &str, #[case] kind: Option<DiagKind>) {
    let e = ty(src).unwrap_err();
    if let Some(kind) = kind {
        assert_eq!(e.kind, kind);
    }
}

#[rstest]
#[case::json_arithmetic_stays_json("$blob.x[0] + 1", Ty::Json)]
#[case::list_index_then_field("$docs[0].title", Ty::String)]
#[case::conditional("$total > 1 ? 'a' : 'b'", Ty::String)]
fn infers_types(#[case] src: &str, #[case] expected: Ty) {
    assert_eq!(ty(src).unwrap(), expected);
}

#[test]
fn runtime_errors() {
    let f = fixture();
    let env = TypeEnv::new(&f.types, &f.state, &f.inputs, &f.steps);
    let mut c = Compiler::new();
    let (a, _) = c.expr("$total / 0", &env).unwrap();
    let (b, _) = c.expr("$docs[5]", &env).unwrap();
    let (d, _) = c.expr("false && $total / 0 > 1", &env).unwrap();
    let compiled = c.finish();
    assert_eq!(compiled.eval(a, &scope()).unwrap_err(), agenz_model::EvalError::DivisionByZero);
    assert!(matches!(compiled.eval(b, &scope()).unwrap_err(), agenz_model::EvalError::Index { .. }));
    assert_eq!(compiled.eval(d, &scope()).unwrap(), json!(false));
}

#[rstest]
#[case::duration_compare("duration('90s') > duration('1m')", json!(true))]
#[case::timestamp_plus_duration("string(timestamp('2026-01-01T00:00:00Z') + duration('1h'))", json!("2026-01-01T01:00:00Z"))]
#[case::timestamp_difference(
    "timestamp('2026-01-02T00:00:00Z') - timestamp('2026-01-01T00:00:00Z') == duration('1d')",
    json!(true)
)]
fn durations_and_timestamps(#[case] src: &str, #[case] expected: Value) {
    assert_eq!(run(src), expected);
}

#[rstest]
#[case::bullet_filter(
    "Answer {{ $input.message }} using:\n{{ $docs | bullet }}",
    "Answer refund order 123 using:\n- {\"score\":0.5,\"title\":\"a\"}\n- {\"score\":0.9,\"title\":\"b\"}"
)]
#[case::default_and_json_filter(
    "{{ $critique }} / {{ $total }} / {{ $tags | json }}",
    "{\"notes\":\"no source\",\"pass\":false} / 120 / [\"b\",\"a\"]"
)]
#[case::yaml_filter("{{ $critique | yaml }}", "notes: no source\npass: false")]
#[case::for_loop_and_env("{% for d in $docs %}{{ d.title }};{% endfor %} {{ $env.REGION }}", "a;b; eu")]
fn templates_render(#[case] src: &str, #[case] expected: &str) {
    let f = fixture();
    let env = TypeEnv::new(&f.types, &f.state, &f.inputs, &f.steps);
    let mut c = Compiler::new();
    let t = c.template(src, &env).unwrap();
    let compiled = c.finish();
    assert_eq!(compiled.render(t, &scope()).unwrap(), expected);
}

/// `kind: None` means the template must be rejected, whatever the diagnostic kind.
#[rstest]
#[case::unknown_state_field("{{ $nope }}", Some(DiagKind::UnknownField))]
#[case::unknown_input_field("{{ $input.nope }}", Some(DiagKind::UnknownField))]
#[case::bare_identifier("{{ bare }}", None)]
#[case::unclosed_tag("{{ $x ", None)]
fn template_errors(#[case] src: &str, #[case] kind: Option<DiagKind>) {
    let f = fixture();
    let env = TypeEnv::new(&f.types, &f.state, &f.inputs, &f.steps);
    let mut c = Compiler::new();
    let e = c.template(src, &env).unwrap_err();
    if let Some(kind) = kind {
        assert_eq!(e.kind, kind);
    }
}

#[test]
fn locals_shadow_state() {
    let f = fixture();
    let mut env = TypeEnv::new(&f.types, &f.state, &f.inputs, &f.steps);
    env.locals.insert("doc".into(), Ty::Named("Doc".into()));
    let mut c = Compiler::new();
    let (id, t) = c.expr("$doc.title", &env).unwrap();
    assert_eq!(t, Ty::String);
    let mut s = scope();
    s.locals.insert("doc".into(), json!({"title": "z", "score": 1}));
    assert_eq!(c.finish().eval(id, &s).unwrap(), json!("z"));
}

#[rstest]
#[case::bare_ref("$a", true)]
#[case::ref_in_text("hello $name", true)]
#[case::dollar_amount("costs $5", false)]
#[case::escaped_dollar("costs $$x", false)]
#[case::ask_call("ask(\"q\", X)", true)]
#[case::plain_text("plain", false)]
fn expression_text_rule(#[case] src: &str, #[case] expected: bool) {
    assert_eq!(is_expression_text(src), expected);
}

#[test]
fn unset_fields_are_undefined_in_templates() {
    let f = fixture();
    let env = TypeEnv::new(&f.types, &f.state, &f.inputs, &f.steps);
    let mut c = Compiler::new();
    let guarded = c.template("draft{% if $critique %}: fix {{ $critique.notes }}{% endif %}", &env).unwrap();
    let defined = c.template("{{ 'yes' if $critique is defined else 'no' }}", &env).unwrap();
    let printed = c.template("{{ $critique.notes }}", &env).unwrap();
    let compiled = c.finish();
    let mut s = scope();
    assert_eq!(compiled.render(guarded, &s).unwrap(), "draft: fix no source");
    s.state.remove("critique");
    assert_eq!(compiled.render(guarded, &s).unwrap(), "draft");
    assert_eq!(compiled.render(defined, &s).unwrap(), "no");
    match compiled.render(printed, &s) {
        Err(EvalError::Missing(m)) => assert!(m.contains("$critique"), "{m}"),
        other => panic!("{other:?}"),
    }
}
