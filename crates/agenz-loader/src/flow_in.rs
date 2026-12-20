//! What each step receives as `$input`, by type, before the steps are compiled.
//!
//! A step receives what the step before it passed on; the first step receives what the
//! user typed (text). A step that only decides or tells (a routing step, a step with
//! only `say:` hooks, `classify`, `guard`) passes on what it received; an ask that takes the person's own words passes on
//! either a choice or text, so untyped; every other step passes on its result. A
//! prompt step's `on_max_tool_rounds:` step gets its work so far ([`Ty::tool_work`]). Where
//! several steps lead into one and pass on different types, its `$input` is untyped and
//! checked when the step runs.

use agenz_model::{ReadyKind, Ty, TypeTable};

use crate::steps::{Act, Shape, StepSrc};
use crate::yaml::{Node, NodeKind};

/// Where a step goes, by edge, from its raw YAML (pass 2 checks the targets).
struct Out<'n> {
    /// `next:` targets (cases, lists, the step written after): carry what it passes on.
    next: Vec<String>,
    /// `on_error:` steps: carry what the step itself received.
    same: Vec<String>,
    /// A prompt step's `on_max_tool_rounds:` step: gets its work so far.
    work: Vec<String>,
    /// `on_error: skip`: the `next:` targets may also get what it received.
    skip: bool,
    /// `split:` targets, each with its value as written.
    split: Vec<(String, &'n Node)>,
}

fn targets(n: &Node, out: &mut Vec<String>) {
    match &n.kind {
        NodeKind::Str(s) => out.push(s.clone()),
        NodeKind::Seq(items) => items.iter().for_each(|i| targets(i, out)),
        NodeKind::Map(entries) => {
            // `{ to: step }` on a classify case, else a map of cases.
            if let Some(to) = n.get("to") {
                targets(to, out);
            } else {
                for (_, _, v) in entries {
                    targets(v, out);
                }
            }
        }
        _ => {}
    }
}

fn outs<'n>(srcs: &[StepSrc<'n>], shapes: &[Shape], i: usize) -> Out<'n> {
    let n = srcs[i].node;
    let mut next = vec![];
    let mut split = vec![];
    if let Some(NodeKind::Map(entries)) = n.get("split").map(|v| &v.kind) {
        split = entries.iter().map(|(k, _, v)| (k.clone(), v)).collect();
    } else if shapes[i].act != Act::Return {
        match n.get("next") {
            Some(t) => targets(t, &mut next),
            None => next.extend(srcs.get(i + 1).map(|s| s.id.clone())),
        }
    }
    let mut same = vec![];
    let mut skip = false;
    // `on_error: { to: step, say: … }`: its target.
    let v = n.get("on_error").map(|v| v.get("to").unwrap_or(v));
    match v.and_then(Node::as_str) {
        Some("skip") => skip = true,
        Some("fail") | None => {}
        Some(s) => same.push(s.to_string()),
    }
    // `on_max:` (a step, or `{ to: step }`) receives what the step would have received.
    let m = n.get("on_max").map(|v| v.get("to").unwrap_or(v));
    if let Some(s) = m.and_then(Node::as_str).filter(|s| *s != "end") {
        same.push(s.to_string());
    }
    let mut work = vec![];
    if matches!(shapes[i].act, Act::Prompt | Act::PromptFromFile) {
        let w = n.get("on_max_tool_rounds").map(|v| v.get("to").unwrap_or(v));
        if let Some(s) = w.and_then(Node::as_str).filter(|s| *s != "end") {
            work.push(s.to_string());
        }
    }
    Out { next, same, skip, work, split }
}

/// What a step passes on, given what it received.
fn passes_on(shape: &Shape, input: &Ty) -> Ty {
    match shape.act {
        Act::Route | Act::Ready(ReadyKind::Classify | ReadyKind::Guard) => input.clone(),
        Act::Ask if shape.ask.as_ref().is_some_and(|a| a.allow_other) => Ty::Json,
        _ => shape.result_ty.clone(),
    }
}

/// What a `split:` value gives its branch, known before compiling: a plain path into
/// the step's result (`$output.billing`, `$<step>.billing`) or `$input` has its type;
/// anything else is untyped (checked when the step runs). A null skips the branch, so
/// the branch's type is never optional.
fn split_value_ty(v: &Node, me: &str, result: &Ty, input: &Ty, types: &TypeTable) -> Ty {
    let Some(text) = v.as_str().map(str::trim) else { return Ty::Json };
    let Some(path) = text.strip_prefix('$') else { return Ty::Json };
    let mut segs = path.split('.');
    let mut ty = match segs.next() {
        Some("output") => result.clone(),
        Some(s) if s == me => result.clone(),
        Some("input") => input.clone(),
        _ => return Ty::Json,
    };
    for seg in segs {
        let ok = |c: char| c.is_ascii_alphanumeric() || c == '_';
        if seg.is_empty() || !seg.chars().all(ok) {
            return Ty::Json;
        }
        match types.record_of(ty.strip_optional()).and_then(|r| r.fields.get(seg)) {
            Some(t) => ty = t.clone(),
            None => return Ty::Json,
        }
    }
    ty.strip_optional().clone()
}

fn join(a: Option<&Ty>, b: &Ty) -> Ty {
    match a {
        None => b.clone(),
        Some(a) if a == b => a.clone(),
        Some(_) => Ty::Json,
    }
}

/// The type of `$input` at each step, in step order. A step nothing leads into (other
/// than the first) receives nothing typed: untyped.
pub(crate) fn input_types(srcs: &[StepSrc], shapes: &[Shape], types: &TypeTable) -> Vec<Ty> {
    let index = |id: &str| srcs.iter().position(|s| s.id == id);
    let outs: Vec<Out> = (0..srcs.len()).map(|i| outs(srcs, shapes, i)).collect();
    let mut ins: Vec<Option<Ty>> = vec![None; srcs.len()];
    if !srcs.is_empty() {
        ins[0] = Some(Ty::String);
    }
    // Types only widen (to untyped), so this settles in a few rounds.
    for _ in 0..=srcs.len() * 2 {
        let mut changed = false;
        for i in 0..srcs.len() {
            let Some(input) = ins[i].clone() else { continue };
            let passed = passes_on(&shapes[i], &input);
            let mut give = |j: usize, t: &Ty, ins: &mut Vec<Option<Ty>>| {
                let new = join(ins[j].as_ref(), t);
                if ins[j].as_ref() != Some(&new) {
                    ins[j] = Some(new);
                    changed = true;
                }
            };
            for t in &outs[i].next {
                if let Some(j) = index(t) {
                    give(j, &passed, &mut ins);
                    if outs[i].skip {
                        give(j, &input, &mut ins);
                    }
                }
            }
            for t in &outs[i].same {
                if let Some(j) = index(t) {
                    give(j, &input, &mut ins);
                }
            }
            for (t, v) in &outs[i].split {
                if let Some(j) = index(t) {
                    give(j, &split_value_ty(v, &srcs[i].id, &shapes[i].result_ty, &input, types), &mut ins);
                }
            }
            for t in &outs[i].work {
                if let Some(j) = index(t) {
                    give(j, &Ty::tool_work(input.clone()), &mut ins);
                }
            }
        }
        if !changed {
            break;
        }
    }
    ins.into_iter().map(|t| t.unwrap_or(Ty::Json)).collect()
}
