//! Phase 2: control-flow analyses over the step graph.
//!
//! Contexts: every step is reached in one or more contexts — the main flow, inside a
//! `call`, at the base of a parallel branch or map body, or inside a call made from a
//! branch. The context decides what `return`, `end` and a missing `next` mean:
//!
//! | Context       | `return`              | `end` / end step   | no `next`          |
//! |---------------|-----------------------|--------------------|--------------------|
//! | main          | `ReturnWithoutCall`   | run ends           | run ends           |
//! | call          | back to `then`        | run ends           | run ends           |
//! | branch base   | branch finishes       | `BranchReachesEnd` | branch finishes    |
//! | branch call   | back to `then`        | `BranchReachesEnd` | branch finishes    |

use std::collections::{HashMap, HashSet};

use agenz_model::{DiagCode, FieldType, StepId, Target};
use indexmap::{IndexMap, IndexSet};

use crate::diags::Diags;
use crate::steps::{DKind, Draft};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Ctx {
    Main,
    Call,
    /// At the base of a branch of the fork step with this index.
    Branch(usize),
    /// Inside the `{ call }` that is itself a branch (its `return` finishes the branch).
    BranchTail(usize),
    /// Inside a call with `then` made within a branch.
    BranchCall(usize),
}

impl Ctx {
    pub fn fork(self) -> Option<usize> {
        match self {
            Ctx::Branch(f) | Ctx::BranchTail(f) | Ctx::BranchCall(f) => Some(f),
            _ => None,
        }
    }
}

pub(crate) struct Graph {
    pub index: HashMap<String, usize>,
    pub contexts: Vec<IndexSet<Ctx>>,
    /// Fork index -> steps whose value finishes a branch (the branch result).
    pub finishers: HashMap<usize, IndexSet<usize>>,
    /// Steps after which the run may end implicitly (no `next`, or `next: end`).
    pub implicit_ends: IndexSet<usize>,
    /// Payload narrowing in force on entry to each step: field path -> variant.
    pub narrowed: Vec<IndexMap<String, String>>,
}

fn idx_of(index: &HashMap<String, usize>, s: &StepId) -> Option<usize> {
    index.get(s.as_str()).copied()
}

pub(crate) fn analyze(drafts: &[Draft], entry: usize, global_gotos: &[StepId], d: &mut Diags) -> Graph {
    let index: HashMap<String, usize> =
        drafts.iter().enumerate().map(|(i, s)| (s.id.as_str().to_string(), i)).collect();
    let n = drafts.len();
    let mut g = Graph {
        index,
        contexts: vec![IndexSet::new(); n],
        finishers: HashMap::new(),
        implicit_ends: IndexSet::new(),
        narrowed: vec![IndexMap::new(); n],
    };

    // --- contexts
    let mut work: Vec<(usize, Ctx)> = vec![(entry, Ctx::Main)];
    for s in global_gotos {
        if let Some(i) = idx_of(&g.index, s) {
            work.push((i, Ctx::Main));
        }
    }
    let mut seen: HashSet<(usize, Ctx)> = HashSet::new();
    while let Some((i, ctx)) = work.pop() {
        if !seen.insert((i, ctx)) {
            continue;
        }
        g.contexts[i].insert(ctx);
        let s = &drafts[i];
        let in_branch = ctx.fork().is_some();
        if in_branch && matches!(s.kind, DKind::End { .. }) {
            let f = &drafts[ctx.fork().unwrap_or(i)];
            d.push(
                DiagCode::BranchReachesEnd,
                &s.path,
                Some(s.span),
                format!(
                    "`end` step reachable inside a branch of `{}`; branches finish with `return` or no `next`",
                    f.id
                ),
            );
        }
        if s.kind.is_fork() {
            if let Some(f) = ctx.fork() {
                d.push(
                    DiagCode::NestedParallel,
                    &s.path,
                    Some(s.span),
                    format!(
                        "`{}` step inside a branch of `{}`: nested parallel or map is not supported in v1",
                        s.kind.type_name(),
                        drafts[f].id
                    ),
                );
            } else {
                for t in s.fork_targets() {
                    handle(&mut g, drafts, &mut work, t, Ctx::Branch(i), true, i, d);
                }
            }
        }
        for t in s.flow_targets() {
            handle(&mut g, drafts, &mut work, t, ctx, false, i, d);
        }
        for t in s.limit_gotos() {
            if let Some(j) = idx_of(&g.index, t) {
                work.push((j, ctx));
            }
        }
        if s.falls_through() {
            match ctx.fork() {
                Some(f) => {
                    g.finishers.entry(f).or_default().insert(i);
                }
                None => {
                    g.implicit_ends.insert(i);
                }
            }
        }
    }

    // --- unreachable steps
    for (i, s) in drafts.iter().enumerate() {
        if g.contexts[i].is_empty() {
            d.push(
                DiagCode::UnreachableStep,
                &s.path,
                Some(s.span),
                format!("step `{}` is not reachable from the entry", s.id),
            );
        }
    }

    // --- subroutines that never return
    let mut reported: HashSet<usize> = HashSet::new();
    for (i, s) in drafts.iter().enumerate() {
        let mut targets = s.flow_targets();
        targets.extend(s.fork_targets());
        for t in targets {
            if let Target::Call { target, then: Some(then) } = t
                && let Some(ti) = idx_of(&g.index, target)
                && !can_return(drafts, &g.index, ti)
                && reported.insert(i)
            {
                d.push(
                    DiagCode::MissingReturn,
                    &s.path,
                    Some(s.span),
                    format!("`{target}` never reaches `return`, so `then: {then}` is never used"),
                );
            }
        }
    }

    unbounded_cycles(drafts, &g.index, d);
    g.narrowed = narrowing(drafts, &g.index, entry, global_gotos);
    g
}

#[allow(clippy::too_many_arguments)]
fn handle(
    g: &mut Graph,
    drafts: &[Draft],
    work: &mut Vec<(usize, Ctx)>,
    t: &Target,
    ctx: Ctx,
    base: bool,
    from: usize,
    d: &mut Diags,
) {
    let s = &drafts[from];
    match t {
        Target::Step { step } => {
            if let Some(j) = idx_of(&g.index, step) {
                work.push((j, ctx));
            }
        }
        Target::End => match ctx.fork() {
            Some(f) => d.push(
                DiagCode::BranchReachesEnd,
                &s.path,
                Some(s.span),
                format!(
                    "`end` reachable inside a branch of `{}`; branches finish with `return` or no `next`",
                    drafts[f].id
                ),
            ),
            None => {
                g.implicit_ends.insert(from);
            }
        },
        Target::Return => match ctx {
            Ctx::Main => d.push(
                DiagCode::ReturnWithoutCall,
                &s.path,
                Some(s.span),
                format!("`return` from `{}` is reachable from the entry without an enclosing `call`", s.id),
            ),
            Ctx::Call | Ctx::BranchCall(_) => {}
            Ctx::Branch(f) | Ctx::BranchTail(f) => {
                g.finishers.entry(f).or_default().insert(from);
            }
        },
        Target::Call { target, then } => {
            let inner = match (ctx, then.is_none() && base) {
                (Ctx::Main | Ctx::Call, _) => Ctx::Call,
                (Ctx::Branch(f), true) => Ctx::BranchTail(f),
                (Ctx::Branch(f) | Ctx::BranchTail(f) | Ctx::BranchCall(f), _) => Ctx::BranchCall(f),
            };
            if let Some(j) = idx_of(&g.index, target) {
                work.push((j, inner));
            }
            match then {
                Some(then) => {
                    if let Some(j) = idx_of(&g.index, then) {
                        work.push((j, ctx));
                    }
                }
                None if base => {}
                None => d.push(
                    DiagCode::MissingReturn,
                    &s.path,
                    Some(s.span),
                    format!(
                        "`{{ call: {target} }}` needs `then: <step>` (only a parallel branch or map body may omit it)"
                    ),
                ),
            }
        }
    }
}

/// Whether some path from step `start` reaches `return` at the same call depth.
fn can_return(drafts: &[Draft], index: &HashMap<String, usize>, start: usize) -> bool {
    let mut stack = vec![start];
    let mut seen = HashSet::new();
    while let Some(i) = stack.pop() {
        if !seen.insert(i) {
            continue;
        }
        let s = &drafts[i];
        for t in s.flow_targets() {
            match t {
                Target::Return => return true,
                Target::Step { step } => stack.extend(idx_of(index, step)),
                Target::Call { then: Some(then), .. } => stack.extend(idx_of(index, then)),
                Target::Call { then: None, .. } | Target::End => {}
            }
        }
        stack.extend(s.limit_gotos().into_iter().filter_map(|t| idx_of(index, t)));
    }
    false
}

/// Every edge of the step graph, for cycle detection.
fn edges(s: &Draft, index: &HashMap<String, usize>) -> Vec<usize> {
    let mut out = vec![];
    let mut targets = s.flow_targets();
    targets.extend(s.fork_targets());
    for t in targets {
        for id in t.step_ids() {
            out.extend(idx_of(index, id));
        }
    }
    out.extend(s.limit_gotos().into_iter().filter_map(|t| idx_of(index, t)));
    out
}

/// Tarjan's strongly connected components; every cycle needs a `loop` bound.
fn unbounded_cycles(drafts: &[Draft], index: &HashMap<String, usize>, d: &mut Diags) {
    let n = drafts.len();
    let adj: Vec<Vec<usize>> = drafts.iter().map(|s| edges(s, index)).collect();
    let mut idx = vec![usize::MAX; n];
    let mut low = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<usize> = vec![];
    let mut counter = 0usize;
    let mut sccs: Vec<Vec<usize>> = vec![];

    // Iterative Tarjan.
    for root in 0..n {
        if idx[root] != usize::MAX {
            continue;
        }
        let mut call: Vec<(usize, usize)> = vec![(root, 0)];
        idx[root] = counter;
        low[root] = counter;
        counter += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(&mut (v, ref mut ei)) = call.last_mut() {
            if *ei < adj[v].len() {
                let w = adj[v][*ei];
                *ei += 1;
                if idx[w] == usize::MAX {
                    idx[w] = counter;
                    low[w] = counter;
                    counter += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    call.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(idx[w]);
                }
            } else {
                call.pop();
                if let Some(&(parent, _)) = call.last() {
                    low[parent] = low[parent].min(low[v]);
                }
                if low[v] == idx[v] {
                    let mut comp = vec![];
                    while let Some(w) = stack.pop() {
                        on_stack[w] = false;
                        comp.push(w);
                        if w == v {
                            break;
                        }
                    }
                    sccs.push(comp);
                }
            }
        }
    }
    for mut comp in sccs {
        let cyclic = comp.len() > 1 || adj[comp[0]].contains(&comp[0]);
        if !cyclic {
            continue;
        }
        if comp.iter().any(|&i| drafts[i].loop_spec.is_some()) {
            continue;
        }
        comp.sort();
        let names: Vec<String> = comp.iter().map(|&i| drafts[i].id.to_string()).collect();
        let first = &drafts[comp[0]];
        d.push(
            DiagCode::UnboundedCycle,
            &first.path,
            Some(first.span),
            format!(
                "cycle through {} has no `loop: {{ max_visits: n }}` on any step",
                names.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(", ")
            ),
        );
    }
}

type Facts = IndexMap<String, String>;

fn kill(facts: &mut Facts, field: &str) {
    let prefix = format!("{field}.");
    facts.retain(|k, _| k != field && !k.starts_with(&prefix));
}

fn meet(a: &Facts, b: &Facts) -> Facts {
    a.iter().filter(|(k, v)| b.get(*k) == Some(*v)).map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// Forward dataflow: which sum-typed paths are known to hold one variant on entry to
/// each step (D-9).
fn narrowing(drafts: &[Draft], index: &HashMap<String, usize>, entry: usize, global_gotos: &[StepId]) -> Vec<Facts> {
    let n = drafts.len();
    let mut ins: Vec<Option<Facts>> = vec![None; n];
    let mut work: Vec<usize> = vec![];
    let feed = |ins: &mut Vec<Option<Facts>>, work: &mut Vec<usize>, j: usize, f: Facts| {
        let new = match &ins[j] {
            None => f,
            Some(old) => meet(old, &f),
        };
        if ins[j].as_ref() != Some(&new) {
            ins[j] = Some(new);
            work.push(j);
        }
    };
    feed(&mut ins, &mut work, entry, Facts::new());
    for g in global_gotos {
        if let Some(j) = idx_of(index, g) {
            feed(&mut ins, &mut work, j, Facts::new());
        }
    }
    while let Some(i) = work.pop() {
        let s = &drafts[i];
        let inn = ins[i].clone().unwrap_or_default();
        let mut out = inn.clone();
        match &s.kind {
            DKind::Custom { .. } | DKind::Parallel { .. } | DKind::Map { .. } => out.clear(),
            k => {
                if let Some(f) = k.output() {
                    kill(&mut out, f);
                }
            }
        }
        let send = |t: &Target, facts: Facts, ins: &mut Vec<Option<Facts>>, work: &mut Vec<usize>| match t {
            Target::Step { step } => {
                if let Some(j) = idx_of(index, step) {
                    feed(ins, work, j, facts);
                }
            }
            Target::Call { target, then } => {
                if let Some(j) = idx_of(index, target) {
                    feed(ins, work, j, facts);
                }
                if let Some(j) = then.as_ref().and_then(|t| idx_of(index, t)) {
                    feed(ins, work, j, Facts::new());
                }
            }
            Target::End | Target::Return => {}
        };
        if let Some(t) = &s.next {
            send(t, out.clone(), &mut ins, &mut work);
        }
        match &s.kind {
            DKind::Match { cases, on_path, output, .. } => {
                for arm in cases {
                    let mut f = out.clone();
                    let is_variant = !matches!(arm.key.as_str(), "_" | "true" | "false" | "custom");
                    if is_variant {
                        if let Some(p) = on_path {
                            f.insert(p.clone(), arm.key.clone());
                        }
                        if let Some(o) = output {
                            f.insert(o.clone(), arm.key.clone());
                        }
                    }
                    send(&arm.target, f, &mut ins, &mut work);
                }
            }
            DKind::Classify { cases, on_low_confidence, .. } => {
                for arm in cases {
                    send(&arm.target, out.clone(), &mut ins, &mut work);
                }
                if let Some(t) = on_low_confidence {
                    send(t, out.clone(), &mut ins, &mut work);
                }
            }
            _ => {}
        }
        for t in s.fork_targets() {
            send(t, inn.clone(), &mut ins, &mut work);
        }
        for t in s.limit_gotos() {
            if let Some(j) = idx_of(index, t) {
                feed(&mut ins, &mut work, j, out.clone());
            }
        }
    }
    ins.into_iter().map(Option::unwrap_or_default).collect()
}

/// Fields written by the steps reachable from `start` inside one branch.
fn branch_writes(drafts: &[Draft], index: &HashMap<String, usize>, start: &Target) -> IndexSet<String> {
    let mut out = IndexSet::new();
    let mut stack: Vec<usize> = start.step_ids().into_iter().filter_map(|s| idx_of(index, s)).collect();
    let mut seen = HashSet::new();
    while let Some(i) = stack.pop() {
        if !seen.insert(i) {
            continue;
        }
        let s = &drafts[i];
        if s.kind.is_fork() {
            continue;
        }
        if let Some(f) = s.kind.output() {
            out.insert(f.to_string());
        }
        for t in s.flow_targets() {
            stack.extend(t.step_ids().into_iter().filter_map(|x| idx_of(index, x)));
        }
        stack.extend(s.limit_gotos().into_iter().filter_map(|t| idx_of(index, t)));
    }
    out
}

/// `NonCommutativeParallel`: fields written by two or more branches need a commutative
/// reducer. Every field written in a map body is written by every item's branch.
pub(crate) fn check_parallel_writes(drafts: &[Draft], g: &Graph, state: &IndexMap<String, FieldType>, d: &mut Diags) {
    for s in drafts {
        let (sets, is_map): (Vec<IndexSet<String>>, bool) = match &s.kind {
            DKind::Parallel { branches, .. } => {
                (branches.iter().map(|b| branch_writes(drafts, &g.index, b)).collect(), false)
            }
            DKind::Map { body: Some(b), .. } => (vec![branch_writes(drafts, &g.index, b)], true),
            _ => continue,
        };
        let mut count: IndexMap<String, usize> = IndexMap::new();
        for set in &sets {
            for f in set {
                *count.entry(f.clone()).or_default() += if is_map { 2 } else { 1 };
            }
        }
        for (f, c) in count {
            if c < 2 {
                continue;
            }
            if let Some(ft) = state.get(&f)
                && !ft.commutative()
            {
                let who =
                    if is_map { "every item of the map body".to_string() } else { "two or more branches".to_string() };
                d.push(
                    DiagCode::NonCommutativeParallel,
                    &s.path,
                    Some(s.span),
                    format!(
                        "state field `{f}` is written by {who} of `{}`, but its reducer is not commutative (use set, sum, max, min or a map of those)",
                        s.id
                    ),
                );
            }
        }
    }
}
