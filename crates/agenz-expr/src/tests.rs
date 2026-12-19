use std::borrow::Cow;

use agenz_model::{EvalError, RecordTy, SumTy, Ty, TypeDef, TypeTable};
use indexmap::{IndexMap, IndexSet};
use rstest::rstest;
use serde_json::{Map, Value, json};

use super::*;

struct S {
    state: Map<String, Value>,
    input: Value,
    run_input: Value,
    context: Value,
    locals: Map<String, Value>,
}

impl Scope for S {
    fn field(&self, name: &str) -> Option<Cow<'_, Value>> {
        self.state.get(name).map(Cow::Borrowed)
    }
    fn input(&self) -> &Value {
        &self.input
    }
    fn run_input(&self) -> &Value {
        &self.run_input
    }
    fn context(&self) -> &Value {
        &self.context
    }
    fn run_id(&self) -> String {
        "r1".into()
    }
    fn steps(&self) -> u32 {
        4
    }
    fn runs(&self, step: &str) -> u32 {
        if step == "reply" { 2 } else { 0 }
    }
    fn all_runs(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("reply".into(), json!(2));
        m
    }
    fn env(&self, name: &str) -> Option<String> {
        (name == "REGION").then(|| "eu".to_string())
    }
    fn local(&self, name: &str) -> Option<Cow<'_, Value>> {
        self.locals.get(name).map(Cow::Borrowed)
    }
    fn meta(&self, root: &str) -> Value {
        match root {
            "review" => json!({"confidence": 0.3, "source": "crm"}),
            "input" => json!({"confidence": 0.9}),
            _ => json!({"confidence": 1.0}),
        }
    }
}

fn record(fields: &[(&str, Ty)]) -> RecordTy {
    RecordTy { fields: fields.iter().map(|(k, t)| (k.to_string(), t.clone())).collect() }
}

fn types() -> TypeTable {
    let mut defs = IndexMap::new();
    defs.insert("Doc".to_string(), TypeDef::Record(record(&[("title", Ty::String), ("score", Ty::Number)])));
    defs.insert(
        "Refund".to_string(),
        TypeDef::Sum(SumTy {
            variants: [
                ("approve".to_string(), None),
                ("partial".to_string(), Some(record(&[("amount", Ty::Number)]))),
                ("reject".to_string(), Some(record(&[("reason", Ty::String)]))),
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
    steps: IndexSet<String>,
}

fn fixture() -> Fixture {
    let state: IndexMap<String, Ty> = [
        ("review".to_string(), Ty::record([("ok".to_string(), Ty::Bool), ("notes".to_string(), Ty::String)])),
        ("docs".to_string(), Ty::list(Ty::Named("Doc".into()))),
        ("total".to_string(), Ty::Int),
        ("tier".to_string(), Ty::String),
        ("refund".to_string(), Ty::Named("Refund".into())),
        ("other_refund".to_string(), Ty::Named("Refund".into())),
        ("unit_refund".to_string(), Ty::Named("Refund".into())),
        ("maybe".to_string(), Ty::optional(Ty::String)),
        ("blob".to_string(), Ty::Json),
        ("tags".to_string(), Ty::list(Ty::String)),
        ("unset".to_string(), Ty::String),
        ("unset_review".to_string(), Ty::record([("ok".to_string(), Ty::Bool)])),
        ("gaps".to_string(), Ty::list(Ty::String)),
        ("null_review".to_string(), Ty::record([("ok".to_string(), Ty::Bool), ("notes".to_string(), Ty::String)])),
        ("null_docs".to_string(), Ty::list(Ty::Named("Doc".into()))),
        ("null_refund".to_string(), Ty::Named("Refund".into())),
    ]
    .into_iter()
    .collect();
    let steps: IndexSet<String> = ["reply".to_string(), "answer".to_string()].into_iter().collect();
    Fixture { types: types(), state, steps }
}

fn scope() -> S {
    let state = json!({
        "review": {"ok": false, "notes": "no source"},
        "docs": [{"title": "a", "score": 0.5}, {"title": "b", "score": 0.9}],
        "total": 120,
        "tier": "gold",
        "refund": {"partial": {"amount": 40}},
        "other_refund": {"reject": {"reason": "dup"}},
        "unit_refund": "approve",
        "maybe": null,
        "blob": {"x": [1, 2, 3]},
        "tags": ["b", "a"],
        "gaps": ["why?"],
        // Declared fields the engine reports as null before anything writes them.
        "null_review": null,
        "null_docs": null,
        "null_refund": null,
    });
    S {
        state: state.as_object().unwrap().clone(),
        input: json!("refund order 123"),
        run_input: json!("I was charged twice"),
        context: json!({"customer_id": "c-9", "email": "a@b.c"}),
        locals: Map::new(),
    }
}

fn run(src: &str) -> Value {
    let f = fixture();
    let env = TypeEnv::new(&f.types, &f.state, &f.steps);
    let mut c = Compiler::new();
    let (id, _) = c.expr(src, &env).unwrap_or_else(|e| panic!("{src}: {e}"));
    let compiled = c.finish();
    compiled.eval(id, &scope()).unwrap_or_else(|e| panic!("{src}: {e}"))
}

fn ty(src: &str) -> Result<Ty, ExprDiag> {
    let f = fixture();
    let env = TypeEnv::new(&f.types, &f.state, &f.steps);
    check_expr(src, &env)
}

fn render(src: &str) -> String {
    let f = fixture();
    let env = TypeEnv::new(&f.types, &f.state, &f.steps);
    let mut c = Compiler::new();
    let t = c.template(src, &env).unwrap_or_else(|e| panic!("{src}: {e}"));
    c.finish().render(t, &scope()).unwrap_or_else(|e| panic!("{src}: {e}"))
}

#[rstest]
#[case::symbols("!$review.ok && $run.runs.reply < 3", json!(true))]
#[case::words("not $review.ok and $run.runs.reply < 3", json!(true))]
#[case::word_not_negates_comparison("not $total == 120", json!(false))]
#[case::word_or("$review.ok or $tier == 'gold'", json!(true))]
#[case::comparison_and_membership(r#"$total > 100 and $tier in ["gold", "vip"]"#, json!(true))]
fn conditions(#[case] src: &str, #[case] expected: Value) {
    assert_eq!(run(src), expected);
}

#[rstest]
#[case::int_addition("$total + 1", json!(121))]
#[case::int_division_truncates("$total / 7", json!(17))]
#[case::float_division("$total / 7.0 > 17.1", json!(true))]
#[case::modulo("$total % 7", json!(1))]
#[case::string_concat("'a' + 'b'", json!("ab"))]
#[case::contains_method("$input.contains('refund')", json!(true))]
#[case::contains_function("contains($input, 'refund')", json!(true))]
#[case::contains_in_list("contains($tags, 'a')", json!(true))]
#[case::list_contains_method("$tags.contains('z')", json!(false))]
#[case::starts_with_function("startsWith($input, 'ref') and $input.endsWith('123')", json!(true))]
#[case::regex_matches("$input.matches('[0-9]+')", json!(true))]
#[case::regex_matches_function("matches($input, '^refund')", json!(true))]
#[case::string_size("size($input)", json!(16))]
#[case::list_size("size($tags)", json!(2))]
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
fn macros(#[case] src: &str, #[case] expected: Value) {
    assert_eq!(run(src), expected);
}

// D-68: an unset field and a key the app did not pass read as null; `has`,
// `first_of` and `??` never fail.
#[rstest]
#[case::has_present_field("has($review.notes)", json!(true))]
#[case::has_context_key("has($context.email)", json!(true))]
#[case::has_missing_context_key("has($context.phone)", json!(false))]
#[case::has_unset_field("has($unset)", json!(false))]
#[case::has_null_field("has($maybe)", json!(false))]
#[case::has_path_into_unset("has($unset_review.ok)", json!(false))]
#[case::has_missing_json_path("has($blob.y.z)", json!(false))]
#[case::has_guards_a_path("has($null_review) and $null_review.ok", json!(false))]
#[case::unset_field_is_null("$unset", json!(null))]
#[case::null_field_is_null("$null_review", json!(null))]
#[case::missing_context_key_is_null("$context.phone", json!(null))]
#[case::first_of_skips_null("first_of($unset, $maybe, $tier)", json!("gold"))]
#[case::first_of_skips_missing_path("first_of($unset_review.ok, $gaps)", json!(["why?"]))]
#[case::first_of_all_null("first_of($unset, $maybe)", json!(null))]
#[case::coalesce("$maybe ?? 'none'", json!("none"))]
#[case::coalesce_missing_path("$null_review.notes ?? 'none'", json!("none"))]
#[case::env_set("$env.REGION ?? 'us'", json!("eu"))]
#[case::env_missing_is_null("$env.MISSING ?? 'us'", json!("us"))]
#[case::null_equals_null("$maybe == null", json!(true))]
#[case::size_of_unset("size($unset)", json!(0))]
#[case::size_of_null_field("size($null_docs)", json!(0))]
#[case::unset_choice_is_not_picked("$null_refund.approve", json!(false))]
#[case::unset_choice_payload_is_null("$null_refund.partial", json!(null))]
fn missing_values_read_as_null(#[case] src: &str, #[case] expected: Value) {
    assert_eq!(run(src), expected);
}

// D-68: reading a key a value does not have, or any key of null or of a non-object,
// is a step error naming the path.
#[rstest]
#[case::path_into_unset("$unset_review.ok", "`$unset_review.ok`: `unset_review` is not set")]
#[case::path_into_null_field("$null_review.notes", "`$null_review.notes`: `null_review` is not set")]
#[case::missing_key("$blob.y", "`$blob.y`: `blob` has no `y`")]
#[case::key_of_a_list("$blob.x.y", "`$blob.x.y`: `blob.x` is list, which has no fields")]
#[case::index_into_null("$null_docs[0]", "`$null_docs[0]`: `null_docs` is not set")]
#[case::through_a_missing_context_key("$context.phone.area", "`$context.phone.area`: `context.phone` is not set")]
#[case::fields_of_another_choice("$refund.reject.reason", "`$refund.reject.reason`: `refund.reject` is not set")]
#[case::in_a_condition("not $unset_review.ok", "`$unset_review.ok`")]
#[case::macro_variable("$blob.x.exists(v, v.a == 1)", "`v.a`: `v` is int, which has no fields")]
fn missing_paths_are_errors(#[case] src: &str, #[case] message: &str) {
    let f = fixture();
    let env = TypeEnv::new(&f.types, &f.state, &f.steps);
    let mut c = Compiler::new();
    let (id, _) = c.expr(src, &env).unwrap_or_else(|e| panic!("{src}: {e}"));
    match c.finish().eval(id, &scope()) {
        Err(EvalError::Missing(m)) => assert!(m.contains(message), "{src}: {m}"),
        other => panic!("{src}: expected a missing-path error, got {other:?}"),
    }
}

#[rstest]
#[case::id("$run.id", json!("r1"))]
#[case::steps("$run.steps", json!(4))]
#[case::runs_of_step("$run.runs.reply", json!(2))]
#[case::step_not_run("$run.runs.answer", json!(0))]
#[case::input_is_text("$input", json!("refund order 123"))]
#[case::run_input_is_what_the_user_typed("$run.input", json!("I was charged twice"))]
#[case::context_path("$context.customer_id", json!("c-9"))]
fn references(#[case] src: &str, #[case] expected: Value) {
    assert_eq!(run(src), expected);
}

#[rstest]
#[case::picked_choice_is_its_fields("$refund.partial", json!({"amount": 40}))]
#[case::picked_choice_field("$refund.partial.amount", json!(40))]
#[case::other_choice_is_null("$refund.reject", json!(null))]
#[case::choice_as_condition("$refund.partial and $refund.partial.amount > 10", json!(true))]
#[case::other_choice_as_condition("not $refund.reject", json!(true))]
#[case::unit_choice_picked("$unit_refund.approve", json!(true))]
#[case::unit_choice_not_picked("$refund.approve", json!(false))]
#[case::unit_choice_compare_text("$unit_refund == 'approve'", json!(true))]
#[case::is_function(r#"is($other_refund, "reject")"#, json!(true))]
fn choices(#[case] src: &str, #[case] expected: Value) {
    assert_eq!(run(src), expected);
}

/// `kind: None` means the expression must be rejected, whatever the diagnostic kind.
#[rstest]
#[case::unknown_state_field("$nope", Some(DiagKind::UnknownField))]
#[case::unknown_record_field("$review.missing", Some(DiagKind::TypeMismatch))]
#[case::unknown_choice("$refund.maybe", Some(DiagKind::TypeMismatch))]
#[case::field_of_unit_choice("$refund.approve.x", Some(DiagKind::TypeMismatch))]
#[case::unknown_step("$run.runs.nostep", Some(DiagKind::UnknownStep))]
#[case::int_plus_string("$total + 'x'", Some(DiagKind::TypeMismatch))]
#[case::text_as_condition("$tier and true", Some(DiagKind::TypeMismatch))]
#[case::field_of_text("$input.nope", Some(DiagKind::TypeMismatch))]
#[case::bare_identifier("nope", None)]
#[case::unknown_function("unknownfn(1)", None)]
#[case::invalid_regex_literal("$tier.matches('[')", None)]
#[case::unknown_choice_in_is(r#"is($refund, "maybe")"#, None)]
#[case::first_of_without_values("first_of()", None)]
#[case::dangling_word_operator("$review.ok and", None)]
fn type_errors(#[case] src: &str, #[case] kind: Option<DiagKind>) {
    let e = ty(src).unwrap_err();
    if let Some(kind) = kind {
        assert_eq!(e.kind, kind, "{src}: {}", e.message);
    }
}

#[rstest]
#[case::json_arithmetic_stays_json("$blob.x[0] + 1", Ty::Json)]
#[case::list_index_then_field("$docs[0].title", Ty::String)]
#[case::conditional("$total > 1 ? 'a' : 'b'", Ty::String)]
#[case::input("$input", Ty::String)]
#[case::run_input("$run.input", Ty::String)]
#[case::context("$context.anything.at.all", Ty::Json)]
#[case::unit_choice("$refund.approve", Ty::Bool)]
#[case::choice_fields("$refund.partial", Ty::optional(Ty::record([("amount".to_string(), Ty::Number)])))]
#[case::choice_field("$refund.partial.amount", Ty::Number)]
#[case::first_of_lists("first_of($gaps, $tags)", Ty::optional(Ty::list(Ty::String)))]
#[case::has("has($context.email)", Ty::Bool)]
fn infers_types(#[case] src: &str, #[case] expected: Ty) {
    assert_eq!(ty(src).unwrap(), expected);
}

/// `$input` type-checks as the type the loader gives the step's input.
#[rstest]
#[case::record_field("$input.order_id", Ty::record([("order_id".to_string(), Ty::String)]), Ok(Ty::String))]
#[case::record_unknown_field("$input.nope", Ty::record([("order_id".to_string(), Ty::String)]), Err(DiagKind::TypeMismatch))]
#[case::untyped_anything("$input.any.path", Ty::Json, Ok(Ty::Json))]
#[case::run_input_stays_text("$run.input", Ty::Json, Ok(Ty::String))]
fn input_has_the_step_input_type(#[case] src: &str, #[case] input: Ty, #[case] expected: Result<Ty, DiagKind>) {
    let f = fixture();
    let mut env = TypeEnv::new(&f.types, &f.state, &f.steps);
    env.input = input;
    assert_eq!(check_expr(src, &env).map_err(|e| e.kind), expected);
}

#[test]
fn runtime_errors() {
    let f = fixture();
    let env = TypeEnv::new(&f.types, &f.state, &f.steps);
    let mut c = Compiler::new();
    let (a, _) = c.expr("$total / 0", &env).unwrap();
    let (b, _) = c.expr("$docs[5]", &env).unwrap();
    let (d, _) = c.expr("false and $total / 0 > 1", &env).unwrap();
    let compiled = c.finish();
    assert_eq!(compiled.eval(a, &scope()).unwrap_err(), EvalError::DivisionByZero);
    assert!(matches!(compiled.eval(b, &scope()).unwrap_err(), EvalError::Index { .. }));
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
    "Answer {{ $input }} using:\n{{ $docs | bullet }}",
    "Answer refund order 123 using:\n- {\"score\":0.5,\"title\":\"a\"}\n- {\"score\":0.9,\"title\":\"b\"}"
)]
#[case::compact_json(
    "{{ $review }} / {{ $total }} / {{ $tags | json }}",
    "{\"notes\":\"no source\",\"ok\":false} / 120 / [\"b\",\"a\"]"
)]
#[case::yaml_filter("{{ $review | yaml }}", "notes: no source\nok: false")]
#[case::for_loop_and_env("{% for d in $docs %}{{ d.title }};{% endfor %} {{ $env.REGION }}", "a;b; eu")]
#[case::size_function("{{ size($docs) }} docs, {{ size($input) }} chars", "2 docs, 16 chars")]
#[case::truncate_filter("{{ $input | truncate(6) }}", "refun…")]
#[case::run_input("You said: {{ $run.input }}", "You said: I was charged twice")]
#[case::truncate_short_text("{{ $tier | truncate(10) }}", "gold")]
#[case::unset_prints_empty("[{{ $unset }}][{{ $context.phone }}][{{ $maybe }}]", "[][][]")]
#[case::if_on_missing("{% if $unset %}x{% else %}none{% endif %}", "none")]
#[case::word_operators("{% if $review and not $review.ok %}fix: {{ $review.notes }}{% endif %}", "fix: no source")]
#[case::has_function("{% if has($context.email) %}mail{% endif %}{% if has($unset) %}!{% endif %}", "mail")]
#[case::first_of_loop("{% for q in first_of($unset_review.ok, $gaps) %}- {{ q }}{% endfor %}", "- why?")]
#[case::payload_choice("{% if $refund.partial %}{{ $refund.partial.amount }}{% endif %}", "40")]
#[case::other_payload_choice("{% if $refund.reject %}no{% else %}[{{ $refund.reject }}]{% endif %}", "[]")]
#[case::picked_payload_printed("{{ $refund.partial }}", "{\"amount\":40}")]
#[case::missing_path_in_if("{% if $blob.y.z %}x{% else %}none{% endif %}", "none")]
#[case::has_on_missing_path("{% if has($blob.y.z) %}x{% endif %}{% if has($blob.x) %}ok{% endif %}", "ok")]
#[case::first_of_skips_missing("{{ first_of($blob.y, $tier) }}", "gold")]
#[case::unit_choice_picked("{% if $unit_refund.approve %}yes{% endif %}", "yes")]
#[case::unit_choice_not_picked("{% if $refund.approve %}yes{% else %}no{% endif %}", "no")]
#[case::unit_choice_value("{{ $unit_refund }}", "approve")]
#[case::choice_compare("{% if $unit_refund == 'approve' %}ok{% endif %}", "ok")]
#[case::run_metadata("{{ $run.id }}:{{ $run.runs.reply }}", "r1:2")]
#[case::null_field_prints_empty("[{{ $null_review }}][{{ $null_docs }}]", "[][]")]
#[case::if_on_null_field("{% if $null_review %}x{% else %}none{% endif %}", "none")]
#[case::if_on_path_into_null("{% if $null_review.ok %}x{% else %}none{% endif %}", "none")]
#[case::for_over_null_field("[{% for d in $null_docs %}{{ d.title }}{% endfor %}]", "[]")]
#[case::truncate_null_field("[{{ $null_review | truncate(5) }}]", "[]")]
#[case::size_of_null_field("{{ size($null_docs) }}", "0")]
#[case::choice_of_null_field("{% if $null_refund.partial %}x{% else %}none{% endif %}", "none")]
fn templates_render(#[case] src: &str, #[case] expected: &str) {
    assert_eq!(render(src), expected);
}

// D-68 in templates: printing a missing path (or passing it to a filter) is an error
// naming it.
#[rstest]
#[case::path_into_unset("{{ $unset_review.ok }}", "`$unset_review.ok`: `unset_review` is not set")]
#[case::missing_key("[{{ $blob.y }}]", "`$blob.y`: `blob` has no `y`")]
#[case::fields_of_another_choice(
    "{{ $refund.reject.reason }}",
    "`$refund.reject.reason`: `refund.reject` was not picked"
)]
#[case::through_a_filter("{{ $blob.y | truncate(3) }}", "`$blob.y`")]
#[case::through_size("{{ size($blob.y) }}", "`$blob.y`")]
fn template_missing_paths_are_errors(#[case] src: &str, #[case] message: &str) {
    let f = fixture();
    let env = TypeEnv::new(&f.types, &f.state, &f.steps);
    let mut c = Compiler::new();
    let t = c.template(src, &env).unwrap_or_else(|e| panic!("{src}: {e}"));
    match c.finish().render(t, &scope()) {
        Err(EvalError::Missing(m)) => assert!(m.contains(message), "{src}: {m}"),
        other => panic!("{src}: expected a missing-path error, got {other:?}"),
    }
}

/// `kind: None` means the template must be rejected, whatever the diagnostic kind.
#[rstest]
#[case::unknown_state_field("{{ $nope }}", Some(DiagKind::UnknownField))]
#[case::unknown_record_field("{{ $review.nope }}", Some(DiagKind::TypeMismatch))]
#[case::unknown_choice("{% if $refund.maybe %}{% endif %}", Some(DiagKind::TypeMismatch))]
#[case::bare_identifier("{{ bare }}", None)]
#[case::unclosed_tag("{{ $x ", None)]
fn template_errors(#[case] src: &str, #[case] kind: Option<DiagKind>) {
    let f = fixture();
    let env = TypeEnv::new(&f.types, &f.state, &f.steps);
    let mut c = Compiler::new();
    let e = c.template(src, &env).unwrap_err();
    if let Some(kind) = kind {
        assert_eq!(e.kind, kind);
    }
}

#[test]
fn missing_env_var_in_template_is_an_error() {
    let f = fixture();
    let env = TypeEnv::new(&f.types, &f.state, &f.steps);
    let mut c = Compiler::new();
    let t = c.template("Bearer {{ $env.TOKEN }}", &env).unwrap();
    assert_eq!(c.template_env_vars(t), ["TOKEN".to_string()]);
    match c.finish().render(t, &scope()) {
        Err(EvalError::Missing(m)) => assert!(m.contains("TOKEN"), "{m}"),
        other => panic!("{other:?}"),
    }
}

#[test]
fn roots_are_reported() {
    let f = fixture();
    let env = TypeEnv::new(&f.types, &f.state, &f.steps);
    let mut c = Compiler::new();
    let (e, _) = c.expr("first_of($gaps, $tags) != null and has($context.email)", &env).unwrap();
    let t = c.template("{% for d in $docs %}{{ d }}{% endfor %}{{ $review.notes }}", &env).unwrap();
    assert_eq!(c.expr_roots(e).into_iter().collect::<Vec<_>>(), ["gaps", "tags", "context"]);
    assert_eq!(c.template_roots(t), ["docs".to_string(), "review".to_string()]);
    let compiled = c.finish();
    assert_eq!(compiled.template_roots(t), ["docs".to_string(), "review".to_string()]);
}

#[test]
fn locals_shadow_state() {
    let f = fixture();
    let mut env = TypeEnv::new(&f.types, &f.state, &f.steps);
    env.locals.insert("_".into(), Ty::Named("Doc".into()));
    let mut c = Compiler::new();
    let (id, t) = c.expr("$_.title", &env).unwrap();
    assert_eq!(t, Ty::String);
    let mut s = scope();
    s.locals.insert("_".into(), json!({"title": "z", "score": 1}));
    assert_eq!(c.finish().eval(id, &s).unwrap(), json!("z"));
}

#[rstest]
#[case::bare_ref("$a", true)]
#[case::ref_in_text("hello $name", true)]
#[case::dollar_amount("costs $5", false)]
#[case::escaped_dollar("costs $$x", false)]
#[case::inline_ask("ask.admin(\"q\", X)", true)]
#[case::ref_in_template_only("hi {{ $name }}", false)]
#[case::plain_text("plain", false)]
fn expression_text_rule(#[case] src: &str, #[case] expected: bool) {
    assert_eq!(is_expression_text(src), expected);
}

#[rstest]
#[case::confidence("$review._meta.confidence", json!(0.3))]
#[case::through_a_path("$review.notes._meta.confidence", json!(0.3))]
#[case::other_field("$review._meta.source", json!("crm"))]
#[case::input("$input._meta.confidence", json!(0.9))]
#[case::run_input("$run.input._meta.confidence", json!(1.0))]
#[case::context("$context.email._meta.confidence", json!(1.0))]
#[case::compared("$review._meta.confidence >= 0.5", json!(false))]
#[case::whole("$review._meta", json!({"confidence": 0.3, "source": "crm"}))]
fn meta_reads(#[case] src: &str, #[case] expected: Value) {
    assert_eq!(run(src), expected);
}

#[rstest]
#[case::confidence_is_a_number("$review._meta.confidence + 1", true)]
#[case::other_fields_untyped("$review._meta.source == 'crm'", true)]
#[case::confidence_has_no_fields("$review._meta.confidence.x", false)]
fn meta_types(#[case] src: &str, #[case] ok: bool) {
    assert_eq!(ty(src).is_ok(), ok, "{src}: {:?}", ty(src));
}

#[rstest]
#[case::min("min([0.4, 0.9])", json!(0.4))]
#[case::max("max([0.4, 0.9])", json!(0.9))]
#[case::avg("avg([0.5, 1.0])", json!(0.75))]
#[case::of_metas("min([$review._meta.confidence, $input._meta.confidence])", json!(0.3))]
#[case::ints("max([1, 3, 2])", json!(3))]
fn list_helpers(#[case] src: &str, #[case] expected: Value) {
    assert_eq!(run(src), expected);
}

#[rstest]
#[case::empty("avg([])", "empty list")]
fn list_helpers_fail(#[case] src: &str, #[case] msg: &str) {
    let f = fixture();
    let env = TypeEnv::new(&f.types, &f.state, &f.steps);
    let mut c = Compiler::new();
    let (id, _) = c.expr(src, &env).unwrap();
    let e = c.finish().eval(id, &scope()).unwrap_err();
    assert!(e.to_string().contains(msg), "{e}");
}

#[rstest]
#[case::text_list("min(['a', 'b'])")]
#[case::not_a_list("max(3)")]
fn list_helpers_type_errors(#[case] src: &str) {
    assert!(ty(src).is_err(), "{src}");
}

#[rstest]
#[case::confidence("{{ $review._meta.confidence }}", "0.3")]
#[case::other("{{ $review._meta.source }}", "crm")]
#[case::input("{{ $input._meta.confidence }}", "0.9")]
#[case::value_has_no_meta("{{ $review }}", r#"{"notes":"no source","ok":false}"#)]
fn meta_in_template(#[case] src: &str, #[case] expected: &str) {
    assert_eq!(render(src), expected);
}
