//! Ready-made steps (`type: classify`, ...): their keys, results and asks. They take
//! data and settings only; their prompts are fixed inside Agenz (`agenz_model::ready`).

use agenz_model::ready::{CLASSIFY_QUESTION, DEFAULT_MIN_CONFIDENCE, GUARD_KIND_TYPE, GUARD_KINDS, GUARD_TYPE};
use agenz_model::{
    Action, AskId, AskSite, ChoiceSource, DiagCode, Need, Pick, Ready, ReadyAction, ReadyKind, RecordTy, SumTy, Ty,
    TypeDef, TypeTable, ValueExpr,
};
use indexmap::IndexMap;

use super::{AskShape, Decls, Pass2, Shape, StepSrc, ask_types, categories_type, people_of};
use crate::diags::{Diags, join};
use crate::util::{did_you_mean, get_f64};
use crate::yaml::Node;

/// The settings each type takes, on top of the common step keys.
pub(super) fn keys(kind: ReadyKind) -> &'static [&'static str] {
    match kind {
        ReadyKind::Classify => &["type", "from", "ask", "model", "min_confidence", "language"],
        ReadyKind::Extract => &["type", "from", "ask", "model", "returns", "language"],
        ReadyKind::Guard => &["type", "from", "model"],
        ReadyKind::Reply => &["type", "using", "model"],
        ReadyKind::Summarize => &["type", "from", "model", "length"],
    }
}

/// The kind named by `type:`.
pub(super) fn kind_of(s: &StepSrc, t: &Node, d: &mut Diags) -> Option<ReadyKind> {
    let name = t.as_str().unwrap_or_default();
    if let Some(k) = ReadyKind::parse(name) {
        return Some(k);
    }
    let all: Vec<&str> = ReadyKind::ALL.iter().map(|k| k.as_str()).collect();
    d.at(
        DiagCode::Parse,
        &join(&s.path, "type"),
        t,
        format!(
            "unknown step type `{name}`{}; the ready-made types are classify, extract, guard, reply and summarize",
            did_you_mean(name, &all)
        ),
    );
    None
}

/// Reports keys a `kind` step does not take. `false` when the step also has an action
/// key, so it is skipped.
pub(super) fn check_keys(s: &StepSrc, kind: ReadyKind, all: &[&str], d: &mut Diags) -> bool {
    let allowed = super::keys_for(super::Act::Ready(kind));
    let mut ok = true;
    for (k, span, _) in s.node.as_map().unwrap_or(&[]) {
        let path = join(&s.path, k);
        let k = k.as_str();
        let msg = match k {
            "prompt" | "system" => format!(
                "ready-made steps take no `{k}:`; their prompt is fixed inside Agenz (see `agenz explain`). \
                 Write a prompt step for custom wording"
            ),
            "tool" | "run" | "return" | "classify" => {
                d.push(
                    DiagCode::StepKind,
                    &path,
                    Some(*span),
                    format!(
                        "step `{}` has `type: {}` and `{k}:`; a ready-made step has no action key, so split it into two steps",
                        s.id,
                        kind.as_str()
                    ),
                );
                ok = false;
                continue;
            }
            "match" if kind == ReadyKind::Classify => {
                "a classify step's cases are its categories, so it takes no `match:`".to_string()
            }
            _ if all.contains(&k) && !allowed.contains(&k) => {
                format!("`{k}` is not used by `type: {}` steps", kind.as_str())
            }
            _ => continue,
        };
        d.push(DiagCode::Parse, &path, Some(*span), msg);
    }
    ok
}

/// Pass 1: the result type, the categories, and the ask's shape.
pub(super) fn shape(out: &mut Shape, s: &StepSrc, kind: ReadyKind, dc: &Decls, d: &mut Diags) {
    match kind {
        ReadyKind::Classify => {
            out.result_ty = Ty::Named(categories_type(&s.id));
            out.categories = categories(s, d);
            let choice_ty = Ty::Named(categories_type(&s.id));
            out.ask = person(s, dc, d).map(|people| {
                let (answer_ty, result_ty) = ask_types(&choice_ty, Pick::One, true, &people, Need::Any);
                AskShape {
                    people,
                    need: Need::Any,
                    choices: ChoiceSource::Type { name: categories_type(&s.id) },
                    pick: Pick::One,
                    min: 1,
                    max: None,
                    allow_other: true,
                    timeout: None,
                    default: None,
                    choice_ty,
                    answer_ty,
                    result_ty,
                }
            });
        }
        ReadyKind::Guard => out.result_ty = Ty::Named(GUARD_TYPE.into()),
        ReadyKind::Extract | ReadyKind::Reply | ReadyKind::Summarize => {
            d.at(
                DiagCode::Parse,
                &join(&s.path, "type"),
                s.node,
                format!("`type: {}` is not built yet", kind.as_str()),
            );
        }
    }
}

/// `ask:`: the one person asked when the step can't decide alone.
fn person(s: &StepSrc, dc: &Decls, d: &mut Diags) -> Option<Vec<String>> {
    let who = s.node.get("ask")?;
    let path = join(&s.path, "ask");
    let Some(name) = who.as_str() else {
        d.at(DiagCode::Parse, &path, who, "`ask` is the name of the one person to ask when the step is unsure");
        return None;
    };
    let people = people_of(&[(name.to_string(), who.span)], &path, dc.people, d);
    (!people.is_empty()).then_some(people)
}

/// A classify step's categories: its `next:` case names, in order. Every category is
/// named: `_` is refused.
fn categories(s: &StepSrc, d: &mut Diags) -> Option<IndexMap<String, Option<String>>> {
    let path = join(&s.path, "next");
    let next = s.node.get("next");
    let Some(entries) = next.and_then(Node::as_map) else {
        d.at(
            DiagCode::Parse,
            &path,
            next.unwrap_or(s.node),
            "a classify step lists its categories as `next:` cases, e.g. `billing: invoice`",
        );
        return None;
    };
    let mut out = IndexMap::new();
    for (k, span, _) in entries {
        if k == "_" {
            d.push(
                DiagCode::Parse,
                &join(&path, k),
                Some(*span),
                "every category of a classify step is named, so `_` is not allowed; name the catch-all, e.g. `other:`",
            );
            continue;
        }
        if !agenz_model::ids::is_ident(k) {
            d.push(DiagCode::Parse, &join(&path, k), Some(*span), format!("`{k}` is not a valid category name"));
            continue;
        }
        out.insert(k.clone(), None);
    }
    if out.is_empty() {
        d.at(DiagCode::Parse, &path, next.unwrap_or(s.node), "a classify step needs at least one category");
        return None;
    }
    Some(out)
}

/// `guard.verdict` (`safe`, or `unsafe { kind }`) and `guard.kind`.
pub(super) fn add_guard_types(types: &mut TypeTable) {
    let kinds = GUARD_KINDS.iter().map(|k| (k.to_string(), None::<RecordTy>)).collect();
    types.defs.insert(GUARD_KIND_TYPE.into(), TypeDef::Sum(SumTy { variants: kinds }));
    let unsafe_ = RecordTy::new([("kind".to_string(), Ty::Named(GUARD_KIND_TYPE.into()))].into_iter().collect());
    let variants = [("safe".to_string(), None), ("unsafe".to_string(), Some(unsafe_))].into_iter().collect();
    types.defs.insert(GUARD_TYPE.into(), TypeDef::Sum(SumTy { variants }));
}

/// Whether `t` is one `$` reference: `$input`, `$ticket.body`.
fn is_ref(t: &str) -> bool {
    let Some(rest) = t.strip_prefix('$') else { return false };
    rest.split('.').all(|seg| {
        seg.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && seg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

impl Pass2<'_, '_> {
    /// `from:`, one `$` reference (default `$input`), with its source text.
    fn ready_from(&mut self, n: &Node, path: &str) -> Option<(ValueExpr, String)> {
        let fpath = join(path, "from");
        let (text, at) = match n.get("from") {
            None => ("$input".to_string(), n),
            Some(f) => match f.as_str().filter(|t| is_ref(t)) {
                Some(t) => (t.to_string(), f),
                None => {
                    self.d.at(
                        DiagCode::Parse,
                        &fpath,
                        f,
                        "`from` is one `$` reference, e.g. `$input` or `$ticket.body`; ready-made steps take no templates",
                    );
                    return None;
                }
            },
        };
        let e = self.expr(&text, at, &fpath)?;
        Some((ValueExpr::Expr(e), text))
    }

    /// `language:`: a code such as `vi`, `fr` or `pt-BR`.
    fn ready_language(&mut self, n: &Node, path: &str) -> Result<Option<String>, ()> {
        let Some(l) = n.get("language") else { return Ok(None) };
        let code = l.as_str().unwrap_or_default();
        let (lang, region) = code.split_once('-').unwrap_or((code, ""));
        let ok = (2..=3).contains(&lang.len())
            && lang.chars().all(|c| c.is_ascii_lowercase())
            && (region.is_empty() && !code.contains('-')
                || region.len() == 2 && region.chars().all(|c| c.is_ascii_uppercase()));
        if ok {
            Ok(Some(code.to_string()))
        } else {
            self.d.at(
                DiagCode::Parse,
                &join(path, "language"),
                l,
                format!("`language` is a language code such as `vi`, `fr` or `pt-BR`, not `{code}`"),
            );
            Err(())
        }
    }
}

/// Pass 2: the step's action, with its asks declared.
pub(super) fn action(p: &mut Pass2, s: &StepSrc, shape: &Shape, kind: ReadyKind) -> Option<Action> {
    let n = s.node;
    let path = s.path.as_str();
    let id = s.id.as_str();
    let from = p.ready_from(n, path);
    let model = p.model(n, path);
    let ready = match kind {
        ReadyKind::Classify => {
            let categories: Vec<String> = shape.categories.as_ref()?.keys().cloned().collect();
            let min_confidence = match get_f64(n, "min_confidence", path, p.d) {
                Some(c) if !(0.0..=1.0).contains(&c) => {
                    p.d.at(
                        DiagCode::Parse,
                        &join(path, "min_confidence"),
                        n.get("min_confidence").unwrap_or(n),
                        "`min_confidence` is between 0 and 1",
                    );
                    return None;
                }
                Some(c) => c,
                None => DEFAULT_MIN_CONFIDENCE,
            };
            let language = p.ready_language(n, path).ok()?;
            let (_, src) = from.as_ref()?;
            let ask = match shape.ask.clone() {
                Some(a) => {
                    let text = format!("{CLASSIFY_QUESTION}\n\n{{{{ {src} }}}}");
                    let at = n.get("ask").unwrap_or(n);
                    let q = p.template(&text, at, &join(path, "ask"), None)?;
                    p.declare_ask(AskId::new(id), AskSite::Ready, a, q);
                    Some(AskId::new(id))
                }
                None => None,
            };
            Ready::Classify { categories, min_confidence, ask, language }
        }
        ReadyKind::Guard => Ready::Guard,
        ReadyKind::Extract | ReadyKind::Reply | ReadyKind::Summarize => return None,
    };
    let ((from, _), model) = (from?, model?);
    Some(Action::Ready(ReadyAction { kind: ready, from, model }))
}
