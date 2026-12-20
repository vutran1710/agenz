//! Steps: their actions, results, asks, values and `next:`.
//!
//! Pass 1 ([`shape`]) finds each step's action, result type and `save:` field without
//! compiling anything, so the state can be inferred. Pass 2 ([`Pass2::step`]) compiles
//! every expression and template against the state and builds the [`Step`].

use agenz_expr::ask::{AskCall, AskChoices, NAMED_ARGS, extract_asks};
use agenz_expr::{Compiler, TypeEnv};
use agenz_model::{
    Action, AskAction, AskDecl, AskId, AskSite, Case, Check, ChoiceSource, Combine, DEFAULT_MAX_TOOL_ROUNDS, DiagCode,
    Dur, ExprRef, FieldType, MatchOn, MetaSpec, ModelDecl, Need, Next, OnError, Pattern, PersonDecl, PersonTool, Pick,
    PromptAction, ReadyKind, RecordTy, RunAction, SayHook, Span, Step, StepId, SumTy, Target, TemplateRef, ToolAction,
    ToolDecl, Ty, TypeDef, TypeTable, ValueExpr, Wait,
};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Value};

use crate::diags::{Diags, join};
use crate::prompts::{Prompts, SYSTEM};
use crate::types::type_word;
use crate::util::{did_you_mean, dur, expect_map, get_str, get_u32, map_form, names, person_words, word, yes_no};
use crate::yaml::{Node, NodeKind};

mod ready;

/// One entry of `steps:`.
pub(crate) struct StepSrc<'n> {
    pub id: String,
    pub span: Span,
    pub node: &'n Node,
    pub path: String,
}

/// What a step does, found in pass 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Act {
    /// `prompt:` written in the step.
    Prompt,
    /// No action; its text comes from `prompts:`.
    PromptFromFile,
    Tool,
    Ask,
    Run,
    Return,
    Route,
    /// `type: <kind>`: a ready-made step.
    Ready(ReadyKind),
    /// Reported; the step is skipped.
    Invalid,
}

const ACTIONS: &[&str] = &["prompt", "tool", "ask", "run", "return"];
const COMMON: &[&str] = &[
    "next",
    "split",
    "match",
    "save",
    "wait",
    "check",
    "timeout",
    "on_error",
    "say",
    "say_before",
    "meta",
    "max_runs",
    "on_max",
];
const PROMPT_KEYS: &[&str] = &["system", "model", "tools", "max_tool_rounds", "on_max_tool_rounds", "returns"];
/// The `classify:` action, replaced by `type: classify` in 0.2.0.
const REMOVED_CLASSIFY: &str = "the `classify:` action was replaced by `type: classify` in 0.2.0: categories are \
     names only (descriptions and `unsure:` are gone), and it reads `from:` (default `$input`)";
const ASK_KEYS: &[&str] = &["question", "choices", "pick", "min", "max", "allow_other", "default", "need"];
const VALUE_KEYS: &[&str] = &["with"];
const READY_KEYS: &[&str] = &["type", "from", "using", "language", "length"];

fn all_step_keys() -> Vec<&'static str> {
    let mut v: Vec<&str> = vec![];
    for group in [ACTIONS, COMMON, PROMPT_KEYS, ASK_KEYS, VALUE_KEYS, READY_KEYS, &["min_confidence"]] {
        for k in group {
            if !v.contains(k) {
                v.push(k);
            }
        }
    }
    v
}

fn keys_for(act: Act) -> Vec<&'static str> {
    let mut v: Vec<&str> = COMMON.to_vec();
    match act {
        Act::Prompt | Act::PromptFromFile => v.extend(PROMPT_KEYS),
        Act::Tool | Act::Run => v.extend(VALUE_KEYS),
        Act::Ask => v.extend(ASK_KEYS),
        Act::Ready(k) => {
            v.retain(|c| *c != "match" || k != ReadyKind::Classify);
            v.extend(ready::keys(k));
        }
        Act::Return | Act::Route | Act::Invalid => {}
    }
    v
}

fn act_name(act: Act) -> &'static str {
    match act {
        Act::Prompt | Act::PromptFromFile => "prompt",
        Act::Tool => "tool",
        Act::Ask => "ask",
        Act::Run => "run",
        Act::Return => "return",
        Act::Route => "routing",
        Act::Ready(k) => k.as_str(),
        Act::Invalid => "invalid",
    }
}

/// An ask's options, shared by `ask:` steps and inline asks.
#[derive(Clone, Debug)]
pub(crate) struct AskShape {
    pub people: Vec<String>,
    pub need: Need,
    pub choices: ChoiceSource,
    pub pick: Pick,
    pub min: u32,
    pub max: Option<u32>,
    pub allow_other: bool,
    pub timeout: Option<Dur>,
    pub default: Option<Value>,
    pub choice_ty: Ty,
    pub answer_ty: Ty,
    pub result_ty: Ty,
}

/// Pass 1 result for one step.
pub(crate) struct Shape {
    pub act: Act,
    pub result_ty: Ty,
    pub save: Option<String>,
    pub ask: Option<AskShape>,
    /// `type: classify`: the categories (the `next:` case names).
    pub categories: Option<IndexMap<String, Option<String>>>,
}

/// Everything pass 1 needs.
pub(crate) struct Decls<'a> {
    pub types: &'a TypeTable,
    pub people: &'a IndexMap<String, PersonDecl>,
    pub prompts: &'a Prompts,
}

/// Pass 1: the step's action, result type and save field.
pub(crate) fn shape(s: &StepSrc, dc: &Decls, d: &mut Diags) -> Shape {
    let invalid = Shape { act: Act::Invalid, result_ty: Ty::Json, save: None, ask: None, categories: None };
    let n = s.node;
    let Some(entries) = n.as_map() else {
        if n.is_null() {
            if dc.prompts.has(&s.id) {
                return Shape {
                    act: Act::PromptFromFile,
                    result_ty: Ty::String,
                    save: Some(s.id.clone()),
                    ask: None,
                    categories: None,
                };
            }
            d.push(DiagCode::StepKind, &s.path, Some(s.span), no_action_msg(&s.id, dc.prompts));
        } else {
            d.at(DiagCode::Parse, &s.path, n, format!("a step is a mapping of its fields, found {}", n.kind_name()));
        }
        return invalid;
    };
    let all = all_step_keys();
    if let Some(c) = n.get("classify") {
        d.at(DiagCode::Parse, &join(&s.path, "classify"), c, REMOVED_CLASSIFY);
        return invalid;
    }
    for (k, span, _) in entries {
        if !all.contains(&k.as_str()) {
            let hint = match k.as_str() {
                "set" => " (steps change state only through `save:`)".to_string(),
                "message" => format!(
                    ": `message:` is gone, the message goes with the person: {}",
                    map_form("say", n.get("say").unwrap_or(&Node { kind: NodeKind::Null, span: *span }))
                ),
                "for_each" | "as" | "max_parallel" => {
                    " (a step runs once: return a list to work on many items, e.g. `returns: list of Finding`)"
                        .to_string()
                }
                _ => did_you_mean(k, &all),
            };
            d.push(DiagCode::Parse, &join(&s.path, k), Some(*span), format!("unknown key `{k}`{hint}"));
        }
    }
    let actions: Vec<&str> = ACTIONS.iter().copied().filter(|a| n.get(a).is_some()).collect();
    let act = if let Some(t) = n.get("type") {
        let Some(kind) = ready::kind_of(s, t, d) else { return invalid };
        if !ready::check_keys(s, kind, &all, d) {
            return invalid;
        }
        Act::Ready(kind)
    } else {
        match actions.as_slice() {
            [] => {
                if dc.prompts.has(&s.id) {
                    Act::PromptFromFile
                } else if n.get("match").is_some() || n.get("say").is_some() || n.get("say_before").is_some() {
                    Act::Route
                } else {
                    d.push(DiagCode::StepKind, &s.path, Some(s.span), no_action_msg(&s.id, dc.prompts));
                    return invalid;
                }
            }
            [one] => match *one {
                "prompt" => Act::Prompt,
                "tool" => Act::Tool,
                "ask" => Act::Ask,
                "run" => Act::Run,
                _ => Act::Return,
            },
            [a, b, ..] => {
                d.at(
                    DiagCode::StepKind,
                    &s.path,
                    n.get(b).unwrap_or(n),
                    format!(
                        "step `{}` has two actions, `{a}` and `{b}`; a step does one thing, so split it into two steps",
                        s.id
                    ),
                );
                return invalid;
            }
        }
    };
    // Keys that belong to another kind of step (a ready-made step checked its own).
    let allowed = keys_for(act);
    for (k, span, _) in entries {
        if !matches!(act, Act::Ready(_))
            && all.contains(&k.as_str())
            && !ACTIONS.contains(&k.as_str())
            && !allowed.contains(&k.as_str())
        {
            d.push(
                DiagCode::Parse,
                &join(&s.path, k),
                Some(*span),
                format!("`{k}` is not used by {} steps", act_name(act)),
            );
        }
    }
    let mut out = Shape { act, result_ty: Ty::Json, save: None, ask: None, categories: None };
    match act {
        Act::Prompt | Act::PromptFromFile => {
            out.result_ty = match n.get("returns") {
                Some(r) => type_word(r, &join(&s.path, "returns"), dc.types, d).unwrap_or(Ty::Json),
                None => Ty::String,
            };
        }
        Act::Tool | Act::Run => out.result_ty = Ty::Json,
        Act::Ask => {
            out.ask = step_ask(s, dc, d);
            out.result_ty = out.ask.as_ref().map(|a| a.result_ty.clone()).unwrap_or(Ty::Json);
        }
        Act::Ready(kind) => ready::shape(&mut out, s, kind, dc, d),
        Act::Return | Act::Route => out.result_ty = Ty::Null,
        Act::Invalid => {}
    }
    let has_result = !matches!(act, Act::Return | Act::Route);
    match n.get("save") {
        Some(v) => match v.as_str() {
            _ if !has_result => d.at(
                DiagCode::Parse,
                &join(&s.path, "save"),
                v,
                format!("a {} step has no result to save", act_name(act)),
            ),
            Some(f) if agenz_model::ids::is_ident(f) => {
                if agenz_model::RESERVED_NAMES.contains(&f) {
                    d.at(
                        DiagCode::ReservedName,
                        &join(&s.path, "save"),
                        v,
                        format!("`{f}` is a reserved name; save under another name"),
                    );
                } else {
                    out.save = Some(f.to_string());
                }
            }
            _ => d.at(DiagCode::Parse, &join(&s.path, "save"), v, "`save` is a field name (letters, digits, `_`)"),
        },
        None if has_result => out.save = Some(s.id.clone()),
        None => {}
    }
    out
}

fn no_action_msg(id: &str, prompts: &Prompts) -> String {
    format!(
        "step `{id}` has no action: give it one (`prompt:`, `tool:`, `ask:`, `run:` or `return:`), make it a \
         ready-made step (`type: classify`, ...), add its text as `{}`, or add `match:` to make it a routing step",
        prompts.place(id)
    )
}

/// The synthetic type of a classify step's categories.
pub(crate) fn categories_type(step: &str) -> String {
    format!("{step}.categories")
}

/// The type of a pick-many answer: `{ picked: [...], other: text? }`.
fn many_ty(choice: &Ty, allow_other: bool) -> Ty {
    let mut fields = vec![("picked".to_string(), Ty::list(choice.clone()))];
    if allow_other {
        fields.push((agenz_model::ask::OTHER.to_string(), Ty::optional(Ty::String)));
    }
    Ty::record(fields)
}

/// Answer and result types of an ask.
fn ask_types(choice_ty: &Ty, pick: Pick, allow_other: bool, people: &[String], need: Need) -> (Ty, Ty) {
    let answer = match (pick, allow_other) {
        (Pick::One, false) => choice_ty.clone(),
        (Pick::One, true) => Ty::OrCustom(Box::new(choice_ty.clone())),
        (Pick::Many, _) => many_ty(choice_ty, allow_other),
    };
    let result = if need == Need::All && people.len() > 1 {
        Ty::record(people.iter().map(|p| (p.clone(), answer.clone())))
    } else {
        answer.clone()
    };
    (answer, result)
}

/// The people of `ask:` / `confirm:`, checked against the `ask:` block.
pub(crate) fn people_of(
    list: &[(String, Span)],
    path: &str,
    people: &IndexMap<String, PersonDecl>,
    d: &mut Diags,
) -> Vec<String> {
    let known: Vec<String> = people.keys().cloned().collect();
    let mut out = vec![];
    for (p, span) in list {
        if !people.contains_key(p) {
            let hint = if people.values().any(|x| x.implicit) {
                " (declare people under a top-level `ask:` block; without one, the only person is `user`)".to_string()
            } else {
                did_you_mean(p, &known)
            };
            d.push(DiagCode::UnknownPerson, path, Some(*span), format!("no person named `{p}` in `ask:`{hint}"));
        } else if out.contains(p) {
            d.push(DiagCode::AskOptions, path, Some(*span), format!("`{p}` is listed twice"));
        } else {
            out.push(p.clone());
        }
    }
    out
}

/// `choices:` of an `ask:` step: a choice type's name, or `yes/no`.
fn step_choices(node: &Node, path: &str, types: &TypeTable, d: &mut Diags) -> Option<(ChoiceSource, Ty)> {
    if node.as_str().map(str::trim) == Some("yes/no") {
        return Some((ChoiceSource::YesNo, Ty::Bool));
    }
    if node.as_seq().is_some() {
        d.at(
            DiagCode::TypeMismatch,
            path,
            node,
            "`choices` is a type name or `yes/no`: define the choices under `types:` (`Decision: one of [a, b]`)",
        );
        return None;
    }
    let t = type_word(node, path, types, d)?;
    choice_source_of(&t, node, path, types, d)
}

fn choice_source_of(t: &Ty, node: &Node, path: &str, types: &TypeTable, d: &mut Diags) -> Option<(ChoiceSource, Ty)> {
    match t {
        Ty::Bool => Some((ChoiceSource::YesNo, Ty::Bool)),
        Ty::Named(n) if types.sum(n).is_some() => Some((ChoiceSource::Type { name: n.clone() }, t.clone())),
        other => {
            d.at(
                DiagCode::TypeMismatch,
                path,
                node,
                format!("`choices` must name a `one of` type or be `yes/no`, not {}", word(other)),
            );
            None
        }
    }
}

/// Raw ask options before checking.
struct AskOpts<'n> {
    pick: Option<(String, &'n Node)>,
    min: Option<(i64, &'n Node)>,
    max: Option<(i64, &'n Node)>,
    allow_other: bool,
    timeout: Option<Dur>,
    default: Option<(Value, &'n Node)>,
}

/// Check the options and build the shape.
#[allow(clippy::too_many_arguments)]
fn finish_ask(
    people: Vec<String>,
    need: Need,
    choices: ChoiceSource,
    choice_ty: Ty,
    o: AskOpts,
    path: &str,
    at: &Node,
    types: &TypeTable,
    d: &mut Diags,
) -> AskShape {
    let pick = match o.pick.as_ref().map(|(p, n)| (p.as_str(), *n)) {
        None | Some(("one", _)) => Pick::One,
        Some(("many", _)) => Pick::Many,
        Some((other, n)) => {
            d.at(DiagCode::Parse, &join(path, "pick"), n, format!("`pick` is `one` or `many`, not `{other}`"));
            Pick::One
        }
    };
    let mut min = 1u32;
    let mut max = None;
    for (key, v) in [("min", &o.min), ("max", &o.max)] {
        let Some((n, node)) = v else { continue };
        if pick != Pick::Many {
            d.at(DiagCode::AskOptions, &join(path, key), node, format!("`{key}` is only used with `pick: many`"));
            continue;
        }
        if *n < 0 || *n > u32::MAX as i64 {
            d.at(DiagCode::AskOptions, &join(path, key), node, format!("`{key}` must be 0 or more"));
            continue;
        }
        if key == "min" {
            min = *n as u32;
        } else {
            max = Some(*n as u32);
        }
    }
    if let (Some(mx), Some((_, node))) = (max, &o.max) {
        if mx == 0 {
            d.at(DiagCode::AskOptions, &join(path, "max"), node, "`max` must be at least 1");
        } else if mx < min {
            d.at(DiagCode::AskOptions, &join(path, "max"), node, format!("`max` ({mx}) is less than `min` ({min})"));
        }
    }
    if let ChoiceSource::Type { name } = &choices
        && let Some(sum) = types.sum(name)
        && pick == Pick::Many
        && (min as usize) > sum.variants.len() + usize::from(o.allow_other)
        && let Some((_, node)) = &o.min
    {
        d.at(
            DiagCode::AskOptions,
            &join(path, "min"),
            node,
            format!("`min` ({min}) is more than the {} choices of {name}", sum.variants.len()),
        );
    }
    let (answer_ty, result_ty) = ask_types(&choice_ty, pick, o.allow_other, &people, need);
    let default = match o.default {
        None => None,
        Some((v, node)) => match default_answer(v, &choices, &choice_ty, &answer_ty, pick, o.allow_other, types) {
            Ok(v) => Some(v),
            Err(m) => {
                d.at(DiagCode::AskOptions, &join(path, "default"), node, m);
                None
            }
        },
    };
    let _ = at;
    AskShape {
        people,
        need,
        choices,
        pick,
        min,
        max,
        allow_other: o.allow_other,
        timeout: o.timeout,
        default,
        choice_ty,
        answer_ty,
        result_ty,
    }
}

/// `default:` must be a valid answer. A choice's name alone is accepted even for a
/// choice with fields (its fields are then empty).
fn default_answer(
    v: Value,
    choices: &ChoiceSource,
    choice_ty: &Ty,
    answer_ty: &Ty,
    pick: Pick,
    allow_other: bool,
    types: &TypeTable,
) -> Result<Value, String> {
    let one = |v: Value| -> Result<Value, String> {
        match (choices, &v) {
            (ChoiceSource::YesNo, Value::String(s)) if s == "yes" => Ok(Value::Bool(true)),
            (ChoiceSource::YesNo, Value::String(s)) if s == "no" => Ok(Value::Bool(false)),
            (ChoiceSource::YesNo, Value::Bool(_)) => Ok(v),
            (ChoiceSource::YesNo, _) => Err(format!("`default` must be yes or no, not {v}")),
            (ChoiceSource::Type { name }, Value::String(s)) => {
                let sum = types.sum(name).ok_or("unknown choice type")?;
                if sum.variants.contains_key(s) {
                    Ok(v)
                } else {
                    Err(format!(
                        "`default` must be a choice of {name} ({}), not `{s}`",
                        sum.variants.keys().cloned().collect::<Vec<_>>().join(", ")
                    ))
                }
            }
            (ChoiceSource::Type { .. }, _) => {
                types.conform(choice_ty, v).map_err(|e| format!("`default` is not a valid answer: {e}"))
            }
            (ChoiceSource::Expr { .. }, _) => Ok(v),
            (ChoiceSource::Text, Value::String(_)) => Ok(v),
            (ChoiceSource::Text, _) => Err(format!("`default` must be text, not {v}")),
        }
    };
    match pick {
        Pick::One => {
            if allow_other
                && let Value::Object(o) = &v
                && o.len() == 1
                && o.contains_key(agenz_model::ask::OTHER)
            {
                return types.conform(answer_ty, v).map_err(|e| format!("`default` is not a valid answer: {e}"));
            }
            one(v)
        }
        Pick::Many => match v {
            Value::Array(items) => {
                let picked = items.into_iter().map(one).collect::<Result<Vec<_>, _>>()?;
                let mut m = Map::new();
                m.insert("picked".into(), Value::Array(picked));
                Ok(Value::Object(m))
            }
            Value::Object(_) => {
                types.conform(answer_ty, v).map_err(|e| format!("`default` is not a valid answer: {e}"))
            }
            other => {
                let picked = one(other)?;
                let mut m = Map::new();
                m.insert("picked".into(), Value::Array(vec![picked]));
                Ok(Value::Object(m))
            }
        },
    }
}

/// A `say:` step: one declared person, and a `message` that is text.
/// An `ask:` step's options.
fn step_ask(s: &StepSrc, dc: &Decls, d: &mut Diags) -> Option<AskShape> {
    let n = s.node;
    let who = n.get("ask").expect("an ask step");
    let ask_path = join(&s.path, "ask");
    if let Some(q) = n.get("question") {
        let m = format!("`question:` is gone: the question goes with the person, {}", map_form("ask", who));
        d.at(DiagCode::AskOptions, &join(&s.path, "question"), q, m);
    }
    let wrong = format!("an ask names each person with their question: {}", map_form("ask", who));
    let words = person_words(who, &ask_path, DiagCode::AskOptions, &wrong, d)?;
    let list: Vec<(String, Span)> = words.iter().map(|(p, sp, _)| (p.clone(), *sp)).collect();
    let people = people_of(&list, &ask_path, dc.people, d);
    let need = match get_str(n, "need", &s.path, d).as_deref() {
        None | Some("any") => Need::Any,
        Some("all") => Need::All,
        Some(other) => {
            d.at(
                DiagCode::AskOptions,
                &join(&s.path, "need"),
                n.get("need").unwrap_or(n),
                format!("`need` is `any` or `all`, not `{other}`"),
            );
            Need::Any
        }
    };
    if n.get("need").is_some() && list.len() < 2 {
        d.at(
            DiagCode::AskOptions,
            &join(&s.path, "need"),
            n.get("need").unwrap_or(n),
            "`need` is for asking several people: `ask: { a: \"…\", b: \"…\" }`",
        );
    }
    let Some(c) = n.get("choices") else {
        d.at(
            DiagCode::AskOptions,
            &s.path,
            who,
            "an `ask:` step needs `choices`: a `one of` type's name or `yes/no` (set `allow_other: true` to also take free text)",
        );
        return None;
    };
    let (choices, choice_ty) = step_choices(c, &join(&s.path, "choices"), dc.types, d)?;
    let int = |key: &str, d: &mut Diags| -> Option<(i64, &Node)> {
        let v = n.get(key)?;
        match v.kind {
            NodeKind::Int(i) => Some((i, v)),
            _ => {
                d.at(DiagCode::AskOptions, &join(&s.path, key), v, format!("`{key}` must be a whole number"));
                None
            }
        }
    };
    let allow_other = match n.get("allow_other") {
        None => false,
        Some(v) => match yes_no(v) {
            Some(b) => b,
            None => {
                d.at(DiagCode::AskOptions, &join(&s.path, "allow_other"), v, "`allow_other` must be true or false");
                false
            }
        },
    };
    let o = AskOpts {
        pick: n.get("pick").map(|p| (p.scalar_text().unwrap_or_default(), p)),
        min: int("min", d),
        max: int("max", d),
        allow_other,
        timeout: n.get("timeout").and_then(|t| dur(t, &join(&s.path, "timeout"), d)),
        default: n.get("default").map(|v| (v.to_json(), v)),
    };
    Some(finish_ask(people, need, choices, choice_ty, o, &s.path, n, dc.types, d))
}

// ---------------------------------------------------------------------------------
// Pass 2

/// What pass 2 compiles against, and what it fills in.
pub(crate) struct Pass2<'a, 's> {
    pub d: &'a mut Diags<'s>,
    pub c: &'a mut Compiler,
    pub env: TypeEnv<'a>,
    pub types: &'a TypeTable,
    pub state: &'a IndexMap<String, FieldType>,
    pub step_ids: &'a [String],
    pub people: &'a IndexMap<String, PersonDecl>,
    pub tools: &'a IndexMap<String, ToolDecl>,
    pub models: &'a IndexMap<String, ModelDecl>,
    pub prompts: &'a mut Prompts,
    pub asks: &'a mut IndexMap<AskId, AskDecl>,
    pub handlers: &'a mut Vec<String>,
    /// Fields the current step reads (before running / in `match:`).
    reads: IndexSet<String>,
    match_reads: IndexSet<String>,
    in_match: bool,
    /// Names bound locally while compiling (not state reads).
    locals: Vec<String>,
    /// The current step reads `$input`.
    reads_input: bool,
    /// Compiling the step's action: roots read now count toward its confidence.
    rating: bool,
    /// The roots whose confidence counts (`Step::rated_reads`).
    rated: IndexSet<String>,
    /// The current step's result type: what `$output` reads as once the action is done.
    out_ty: Option<Ty>,
    /// Compiling an inline ask's arguments: asked before the action, so no `$output`.
    in_ask_args: bool,
    /// Inline asks found so far in the current step: their placeholders
    /// (`$__ask0`, `$__ask1`, ...) are numbered across all of the step's values.
    asks_in_step: usize,
}

/// Per-step reads, for `UnresolvableRead` and `JoinInput`.
pub(crate) struct Reads {
    pub before: IndexSet<String>,
    pub in_match: IndexSet<String>,
    /// The step reads `$input`, written or implicit (a ready-made step's `from:` default,
    /// a tool's `with:` default).
    pub input: bool,
}

impl<'a, 's> Pass2<'a, 's> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        d: &'a mut Diags<'s>,
        c: &'a mut Compiler,
        env: TypeEnv<'a>,
        types: &'a TypeTable,
        state: &'a IndexMap<String, FieldType>,
        step_ids: &'a [String],
        people: &'a IndexMap<String, PersonDecl>,
        tools: &'a IndexMap<String, ToolDecl>,
        models: &'a IndexMap<String, ModelDecl>,
        prompts: &'a mut Prompts,
        asks: &'a mut IndexMap<AskId, AskDecl>,
        handlers: &'a mut Vec<String>,
    ) -> Self {
        Pass2 {
            d,
            c,
            env,
            types,
            state,
            step_ids,
            people,
            tools,
            models,
            prompts,
            asks,
            handlers,
            reads: IndexSet::new(),
            match_reads: IndexSet::new(),
            in_match: false,
            locals: vec![],
            reads_input: false,
            rating: false,
            rated: IndexSet::new(),
            out_ty: None,
            in_ask_args: false,
            asks_in_step: 0,
        }
    }

    /// A record written in the file may not set `_meta`: the engine does.
    fn no_meta_key(&mut self, node: &Node, path: &str) {
        if let Some(m) = node.get("_meta") {
            self.d.at(
                DiagCode::ReservedField,
                &join(path, "_meta"),
                m,
                "`_meta` is set by the engine; use `meta:` on the step",
            );
        }
    }

    /// `meta:`: `confidence` (`min`, `max`, `avg` or an expression) and extra fields.
    fn meta_spec(&mut self, n: &Node, path: &str, id: &str) -> Option<MetaSpec> {
        const BAD: &str = "`meta.confidence` is `min`, `max`, `avg` or an expression giving a number from 0 to 1";
        let Some(m) = n.get("meta") else { return Some(MetaSpec::default()) };
        let mpath = join(path, "meta");
        let Some(entries) = m.as_map() else {
            self.d.at(DiagCode::Parse, &mpath, m, "`meta` is a map: `{ confidence: min, source: crm }`");
            return None;
        };
        let mut spec = MetaSpec::default();
        let mut ok = true;
        // Evaluated after the action, like `match:`: it may read the step's own result.
        let was = std::mem::replace(&mut self.in_match, true);
        for (k, _, v) in entries {
            let kpath = join(&mpath, k);
            if k == "confidence" {
                match v.as_str() {
                    Some("min") => spec.confidence = Combine::Min,
                    Some("max") => spec.confidence = Combine::Max,
                    Some("avg") => spec.confidence = Combine::Avg,
                    _ => match self.value(v, &kpath, id, "meta.confidence") {
                        Some((ValueExpr::Expr(e), t))
                            if matches!(t.strip_optional(), Ty::Int | Ty::Number | Ty::Json) =>
                        {
                            spec.confidence = Combine::Expr(e.id)
                        }
                        Some((ValueExpr::Literal { value }, _))
                            if value.as_f64().is_some_and(|c| (0.0..=1.0).contains(&c)) =>
                        {
                            spec.confidence = Combine::Fixed(value.as_f64().unwrap_or(1.0))
                        }
                        Some(_) => {
                            self.d.at(DiagCode::InvalidMeta, &kpath, v, BAD);
                            ok = false;
                        }
                        None => ok = false,
                    },
                }
            } else {
                match self.value(v, &kpath, id, &format!("meta.{k}")) {
                    Some((ve, _)) => {
                        spec.extra.insert(k.clone(), ve);
                    }
                    None => ok = false,
                }
            }
        }
        self.in_match = was;
        ok.then_some(spec)
    }

    /// Bind `$output` (the step's result) where values are read after the action.
    fn sync_output(&mut self) {
        match (&self.out_ty, self.in_match && !self.in_ask_args) {
            (Some(t), true) => {
                self.env.locals.insert("output".into(), t.clone());
            }
            _ => {
                self.env.locals.shift_remove("output");
            }
        }
    }

    fn note_roots(&mut self, roots: impl IntoIterator<Item = String>) {
        for r in roots {
            if r == "input" && !self.locals.contains(&r) {
                self.reads_input = true;
            }
            if self.rating && !self.locals.contains(&r) {
                let rated = match r.as_str() {
                    "input" | "context" => Some(r.clone()),
                    "run" => Some("run.input".to_string()),
                    f if self.state.contains_key(f) => Some(r.clone()),
                    _ => None,
                };
                if let Some(x) = rated {
                    self.rated.insert(x);
                }
            }
            if self.locals.contains(&r) || !self.state.contains_key(&r) {
                continue;
            }
            if self.in_match {
                self.match_reads.insert(r);
            } else {
                self.reads.insert(r);
            }
        }
    }

    /// Compile a template; `file` is where its text came from.
    pub fn template(&mut self, text: &str, node: &Node, path: &str, file: Option<&str>) -> Option<TemplateRef> {
        self.sync_output();
        match self.c.template(text, &self.env) {
            Ok(id) => {
                let roots: Vec<String> = self.c.template_roots(id).to_vec();
                self.note_roots(roots);
                Some(TemplateRef { id, src: text.to_string(), file: file.map(str::to_string) })
            }
            Err(e) => {
                match file {
                    Some(f) => self.d.expr_in_file(path, node, f, text, &e),
                    None => self.d.expr(path, node, text, &e),
                }
                None
            }
        }
    }

    /// Compile an expression (no inline asks).
    fn expr(&mut self, text: &str, node: &Node, path: &str) -> Option<ExprRef> {
        self.sync_output();
        match self.c.expr(text, &self.env) {
            Ok((id, ty)) => {
                let roots: Vec<String> = self.c.expr_roots(id).into_iter().collect();
                self.note_roots(roots);
                Some(ExprRef { id, src: text.to_string(), ty, asks: vec![] })
            }
            Err(e) => {
                self.d.expr(path, node, text, &e);
                None
            }
        }
    }

    /// Compile a value position (`with:`, `return:`, `from:`, `match:`). `ask_at` is
    /// the step-relative path used for inline ask ids (`with.body`).
    pub fn value(&mut self, node: &Node, path: &str, step: &str, ask_at: &str) -> Option<(ValueExpr, Ty)> {
        match &node.kind {
            NodeKind::Str(s) => {
                if agenz_expr::is_expression_text(s) {
                    let e = self.expr_with_asks(s, node, path, step, ask_at)?;
                    let ty = e.ty.clone();
                    Some((ValueExpr::Expr(e), ty))
                } else if agenz_expr::template::is_template(s) {
                    let t = self.template(s, node, path, None)?;
                    Some((ValueExpr::Template(t), Ty::String))
                } else {
                    Some((ValueExpr::Literal { value: Value::String(agenz_expr::unescape_literal(s)) }, Ty::String))
                }
            }
            NodeKind::Map(entries) => {
                let mut fields = IndexMap::new();
                let mut tys = vec![];
                let mut ok = true;
                for (k, _, v) in entries {
                    match self.value(v, &join(path, k), step, &join(ask_at, k)) {
                        Some((ve, t)) => {
                            tys.push((k.clone(), t));
                            fields.insert(k.clone(), ve);
                        }
                        None => ok = false,
                    }
                }
                ok.then(|| (ValueExpr::Object { fields }, Ty::record(tys)))
            }
            NodeKind::Seq(items) => {
                let mut out = vec![];
                let mut elem: Option<Ty> = None;
                let mut ok = true;
                for (i, v) in items.iter().enumerate() {
                    match self.value(v, &format!("{path}[{i}]"), step, &join(ask_at, &i.to_string())) {
                        Some((ve, t)) => {
                            elem = Some(match elem {
                                None => t,
                                Some(p) => self.types.unify(&p, &t),
                            });
                            out.push(ve);
                        }
                        None => ok = false,
                    }
                }
                ok.then(|| (ValueExpr::Array { items: out }, Ty::list(elem.unwrap_or(Ty::Json))))
            }
            NodeKind::Null => Some((ValueExpr::Literal { value: Value::Null }, Ty::Null)),
            NodeKind::Bool(b) => Some((ValueExpr::Literal { value: Value::Bool(*b) }, Ty::Bool)),
            NodeKind::Int(i) => Some((ValueExpr::Literal { value: Value::from(*i) }, Ty::Number)),
            NodeKind::Float(_) => Some((ValueExpr::Literal { value: node.to_json() }, Ty::Number)),
        }
    }

    /// An expression that may contain inline asks.
    fn expr_with_asks(&mut self, s: &str, node: &Node, path: &str, step: &str, ask_at: &str) -> Option<ExprRef> {
        let (rewritten, calls) = match extract_asks(s, self.asks_in_step) {
            Ok(x) => {
                self.asks_in_step += x.1.len();
                x
            }
            Err(e) => {
                self.d.expr(path, node, s, &e);
                return None;
            }
        };
        if calls.is_empty() {
            return self.expr(s, node, path);
        }
        let base_id = format!("{step}.{ask_at}");
        let mut bound = vec![];
        let mut ok = true;
        for (i, call) in calls.iter().enumerate() {
            let id = if i == 0 { base_id.clone() } else { format!("{base_id}.{}", i + 1) };
            let was = std::mem::replace(&mut self.in_ask_args, true);
            let asked = self.inline_ask(call, &id, node, path);
            self.in_ask_args = was;
            match asked {
                Some(result_ty) => bound.push((call.placeholder.clone(), AskId::new(&id), result_ty)),
                None => ok = false,
            }
        }
        if !ok {
            return None;
        }
        for (ph, _, ty) in &bound {
            self.env.locals.insert(ph.clone(), ty.clone());
            self.locals.push(ph.clone());
        }
        self.sync_output();
        let out = match self.c.expr(&rewritten, &self.env) {
            Ok((id, ty)) => {
                let roots: Vec<String> = self.c.expr_roots(id).into_iter().collect();
                self.note_roots(roots);
                Some(ExprRef {
                    id,
                    src: s.to_string(),
                    ty,
                    asks: bound.iter().map(|(p, a, _)| (p.clone(), a.clone())).collect(),
                })
            }
            Err(e) => {
                self.d.at(agenz_expr_code(&e), path, node, e.message.clone());
                None
            }
        };
        for (ph, _, _) in &bound {
            self.env.locals.shift_remove(ph);
            self.locals.retain(|l| l != ph);
        }
        out
    }

    /// Declare one inline ask; returns its result type.
    fn inline_ask(&mut self, call: &AskCall, id: &str, node: &Node, path: &str) -> Option<Ty> {
        for u in &call.unknown_args {
            self.d.at(DiagCode::Parse, path, node, format!("unknown ask option `{u}`{}", did_you_mean(u, NAMED_ARGS)));
        }
        let people = people_of(&[(call.person.clone(), node.span)], path, self.people, self.d);
        if people.is_empty() {
            return None;
        }
        let (choices, choice_ty) = match &call.choices {
            AskChoices::None => {
                self.d.at(
                    DiagCode::AskOptions,
                    path,
                    node,
                    format!("`ask.{}(...)` needs choices after the question: a `one of` type's name, `yes/no`, or a `$` list", call.person),
                );
                return None;
            }
            AskChoices::YesNo => (ChoiceSource::YesNo, Ty::Bool),
            AskChoices::Type(n) => {
                let t = crate::types::type_text(n, node, path, self.types, self.d)?;
                choice_source_of(&t, node, path, self.types, self.d)?
            }
            AskChoices::Expr(src) => {
                let e = self.expr(src, node, path)?;
                let elem = match &e.ty {
                    Ty::List(t) => (**t).clone(),
                    Ty::Optional(t) if matches!(**t, Ty::List(_)) => match &**t {
                        Ty::List(x) => (**x).clone(),
                        _ => Ty::Json,
                    },
                    Ty::Json => Ty::Json,
                    other => {
                        self.d.at(
                            DiagCode::TypeMismatch,
                            path,
                            node,
                            format!("the choices `{src}` must be a list, not {}", word(other)),
                        );
                        return None;
                    }
                };
                (ChoiceSource::Expr { expr: e }, elem)
            }
        };
        let timeout = match &call.timeout {
            None => None,
            Some(t) => match Dur::parse(t) {
                Ok(x) => Some(x),
                Err(e) => {
                    self.d.at(DiagCode::AskOptions, path, node, format!("invalid `timeout` `{t}`: {e}"));
                    None
                }
            },
        };
        let o = AskOpts {
            pick: call.pick.clone().map(|p| (p, node)),
            min: call.min.map(|m| (m, node)),
            max: call.max.map(|m| (m, node)),
            allow_other: call.allow_other.unwrap_or(false),
            timeout,
            default: call.default.clone().map(|v| (v, node)),
        };
        let shape = finish_ask(people, Need::Any, choices, choice_ty, o, path, node, self.types, self.d);
        let question = self.template(&call.question, node, path, None)?;
        let result_ty = shape.result_ty.clone();
        self.declare_ask(AskId::new(id), AskSite::Inline, shape, question, IndexMap::new());
        Some(result_ty)
    }

    fn declare_ask(
        &mut self,
        id: AskId,
        site: AskSite,
        a: AskShape,
        question: TemplateRef,
        questions: IndexMap<String, TemplateRef>,
    ) {
        self.asks.insert(
            id.clone(),
            AskDecl {
                id,
                site,
                people: a.people,
                need: a.need,
                question,
                questions,
                choices: a.choices,
                pick: a.pick,
                min: a.min,
                max: a.max,
                allow_other: a.allow_other,
                timeout: a.timeout,
                default: a.default,
                choice_ty: a.choice_ty,
                answer_ty: a.answer_ty,
                result_ty: a.result_ty,
            },
        );
    }

    /// A prompt step's ask tool (`<step>.ask`): the question is the call's `question`,
    /// the choices its `choices` (none: free text); each call's request carries the
    /// person, `pick` and `allow_other`, which `validate_answer` reads from it.
    fn ask_tool(&mut self, step: &str, asks: &[PersonTool], node: &Node, path: &str) {
        let people: Vec<String> = if asks.iter().any(|a| a.who.is_none()) {
            self.people.keys().cloned().collect()
        } else {
            asks.iter().filter_map(|a| a.who.clone()).collect()
        };
        let saved = self.env.locals.clone();
        self.env.locals.insert("question".into(), Ty::String);
        self.env.locals.insert("choices".into(), Ty::List(Box::new(Ty::String)));
        let names = ["question".to_string(), "choices".to_string()];
        self.locals.extend(names.iter().cloned());
        let question = self.template("{{ $question }}", node, path, None);
        let choices = self.expr("$choices", node, path);
        self.env.locals = saved;
        self.locals.retain(|l| !names.contains(l));
        let (Some(question), Some(expr)) = (question, choices) else { return };
        let shape = AskShape {
            people,
            need: Need::Any,
            choices: ChoiceSource::Expr { expr },
            pick: Pick::One,
            min: 1,
            max: None,
            allow_other: false,
            timeout: None,
            default: None,
            choice_ty: Ty::String,
            answer_ty: Ty::Json,
            result_ty: Ty::Json,
        };
        self.declare_ask(agenz_model::ask_tool_id(step), AskSite::Tool, shape, question, IndexMap::new());
    }

    /// A tool's confirmation, declared once with the tool's input fields bound.
    pub fn confirm(&mut self, spec: &crate::decls::ConfirmSpec, input: Option<&Ty>) {
        let people = people_of(&spec.people, &spec.path, self.people, self.d);
        if people.is_empty() {
            return;
        }
        let fields = crate::decls::input_fields(self.types, input);
        let args: Vec<String> = fields.keys().map(|f| format!("{f}: {{{{ ${f} }}}}")).collect();
        let default = if args.is_empty() {
            format!("Allow a call to `{}`?", spec.tool)
        } else {
            format!("Call `{}` with {}?", spec.tool, args.join(", "))
        };
        let saved = self.env.locals.clone();
        for (f, t) in &fields {
            self.env.locals.insert(f.clone(), t.clone());
        }
        let local_names: Vec<String> = fields.keys().cloned().collect();
        self.locals.extend(local_names.iter().cloned());
        let mut questions = IndexMap::new();
        let mut ok = true;
        for (person, q) in &spec.questions {
            match q.as_str().and_then(|t| self.template(t, q, &join(&spec.path, person), None)) {
                Some(t) => {
                    questions.insert(person.clone(), t);
                }
                None => ok = false,
            }
        }
        let question = if questions.is_empty() {
            self.template(&default, spec.node, &spec.path, None)
        } else {
            questions.values().next().cloned()
        };
        self.env.locals = saved;
        self.locals.retain(|l| !local_names.contains(l));
        let (true, Some(question)) = (ok, question) else { return };
        let need = Need::Any;
        let shape = AskShape {
            people,
            need,
            choices: ChoiceSource::YesNo,
            pick: Pick::One,
            min: 1,
            max: None,
            allow_other: false,
            timeout: None,
            default: None,
            choice_ty: Ty::Bool,
            answer_ty: Ty::Bool,
            result_ty: Ty::Bool,
        };
        let id = crate::decls::confirm_id(&spec.tool);
        self.declare_ask(id, AskSite::Confirm { tool: spec.tool.clone() }, shape, question, questions);
        // Its reads belong to the tool steps that call it, added there.
        self.reads.clear();
        self.match_reads.clear();
    }

    /// The state fields the confirmation question of `tool` reads.
    fn confirm_reads(&self, tool: &str) -> Vec<String> {
        let Some(a) = self.asks.get(crate::decls::confirm_id(tool).as_str()) else { return vec![] };
        let fields = crate::decls::input_fields(self.types, self.tools.get(tool).and_then(|t| t.input.as_ref()));
        let mut out: Vec<String> = vec![];
        let ids = std::iter::once(a.question.id).chain(a.questions.values().map(|q| q.id));
        for r in ids.flat_map(|id| self.c.template_roots(id)) {
            if self.state.contains_key(r) && !fields.contains_key(r) && !out.contains(r) {
                out.push(r.clone());
            }
        }
        out
    }

    fn model(&mut self, n: &Node, path: &str) -> Option<String> {
        match n.get("model") {
            Some(m) => {
                let name = m.as_str().unwrap_or_default().to_string();
                if self.models.contains_key(&name) {
                    Some(name)
                } else {
                    let known: Vec<String> = self.models.keys().cloned().collect();
                    let hint = if self.models.contains_key(agenz_model::DEFAULT_MODEL) && self.models.len() == 1 {
                        " (with top-level `model:` there is one model; name several under `models:`)".to_string()
                    } else {
                        did_you_mean(&name, &known)
                    };
                    self.d.at(DiagCode::UnknownName, &join(path, "model"), m, format!("no model named `{name}`{hint}"));
                    None
                }
            }
            // Without any model, `model` is reported once at the top.
            None => self.models.keys().next().cloned(),
        }
    }

    fn tool_ref(&mut self, name: &str, at: &Node, path: &str) -> bool {
        if self.tools.contains_key(name) {
            return true;
        }
        let known: Vec<String> = self.tools.keys().cloned().collect();
        let hint = if known.is_empty() {
            " (declare it under a top-level `tools:` block)".to_string()
        } else {
            did_you_mean(name, &known)
        };
        self.d.at(DiagCode::UnknownTool, path, at, format!("no tool named `{name}` in `tools:`{hint}"));
        false
    }

    /// Pass 2 for one step.
    pub fn step(&mut self, i: usize, s: &StepSrc, shape: &Shape) -> Option<(Step, Reads)> {
        self.reads.clear();
        self.match_reads.clear();
        self.reads_input = false;
        self.in_match = false;
        self.asks_in_step = 0;
        self.rated.clear();
        self.rating = true;
        let n = s.node;
        let path = s.path.as_str();
        let id = s.id.as_str();
        let mut ok = true;
        let mut result_ty = shape.result_ty.clone();
        self.out_ty = (result_ty != Ty::Null).then(|| result_ty.clone());
        let action = match shape.act {
            Act::Invalid => return None,
            Act::Prompt | Act::PromptFromFile => {
                let (text, file) = if shape.act == Act::Prompt {
                    let p = n.get("prompt").expect("prompt");
                    if self.prompts.has(id) {
                        self.d.at(
                            DiagCode::PromptsBoth,
                            &join(path, "prompt"),
                            p,
                            format!("step `{id}` has its prompt here and in `{}`; keep one", self.prompts.place(id)),
                        );
                    }
                    match p.as_str() {
                        Some(t) => {
                            (self.prompts.expand(t, &join(path, "prompt"), &join(path, "prompt"), self.d, 0)?, None)
                        }
                        None => {
                            self.d.at(DiagCode::Parse, &join(path, "prompt"), p, "`prompt` is the instruction text");
                            return None;
                        }
                    }
                } else {
                    let t = self.prompts.text(id, path, self.d)?;
                    (t.text, t.file)
                };
                let at = n.get("prompt").unwrap_or(n);
                let prompt = self.template(&text, at, &join(path, "prompt"), file.as_deref());
                let system_key = format!("{id}.system");
                let system = match n.get("system") {
                    Some(sn) => {
                        if self.prompts.has(&system_key) {
                            self.d.at(
                                DiagCode::PromptsBoth,
                                &join(path, "system"),
                                sn,
                                format!(
                                    "step `{id}` has its system prompt here and in `{}`; keep one",
                                    self.prompts.place(&system_key)
                                ),
                            );
                        }
                        match sn.as_str() {
                            Some(t) => self.template(t, sn, &join(path, "system"), None),
                            None => {
                                self.d.at(DiagCode::Parse, &join(path, "system"), sn, "`system` is text");
                                None
                            }
                        }
                    }
                    None => {
                        let key = if self.prompts.has(&system_key) { system_key } else { SYSTEM.to_string() };
                        match self.prompts.text(&key, path, self.d) {
                            Some(t) => self.template(&t.text, n, &join(path, "system"), t.file.as_deref()),
                            None => None,
                        }
                    }
                };
                let model = self.model(n, path);
                let mut tools = vec![];
                let mut asks: Vec<PersonTool> = vec![];
                let mut says: Vec<PersonTool> = vec![];
                if let Some(t) = n.get("tools")
                    && let Some(list) = names(t, &join(path, "tools"), "a tool name", self.d)
                {
                    let one = matches!(t.kind, NodeKind::Str(_));
                    for (k, (name, span)) in list.into_iter().enumerate() {
                        let at = Node { kind: NodeKind::Null, span };
                        let tpath = if one { join(path, "tools") } else { format!("{}[{k}]", join(path, "tools")) };
                        // A declared tool keeps its name; otherwise `ask`/`say` (with a
                        // person after a dot) are the people tools.
                        let person_tool = match name.split_once('.') {
                            Some((verb @ ("ask" | "say"), who)) => Some((verb, Some(who.to_string()))),
                            None if (name == "ask" || name == "say") && !self.tools.contains_key(&name) => {
                                Some((if name == "ask" { "ask" } else { "say" }, None))
                            }
                            _ => None,
                        };
                        if let Some((verb, who)) = person_tool {
                            if let Some(w) = &who
                                && people_of(&[(w.clone(), span)], &tpath, self.people, self.d).is_empty()
                            {
                                continue;
                            }
                            let list = if verb == "ask" { &mut asks } else { &mut says };
                            let pt = PersonTool { who };
                            if !list.contains(&pt) {
                                list.push(pt);
                            }
                        } else if self.tool_ref(&name, &at, &join(path, "tools")) && !tools.contains(&name) {
                            tools.push(name);
                        }
                    }
                }
                if !asks.is_empty() {
                    self.ask_tool(id, &asks, n, &join(path, "tools"));
                }
                let max_tool_rounds = match get_u32(n, "max_tool_rounds", path, self.d) {
                    Some(0) => {
                        self.d.at(
                            DiagCode::Parse,
                            &join(path, "max_tool_rounds"),
                            n.get("max_tool_rounds").unwrap_or(n),
                            "`max_tool_rounds` must be at least 1",
                        );
                        DEFAULT_MAX_TOOL_ROUNDS
                    }
                    Some(x) => x,
                    None => DEFAULT_MAX_TOOL_ROUNDS,
                };
                let returns = n.get("returns").map(|_| shape.result_ty.clone());
                let (Some(prompt), Some(model)) = (prompt, model) else { return None };
                Action::Prompt(PromptAction { prompt, system, model, tools, asks, says, max_tool_rounds, returns })
            }
            Act::Tool => {
                let t = n.get("tool").expect("tool");
                let Some(name) = t.as_str().map(str::to_string) else {
                    self.d.at(DiagCode::Parse, &join(path, "tool"), t, "`tool` is a tool's name");
                    return None;
                };
                let known = self.tool_ref(&name, t, &join(path, "tool"));
                // A tool whose input has no required fields is sent `{}` without `with:`.
                let declared = known
                    && self.tools.get(&name).and_then(|t| t.input.as_ref()).is_some_and(|input| {
                        !misfits(self.types, &Ty::record(Vec::<(String, Ty)>::new()), input).is_empty()
                    });
                if let Some(w) = n.get("with") {
                    self.no_meta_key(w, &join(path, "with"));
                }
                let with = match n.get("with") {
                    Some(w) => match self.value(w, &join(path, "with"), id, "with") {
                        Some((v, ty)) => Some((v, ty, w)),
                        None => {
                            ok = false;
                            None
                        }
                    },
                    // No `with:`: a tool that needs input is sent what the step received.
                    None if declared => self
                        .expr("$input", n, &join(path, "with"))
                        .map(|e| (ValueExpr::Expr(e), self.env.input.clone(), n)),
                    None => None,
                };
                let implicit = n.get("with").is_none();
                if known {
                    let input = self.tools.get(&name).and_then(|t| t.input.clone());
                    if let Some(input) = input {
                        let (ty, at) = match &with {
                            Some((_, ty, w)) => (ty.clone(), *w),
                            None => (Ty::record(Vec::<(String, Ty)>::new()), n),
                        };
                        let wpath = join(path, "with");
                        let why = |m: &str| {
                            if implicit {
                                format!(
                                    "`{name}` has no `with:`, so it is sent what the step receives (`$input`), which \
                                     does not fit its input ({}): {m}; add `with:`",
                                    word(&input)
                                )
                            } else {
                                format!("`with` does not fit the input of `{name}` ({}): {m}", word(&input))
                            }
                        };
                        // A field's problem points at the field's key; the rest at `with`.
                        let mut whole = vec![];
                        for (field, m) in misfits(self.types, &ty, &input) {
                            let field_node = field.as_deref().and_then(|f| with.as_ref()?.2.get(f).map(|v| (f, v)));
                            match field_node {
                                Some((f, v)) => self.d.at(DiagCode::TypeMismatch, &join(&wpath, f), v, why(&m)),
                                None => whole.push(m),
                            }
                        }
                        if !whole.is_empty() {
                            self.d.at(DiagCode::TypeMismatch, &wpath, at, why(&whole.join("; ")));
                        }
                    }
                    let extra = self.confirm_reads(&name);
                    for r in extra {
                        self.reads.insert(r);
                    }
                }
                if !known {
                    return None;
                }
                Action::Tool(ToolAction { tool: name, with: with.map(|(v, _, _)| v) })
            }
            Act::Run => {
                let r = n.get("run").expect("run");
                let Some(handler) = r.as_str().filter(|h| agenz_model::ids::is_ident(h)).map(str::to_string) else {
                    self.d.at(
                        DiagCode::Parse,
                        &join(path, "run"),
                        r,
                        "`run` is a handler's name (letters, digits, `_`)",
                    );
                    return None;
                };
                if !self.handlers.contains(&handler) {
                    self.handlers.push(handler.clone());
                }
                if let Some(w) = n.get("with") {
                    self.no_meta_key(w, &join(path, "with"));
                }
                let with = match n.get("with") {
                    Some(w) => match self.value(w, &join(path, "with"), id, "with") {
                        Some((v, _)) => Some(v),
                        None => return None,
                    },
                    None => None,
                };
                Action::Run(RunAction { handler, with })
            }
            Act::Ask => {
                let a = shape.ask.clone()?;
                let NodeKind::Map(words) = &n.get("ask")?.kind else { return None };
                let mut questions = IndexMap::new();
                // What a question shows is for the person: their answer is rated 1,
                // whatever it shows.
                let was = std::mem::replace(&mut self.rating, false);
                for (person, _, q) in words {
                    let qpath = join(&join(path, "ask"), person);
                    let Some(t) = self.template(q.as_str()?, q, &qpath, None) else {
                        self.rating = was;
                        return None;
                    };
                    questions.insert(person.clone(), t);
                }
                self.rating = was;
                let question = questions.values().next()?.clone();
                self.declare_ask(AskId::new(id), AskSite::Step, a, question, questions);
                Action::Ask(AskAction { ask: AskId::new(id) })
            }
            Act::Return => {
                let v = n.get("return").expect("return");
                self.no_meta_key(v, &join(path, "return"));
                let (value, ty) = self.value(v, &join(path, "return"), id, "return")?;
                result_ty = ty;
                self.out_ty = Some(result_ty.clone());
                for k in ["next", "match", "split"] {
                    if let Some(x) = n.get(k) {
                        self.d.at(
                            DiagCode::Parse,
                            &join(path, k),
                            x,
                            format!("a `return` step ends the run; remove `{k}:`"),
                        );
                    }
                }
                Action::Return { value }
            }
            Act::Route => Action::Route,
            Act::Ready(kind) => ready::action(self, s, shape, kind)?,
        };
        self.rating = false;
        let meta = self.meta_spec(n, path, id)?;

        // say_before: reads what is there before the action; say: may read the result.
        let say_before = match n.get("say_before") {
            Some(v) => self.says(v, &join(path, "say_before"), id, false),
            None => Some(vec![]),
        };
        let say = match n.get("say") {
            Some(v) => self.says(v, &join(path, "say"), id, true),
            None => Some(vec![]),
        };
        let (Some(say_before), Some(say)) = (say_before, say) else { return None };

        // match:
        self.in_match = true;
        // A classify step's `match:` was refused in pass 1.
        let match_node = n.get("match").filter(|_| shape.act != Act::Ready(ReadyKind::Classify));
        let match_on = match match_node {
            None => None,
            Some(m) => match &m.kind {
                NodeKind::Seq(items) => {
                    let mut out = vec![];
                    for (k, it) in items.iter().enumerate() {
                        match self.value(it, &format!("{path}.match[{k}]"), id, &format!("match.{k}")) {
                            Some((v, t)) => out.push((v, t)),
                            None => ok = false,
                        }
                    }
                    Some(MatchOnTy::Tuple(out))
                }
                _ => self.value(m, &join(path, "match"), id, "match").map(|(v, t)| MatchOnTy::One(v, t)),
            },
        };
        self.in_match = false;
        if match_node.is_some() && match_on.is_none() {
            ok = false;
        }

        // next:
        let next = self.next(i, s, shape, match_on.as_ref(), &result_ty);

        // check:
        let checks = self.checks(n, path);

        let wait = self.wait(n, path);
        let mut on_error_say = vec![];
        let on_error = match n.get("on_error") {
            None => OnError::Fail,
            Some(v) if matches!(v.kind, NodeKind::Map(_)) => {
                let epath = join(path, "on_error");
                crate::util::known_keys(v, &epath, &["to", "say"], self.d);
                let to = v.get("to").and_then(|t| t.as_str().map(|s| (s, t)));
                match to {
                    Some(("fail" | "skip", t)) => {
                        self.d.at(
                            DiagCode::Parse,
                            &join(&epath, "to"),
                            t,
                            "`say:` on `on_error` goes with a step target",
                        );
                        OnError::Fail
                    }
                    Some((step, t)) => match self.step_ref(step, t, &join(&epath, "to")) {
                        Some(target) => {
                            if let Some(sv) = v.get("say") {
                                // Taken when the step failed: its message sees the state
                                // before it, never what the step would have saved.
                                match self.says(sv, &join(&epath, "say"), id, false) {
                                    Some(h) => on_error_say = h,
                                    None => ok = false,
                                }
                            }
                            OnError::Goto(target)
                        }
                        None => OnError::Fail,
                    },
                    None => {
                        self.d.at(DiagCode::Parse, &epath, v, "`on_error` written as a mapping needs `to:`, a step");
                        OnError::Fail
                    }
                }
            }
            Some(v) => match v.as_str() {
                Some("fail") => OnError::Fail,
                Some("skip") => OnError::Skip,
                Some(step) => match self.step_ref(step, v, &join(path, "on_error")) {
                    Some(t) => OnError::Goto(t),
                    None => OnError::Fail,
                },
                None => {
                    self.d.at(
                        DiagCode::Parse,
                        &join(path, "on_error"),
                        v,
                        "`on_error` is `fail`, `skip`, a step name, or `{ to: step, say: … }`",
                    );
                    OnError::Fail
                }
            },
        };
        let max_runs = n.get("max_runs").and_then(|v| match v.kind {
            NodeKind::Int(m) if m >= 1 && m <= u32::MAX as i64 => Some(m as u32),
            _ => {
                self.d.at(DiagCode::Parse, &join(path, "max_runs"), v, "`max_runs` is a whole number, at least 1");
                None
            }
        });
        let (on_max, on_max_say) = self.limit_edge(n, "on_max", path, id, None, &mut ok);
        // A prompt step's way out at its tool-round limit: its target, and the edge's
        // message, receive the step's work so far.
        let (on_max_tool_rounds, on_max_tool_rounds_say) = if matches!(shape.act, Act::Prompt | Act::PromptFromFile) {
            let work = Ty::tool_work(self.env.input.clone());
            self.limit_edge(n, "on_max_tool_rounds", path, id, Some(work), &mut ok)
        } else {
            (None, vec![])
        };
        let timeout = if shape.act == Act::Ask {
            None
        } else {
            n.get("timeout").and_then(|t| dur(t, &join(path, "timeout"), self.d))
        };
        let next = next?;
        if !ok {
            return None;
        }
        let match_on = match_on.map(|m| match m {
            MatchOnTy::One(v, _) => MatchOn::One(v),
            MatchOnTy::Tuple(items) => MatchOn::Tuple(items.into_iter().map(|(v, _)| v).collect()),
        });
        let mut reads: Vec<String> = self.reads.iter().cloned().collect();
        for r in &self.match_reads {
            if !reads.contains(r) {
                reads.push(r.clone());
            }
        }
        let step = Step {
            id: StepId::new(id),
            meta,
            rated_reads: self.rated.iter().cloned().collect(),
            action,
            save: shape.save.clone(),
            next,
            match_on,
            wait,
            checks,
            timeout,
            on_error,
            say_before,
            say,
            on_error_say,
            max_runs,
            on_max,
            on_max_say,
            on_max_tool_rounds,
            on_max_tool_rounds_say,
            reads,
            result_ty,
            span: s.span,
        };
        Some((
            step,
            Reads {
                before: std::mem::take(&mut self.reads),
                in_match: std::mem::take(&mut self.match_reads),
                input: self.reads_input,
            },
        ))
    }

    fn step_ref(&mut self, name: &str, at: &Node, path: &str) -> Option<StepId> {
        if self.step_ids.iter().any(|s| s == name) {
            Some(StepId::new(name))
        } else {
            self.d.at(
                DiagCode::UnknownStep,
                path,
                at,
                format!("no step named `{name}`{}", did_you_mean(name, self.step_ids)),
            );
            None
        }
    }

    fn wait(&mut self, n: &Node, path: &str) -> Wait {
        let Some(w) = n.get("wait") else { return Wait::All };
        match &w.kind {
            NodeKind::Str(s) if s == "all" => Wait::All,
            NodeKind::Str(s) if s == "first" => Wait::First,
            NodeKind::Seq(_) => {
                let list = names(w, &join(path, "wait"), "a step name", self.d).unwrap_or_default();
                let mut out = vec![];
                for (name, span) in list {
                    let at = Node { kind: NodeKind::Null, span };
                    if let Some(t) = self.step_ref(&name, &at, &join(path, "wait")) {
                        out.push(t);
                    }
                }
                Wait::Steps(out)
            }
            _ => {
                self.d.at(DiagCode::Parse, &join(path, "wait"), w, "`wait` is `all`, `first`, or a list of step names");
                Wait::All
            }
        }
    }

    fn checks(&mut self, n: &Node, path: &str) -> Vec<Check> {
        let mut out = vec![];
        let Some(c) = n.get("check") else { return out };
        let cpath = join(path, "check");
        let Some(entries) = expect_map(c, &cpath, self.d) else { return out };
        for (key, span, rule_node) in entries {
            let epath = join(&cpath, key);
            let key_node = Node { kind: NodeKind::Str(key.clone()), span: *span };
            if !key.trim_start().starts_with('$') {
                self.d.at(
                    DiagCode::Parse,
                    &epath,
                    &key_node,
                    format!("a check names a value, like `${key}: number > 0`"),
                );
                continue;
            }
            let Some(rule) = rule_node.as_str() else {
                self.d.at(
                    DiagCode::Parse,
                    &epath,
                    rule_node,
                    "a check's rule is a type, then an optional condition: `number > 0`",
                );
                continue;
            };
            let Some(value) = self.expr(key, &key_node, &epath) else { continue };
            let (type_text, cond_text) = split_rule(rule);
            let Some(ty) = crate::types::type_text(type_text, rule_node, &epath, self.types, self.d) else { continue };
            if !matches!(value.ty, Ty::Json)
                && !self.types.assignable(&value.ty, &ty)
                && !self.types.assignable(&ty, &value.ty)
            {
                self.d.at(
                    DiagCode::TypeMismatch,
                    &epath,
                    rule_node,
                    format!("`{key}` is {}, so it can never be {}", word(&value.ty), word(&ty)),
                );
                continue;
            }
            let cond = match cond_text {
                None => None,
                Some(rest) => {
                    let src = if rest.starts_with('.') {
                        format!("$_{rest}")
                    } else if [">", "<", "=", "!", "in "].iter().any(|p| rest.starts_with(p)) {
                        format!("$_ {rest}")
                    } else if rest.contains("$_") {
                        rest.to_string()
                    } else {
                        self.d.at(
                            DiagCode::Parse,
                            &epath,
                            rule_node,
                            format!("write the rule as a type, then a condition: `{type_text} > 0`, or use `$_` for the value"),
                        );
                        continue;
                    };
                    self.env.locals.insert("_".into(), ty.clone());
                    self.locals.push("_".into());
                    self.sync_output();
                    let compiled = self.c.expr(&src, &self.env);
                    self.env.locals.shift_remove("_");
                    self.locals.retain(|l| l != "_");
                    match compiled {
                        Ok((id, cty)) => {
                            let roots: Vec<String> = self.c.expr_roots(id).into_iter().filter(|r| r != "_").collect();
                            self.note_roots(roots);
                            if !matches!(cty, Ty::Bool | Ty::Json | Ty::Optional(_)) {
                                self.d.at(
                                    DiagCode::TypeMismatch,
                                    &epath,
                                    rule_node,
                                    format!("the condition `{rest}` is not yes/no"),
                                );
                                continue;
                            }
                            Some(ExprRef { id, src, ty: cty, asks: vec![] })
                        }
                        Err(e) => {
                            self.d.at(agenz_expr_code(&e), &epath, rule_node, e.message.clone());
                            continue;
                        }
                    }
                }
            };
            out.push(Check { value, ty, cond, rule: rule.trim().to_string() });
        }
        out
    }

    /// `next:`.
    fn next(
        &mut self,
        i: usize,
        s: &StepSrc,
        shape: &Shape,
        match_on: Option<&MatchOnTy>,
        result_ty: &Ty,
    ) -> Option<Next> {
        let n = s.node;
        let path = join(&s.path, "next");
        if shape.act == Act::Return {
            // A `return` ends the run (a `next:` on it is reported with the action).
            return Some(Next::Default { to: None });
        }
        let routes = match_on.is_some() || (shape.act == Act::Route && n.get("match").is_some());
        if let Some(sp) = n.get("split") {
            return self.split(s, sp, routes);
        }
        let Some(next) = n.get("next") else {
            if routes {
                let at = n.get("match").unwrap_or(n);
                self.d.at(DiagCode::Parse, &path, at, "`match:` needs `next:` cases, like `yes: send` and `no: done`");
                return None;
            }
            return Some(Next::Default { to: self.step_ids.get(i + 1).map(StepId::new) });
        };
        match &next.kind {
            NodeKind::Map(entries) => {
                // The matched value's type(s).
                let tys: Vec<Ty> = match match_on {
                    Some(MatchOnTy::One(_, t)) => vec![t.clone()],
                    Some(MatchOnTy::Tuple(items)) => items.iter().map(|(_, t)| t.clone()).collect(),
                    None => vec![result_ty.clone()],
                };
                let tuple = matches!(match_on, Some(MatchOnTy::Tuple(_)));
                let mut cases = vec![];
                let mut ok = true;
                for (label, kspan, v) in entries {
                    let cpath = join(&path, label);
                    let key_node = Node { kind: NodeKind::Str(label.clone()), span: *kspan };
                    let pattern = match patterns(label, &tys, tuple, self.types) {
                        Ok(p) => p,
                        Err(m) => {
                            self.d.at(DiagCode::TypeMismatch, &cpath, &key_node, m);
                            ok = false;
                            continue;
                        }
                    };
                    let mut say = vec![];
                    let target_node = match &v.kind {
                        NodeKind::Map(_) => {
                            crate::util::known_keys(v, &cpath, &["to", "say"], self.d);
                            let Some(to) = v.get("to") else {
                                self.d.at(
                                    DiagCode::Parse,
                                    &cpath,
                                    v,
                                    "a case written as a mapping needs `to:`, its target (and may have `say:`)",
                                );
                                ok = false;
                                continue;
                            };
                            if let Some(sv) = v.get("say") {
                                match self.says(sv, &join(&cpath, "say"), &s.id, true) {
                                    Some(h) => say = h,
                                    None => ok = false,
                                }
                            }
                            to
                        }
                        _ => v,
                    };
                    let tpath = if matches!(v.kind, NodeKind::Map(_)) { join(&cpath, "to") } else { cpath.clone() };
                    match self.target(target_node, &tpath) {
                        Some(target) => {
                            cases.push(Case { pattern, label: label.clone(), target, description: None, say })
                        }
                        None => ok = false,
                    }
                }
                if !ok {
                    return None;
                }
                if let Some(missing) = missing_case(&cases, &tys, self.types) {
                    self.d.at(
                        DiagCode::NonExhaustiveMatch,
                        &path,
                        next,
                        format!(
                            "the cases do not cover `{missing}`: add a `{missing}:` case, or `_:` for everything else"
                        ),
                    );
                }
                Some(Next::Cases { cases })
            }
            _ => {
                if match_on.is_some() {
                    self.d.at(
                        DiagCode::Parse,
                        &path,
                        next,
                        "with `match:`, `next:` lists cases, like `yes: send` and `no: done`",
                    );
                    return None;
                }
                if routes || shape.act == Act::Ready(ReadyKind::Classify) {
                    return None; // reported in pass 1 (classify) or above (route)
                }
                self.target(next, &path).map(|target| Next::To { target })
            }
        }
    }

    /// A `say:` hook: `{ person: message }`, or `{ person: { message, metadata } }`. With
    /// `after`, its messages may read the step's own result (read as in `match:`).
    fn says(&mut self, v: &Node, path: &str, step: &str, after: bool) -> Option<Vec<SayHook>> {
        let wrong = format!("`say:` is a map `{{ person: message }}`: {}", map_form("say", v));
        let entries = match &v.kind {
            NodeKind::Map(e) if !e.is_empty() => e,
            _ => {
                self.d.at(DiagCode::Parse, path, v, wrong);
                return None;
            }
        };
        let saved = self.in_match;
        self.in_match = after;
        let mut out = vec![];
        let mut ok = true;
        for (person, span, m) in entries {
            let ppath = join(path, person);
            if people_of(&[(person.clone(), *span)], &ppath, self.people, self.d).is_empty() {
                ok = false;
                continue;
            }
            let (text, meta) = match &m.kind {
                NodeKind::Map(_) => {
                    crate::util::known_keys(m, &ppath, &["message", "metadata"], self.d);
                    (m.get("message"), m.get("metadata"))
                }
                _ => (Some(m), None),
            };
            let Some((t, tn)) = text.and_then(|t| t.as_str().map(|s| (s.to_string(), t))) else {
                let msg = format!(
                    "`{person}`'s message is text (it may use `{{{{ }}}}`), or `{{ message: …, metadata: … }}`"
                );
                self.d.at(DiagCode::Parse, &ppath, m, msg);
                ok = false;
                continue;
            };
            let mpath = if matches!(m.kind, NodeKind::Map(_)) { join(&ppath, "message") } else { ppath.clone() };
            let Some(message) = self.template(&t, tn, &mpath, None) else {
                ok = false;
                continue;
            };
            let metadata = match meta {
                None => None,
                Some(mn) => {
                    let at = format!("{}.metadata", ppath.trim_start_matches(&format!("steps.{step}.")));
                    match self.value(mn, &join(&ppath, "metadata"), step, &at) {
                        Some((val, _)) => Some(val),
                        None => {
                            ok = false;
                            continue;
                        }
                    }
                }
            };
            out.push(SayHook { to: person.clone(), message, metadata });
        }
        self.in_match = saved;
        ok.then_some(out)
    }

    /// A limit's way out, `key` (`on_max`, `on_max_tool_rounds`): `end`, a step, or
    /// `{ to: …, say: … }`. Its message sees the state before the step, and as `$input`
    /// what the step received, or `input` when given.
    fn limit_edge(
        &mut self,
        n: &Node,
        key: &str,
        path: &str,
        id: &str,
        input: Option<Ty>,
        ok: &mut bool,
    ) -> (Option<Target>, Vec<SayHook>) {
        let Some(v) = n.get(key) else { return (None, vec![]) };
        let mpath = join(path, key);
        let is_map = matches!(v.kind, NodeKind::Map(_));
        if is_map {
            crate::util::known_keys(v, &mpath, &["to", "say"], self.d);
        }
        let (to, tpath) = if is_map { (v.get("to"), join(&mpath, "to")) } else { (Some(v), mpath.clone()) };
        let target = match to.and_then(|t| t.as_str().map(|s| (s, t))) {
            Some(("end", _)) => Some(Target::End),
            Some((step, t)) => self.step_ref(step, t, &tpath).map(|step| Target::Step { step }),
            None => {
                let msg = format!("`{key}` is `end`, a step name, or `{{ to: step or end, say: … }}`");
                self.d.at(DiagCode::Parse, &mpath, v, msg);
                None
            }
        };
        let mut says = vec![];
        if let Some(sv) = v.get("say").filter(|_| is_map) {
            let saved = input.map(|t| std::mem::replace(&mut self.env.input, t));
            match self.says(sv, &join(&mpath, "say"), id, false) {
                Some(h) => says = h,
                None => *ok = false,
            }
            if let Some(t) = saved {
                self.env.input = t;
            }
        }
        (target, says)
    }

    /// `split: { step: value }`: the steps start in parallel, each receiving its value,
    /// read once the action is done (so `$output` is the step's result).
    fn split(&mut self, s: &StepSrc, sp: &Node, routes: bool) -> Option<Next> {
        let n = s.node;
        let path = join(&s.path, "split");
        if n.get("next").is_some() || routes {
            let why = if routes {
                "`match:` needs `next:` cases"
            } else {
                "`split:` and `next:` both say where the step goes"
            };
            self.d.at(DiagCode::Parse, &path, sp, format!("{why}; a step with `split:` goes to its split steps only"));
            return None;
        }
        let entries = match &sp.kind {
            NodeKind::Map(e) if !e.is_empty() => e,
            _ => {
                self.d.at(
                    DiagCode::Parse,
                    &path,
                    sp,
                    "`split:` is a map `{ step: value }`: `{ billing: $output.billing, shipping: $output.shipping }`",
                );
                return None;
            }
        };
        if entries.len() < 2 {
            self.d.at(
                DiagCode::Parse,
                &path,
                sp,
                "`split:` names at least two steps; for one step write `next:` and read the value there",
            );
            return None;
        }
        let was = std::mem::replace(&mut self.in_match, true);
        let mut branches = vec![];
        let mut with = vec![];
        let mut ok = true;
        for (name, kspan, v) in entries {
            let kpath = join(&path, name);
            let key_node = Node { kind: NodeKind::Str(name.clone()), span: *kspan };
            if name == "end" {
                self.d.at(DiagCode::Parse, &kpath, &key_node, "`end` cannot run in parallel; name steps");
                ok = false;
                continue;
            }
            let Some(step) = self.step_ref(name, &key_node, &kpath) else {
                ok = false;
                continue;
            };
            let asks_before = self.asks_in_step;
            let compiled = self.value(v, &kpath, &s.id, &format!("split.{name}"));
            if self.asks_in_step > asks_before {
                self.d.at(
                    DiagCode::Parse,
                    &kpath,
                    v,
                    "a `split:` value is read after the step's action and cannot ask; ask in the step itself, or in the branch",
                );
                ok = false;
                continue;
            }
            match compiled {
                Some((value, _)) => {
                    let roots = self.value_roots(&value);
                    branches.push(step);
                    with.push(agenz_model::SplitInput { value, roots });
                }
                None => ok = false,
            }
        }
        self.in_match = was;
        ok.then_some(Next::To { target: Target::Parallel { branches, join: StepId::new(""), may_write: vec![], with } })
    }

    /// The `$` roots a compiled value reads.
    fn value_roots(&self, v: &ValueExpr) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        v.walk(&mut |x| {
            let roots: Vec<String> = match x {
                ValueExpr::Expr(e) => self.c.expr_roots(e.id).into_iter().collect(),
                ValueExpr::Template(t) => self.c.template_roots(t.id).to_vec(),
                _ => vec![],
            };
            for r in roots {
                if !out.contains(&r) {
                    out.push(r);
                }
            }
        });
        out
    }

    /// A target: a step, `end`, or a parallel list.
    fn target(&mut self, v: &Node, path: &str) -> Option<Target> {
        match &v.kind {
            NodeKind::Str(s) if s == "end" => Some(Target::End),
            NodeKind::Str(s) => self.step_ref(s, v, path).map(|step| Target::Step { step }),
            NodeKind::Seq(items) => {
                let mut branches = vec![];
                for (k, it) in items.iter().enumerate() {
                    let ipath = format!("{path}[{k}]");
                    match it.as_str() {
                        Some("end") => {
                            self.d.at(DiagCode::Parse, &ipath, it, "`end` cannot run in parallel; list steps");
                            return None;
                        }
                        Some(name) => {
                            let t = self.step_ref(name, it, &ipath)?;
                            if branches.contains(&t) {
                                self.d.at(DiagCode::Parse, &ipath, it, format!("`{name}` is listed twice"));
                                return None;
                            }
                            branches.push(t);
                        }
                        None => {
                            self.d.at(DiagCode::Parse, &ipath, it, "expected a step name");
                            return None;
                        }
                    }
                }
                if branches.len() < 2 {
                    self.d.at(
                        DiagCode::Parse,
                        path,
                        v,
                        "a parallel list names at least two steps; for one step write its name",
                    );
                    return None;
                }
                Some(Target::Parallel { branches, join: StepId::new(""), may_write: vec![], with: vec![] })
            }
            _ => {
                self.d.at(
                    DiagCode::Parse,
                    path,
                    v,
                    "expected a step name, `end`, or a list of steps to run in parallel",
                );
                None
            }
        }
    }
}

enum MatchOnTy {
    One(ValueExpr, Ty),
    Tuple(Vec<(ValueExpr, Ty)>),
}

fn agenz_expr_code(e: &agenz_expr::ExprDiag) -> DiagCode {
    crate::diags::code_of(e)
}

/// `number > 0` → (`number`, `> 0`).
fn split_rule(rule: &str) -> (&str, Option<&str>) {
    let s = rule.trim();
    let mut i = 0;
    while s[i..].starts_with("list of ") {
        i += "list of ".len();
    }
    if s[i..].starts_with("yes/no") {
        i += "yes/no".len();
    } else {
        i += s[i..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(s.len() - i);
    }
    if s[i..].starts_with('?') {
        i += 1;
    }
    let rest = s[i..].trim();
    (&s[..i], (!rest.is_empty()).then_some(rest))
}

/// Why `from` does not fit a tool's input type `to`, if it does not: each problem with
/// the field it is about (`None` for the whole value and for a missing field).
fn misfits(types: &TypeTable, from: &Ty, to: &Ty) -> Vec<(Option<String>, String)> {
    if types.assignable(from, to) {
        return vec![];
    }
    let (Some(want), Ty::Record(have)) = (types.record_of(to), from) else {
        return vec![(None, format!("{} is not {}", word(from), word(to)))];
    };
    let mut problems = vec![];
    for (f, t) in &want.fields {
        match have.fields.get(f) {
            None if !matches!(t, Ty::Optional(_)) => problems.push((None, format!("`{f}` is missing"))),
            Some(h) if !types.assignable(h, t) => {
                problems.push((Some(f.clone()), format!("`{f}` is {}, not {}", word(h), word(t))))
            }
            _ => {}
        }
    }
    for f in have.fields.keys() {
        if !want.fields.contains_key(f) {
            problems.push((Some(f.clone()), format!("`{f}` is not one of its fields")));
        }
    }
    if problems.is_empty() {
        problems.push((None, format!("{} is not {}", word(from), word(to))));
    }
    problems
}

// ---------------------------------------------------------------------------------
// Patterns

fn yes_no_word(s: &str) -> Option<bool> {
    match s {
        "yes" | "true" => Some(true),
        "no" | "false" => Some(false),
        _ => None,
    }
}

/// The choices of a sum-like type: (type name, its choices, whether free text is allowed).
fn sum_like<'t>(types: &'t TypeTable, t: &'t Ty) -> Option<(&'t str, &'t SumTy, bool)> {
    match t.strip_optional() {
        Ty::OrCustom(inner) => types.sum_of(inner).map(|(n, s)| (n, s, true)),
        other => types.sum_of(other).map(|(n, s)| (n, s, false)),
    }
}

/// One pattern against one type.
fn pattern(label: &str, t: &Ty, types: &TypeTable) -> Result<Pattern, String> {
    let label = label.trim();
    if label == "_" {
        return Ok(Pattern::Any);
    }
    if let Some((name, sum, other)) = sum_like(types, t) {
        if sum.variants.contains_key(label) {
            return Ok(Pattern::Choice(label.to_string()));
        }
        if label == agenz_model::ask::OTHER {
            return if other {
                Ok(Pattern::Other)
            } else {
                Err("`other` matches a free-text answer: add `allow_other: true` to the ask".to_string())
            };
        }
        let what = if name.ends_with(".categories") { "category".to_string() } else { format!("choice of {name}") };
        let all: Vec<&str> = sum.variants.keys().map(String::as_str).collect();
        return Err(format!("`{label}` is not a {what} ({}){}", all.join(", "), did_you_mean(label, &all)));
    }
    match t.strip_optional() {
        Ty::Bool => yes_no_word(label)
            .map(|b| Pattern::Value(Value::Bool(b)))
            .ok_or_else(|| format!("`{label}` does not match a yes/no value: use `yes` and `no`")),
        Ty::Int | Ty::Number => label
            .parse::<i64>()
            .map(Value::from)
            .or_else(|_| {
                label.parse::<f64>().map(|f| serde_json::Number::from_f64(f).map(Value::Number).unwrap_or(Value::Null))
            })
            .map(Pattern::Value)
            .map_err(|_| format!("`{label}` is not a number, and the value matched is a number")),
        Ty::String => Ok(Pattern::Value(Value::String(unquote(label)))),
        Ty::Json | Ty::Null => Ok(Pattern::Value(json_literal(label))),
        other => Err(format!(
            "cases match a choice, yes/no, text or a number, but this value is {}; set `match:` to one of its fields",
            word(other)
        )),
    }
}

fn unquote(s: &str) -> String {
    let t = s.trim();
    if t.len() >= 2 && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\''))) {
        t[1..t.len() - 1].to_string()
    } else {
        t.to_string()
    }
}

/// A case key against an untyped value.
fn json_literal(s: &str) -> Value {
    if let Some(b) = yes_no_word(s) {
        return Value::Bool(b);
    }
    if s == "null" {
        return Value::Null;
    }
    if let Ok(i) = s.parse::<i64>() {
        return Value::from(i);
    }
    if let Ok(f) = s.parse::<f64>()
        && let Some(n) = serde_json::Number::from_f64(f)
    {
        return Value::Number(n);
    }
    Value::String(unquote(s))
}

fn patterns(label: &str, tys: &[Ty], tuple: bool, types: &TypeTable) -> Result<Pattern, String> {
    if !tuple {
        return pattern(label, &tys[0], types);
    }
    if label.trim() == "_" {
        return Ok(Pattern::Any);
    }
    let parts: Vec<&str> = label.split(',').map(str::trim).collect();
    if parts.len() != tys.len() {
        return Err(format!("`{label}` has {} parts, but `match:` lists {} values", parts.len(), tys.len()));
    }
    let mut out = vec![];
    for (p, t) in parts.iter().zip(tys) {
        out.push(pattern(p, t, types)?);
    }
    Ok(Pattern::Tuple(out))
}

/// The values one position can take, when there are few: `None` for text, numbers and
/// untyped values.
fn domain(t: &Ty, types: &TypeTable) -> Option<Vec<Pattern>> {
    if let Some((_, sum, other)) = sum_like(types, t) {
        let mut v: Vec<Pattern> = sum.variants.keys().map(|k| Pattern::Choice(k.clone())).collect();
        if other {
            v.push(Pattern::Other);
        }
        return Some(v);
    }
    match t.strip_optional() {
        Ty::Bool => Some(vec![Pattern::Value(Value::Bool(true)), Pattern::Value(Value::Bool(false))]),
        _ => None,
    }
}

fn show(p: &Pattern) -> String {
    match p {
        Pattern::Any => "_".into(),
        Pattern::Choice(c) => c.clone(),
        Pattern::Other => "other".into(),
        Pattern::Value(Value::Bool(true)) => "yes".into(),
        Pattern::Value(Value::Bool(false)) => "no".into(),
        Pattern::Value(v) => v.to_string(),
        Pattern::Tuple(items) => items.iter().map(show).collect::<Vec<_>>().join(", "),
    }
}

/// The first value the cases do not cover, shown as a case key.
fn missing_case(cases: &[Case], tys: &[Ty], types: &TypeTable) -> Option<String> {
    if cases.iter().any(|c| c.pattern == Pattern::Any) {
        return None;
    }
    // Untyped values are checked when the step runs.
    if tys.iter().all(|t| matches!(t.strip_optional(), Ty::Json | Ty::Null)) {
        return None;
    }
    let tuple = tys.len() > 1 || cases.iter().any(|c| matches!(c.pattern, Pattern::Tuple(_)));
    // Positions: a finite list, or `None` (only `_` covers it; untyped: anything does).
    let doms: Vec<Option<Vec<Pattern>>> = tys.iter().map(|t| domain(t, types)).collect();
    let mut combos: Vec<Vec<Option<Pattern>>> = vec![vec![]];
    for (k, dom) in doms.iter().enumerate() {
        let mut next = vec![];
        for c in &combos {
            match dom {
                Some(vals) => {
                    for v in vals {
                        let mut c2 = c.clone();
                        c2.push(Some(v.clone()));
                        next.push(c2);
                    }
                }
                None => {
                    let mut c2 = c.clone();
                    c2.push(if matches!(tys[k].strip_optional(), Ty::Json | Ty::Null) {
                        Some(Pattern::Any)
                    } else {
                        None
                    });
                    next.push(c2);
                }
            }
        }
        combos = next;
        if combos.len() > 4096 {
            return None;
        }
    }
    let covers = |p: &Pattern, v: &Option<Pattern>| match (p, v) {
        (Pattern::Any, _) => true,
        (_, Some(Pattern::Any)) => true,
        (_, None) => false,
        (p, Some(v)) => p == v,
    };
    for combo in combos {
        let covered = cases.iter().any(|c| match (&c.pattern, tuple) {
            (Pattern::Tuple(ps), true) => ps.iter().zip(&combo).all(|(p, v)| covers(p, v)),
            (p, false) => covers(p, &combo[0]),
            _ => false,
        });
        if !covered {
            let shown: Vec<String> = combo
                .iter()
                .map(|v| match v {
                    Some(p) => show(p),
                    None => "_".into(),
                })
                .collect();
            return Some(if tuple { shown.join(", ") } else { shown.into_iter().next().unwrap_or_default() });
        }
    }
    None
}

/// The categories of every classify step, as `<step>.categories` choice types.
pub(crate) fn add_category_types(types: &mut TypeTable, srcs: &[StepSrc], shapes: &[Shape]) {
    for (s, sh) in srcs.iter().zip(shapes) {
        if let Some(cats) = &sh.categories {
            let variants = cats.keys().map(|k| (k.clone(), None::<RecordTy>)).collect();
            types.defs.insert(categories_type(&s.id), TypeDef::Sum(SumTy { variants }));
        }
    }
    if shapes.iter().any(|sh| sh.act == Act::Ready(ReadyKind::Guard)) {
        ready::add_guard_types(types);
    }
}
