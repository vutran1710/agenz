//! Graph checks over the steps: reachability, cycles, parallel joins, what each branch
//! may write, nesting, overwrites, reads that cannot be satisfied, and the warnings
//! about how runs end.

use std::collections::{BTreeSet, HashSet, VecDeque};

use agenz_model::{Action, DiagCode, FieldType, Next, OnMax, Span, Step, StepId, Target, ToolDecl, TypeTable, Wait};
use indexmap::IndexMap;

use crate::diags::{Diags, join};
use crate::steps::Reads;
use crate::util::{shape, word};
use crate::yaml::Node;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
    /// No `next:`: the step written after.
    Default,
    /// `next: x` or `next: [a, b]`.
    To,
    /// A case of `next:`.
    Case,
    OnError,
    OnMax,
}

/// A `next: [a, b]` site: the step, which case (if any, with its key), and the branch
/// heads.
struct Fork {
    step: usize,
    case: Option<usize>,
    label: Option<String>,
    heads: Vec<usize>,
    join: Option<usize>,
    /// Per branch: the steps it runs before the join.
    regions: Vec<BTreeSet<usize>>,
}

struct Graph {
    n: usize,
    succ: Vec<Vec<(usize, Edge)>>,
}

impl Graph {
    const fn exit(&self) -> usize {
        self.n
    }

    /// Nodes reachable from `start` (inclusive) without entering `blocked`.
    fn reach_without(&self, start: usize, blocked: Option<usize>) -> HashSet<usize> {
        let mut seen = HashSet::new();
        if Some(start) == blocked {
            return seen;
        }
        let mut q = VecDeque::from([start]);
        seen.insert(start);
        while let Some(x) = q.pop_front() {
            if x == self.exit() {
                continue;
            }
            for &(y, _) in &self.succ[x] {
                if Some(y) != blocked && seen.insert(y) {
                    q.push_back(y);
                }
            }
        }
        seen
    }

    /// Nodes reachable from `start` by a path of one edge or more.
    fn reach_after(&self, start: usize) -> HashSet<usize> {
        let mut seen = HashSet::new();
        let mut q: VecDeque<usize> = self.succ[start].iter().map(|(y, _)| *y).collect();
        while let Some(x) = q.pop_front() {
            if !seen.insert(x) || x == self.exit() {
                continue;
            }
            for &(y, _) in &self.succ[x] {
                q.push_back(y);
            }
        }
        seen
    }

    /// Whether every path from `h` to the end goes through `j` (and `h` can reach it).
    fn post_dominates(&self, j: usize, h: usize) -> bool {
        if j == h {
            return true;
        }
        let free = self.reach_without(h, Some(j));
        !free.contains(&self.exit()) && self.reach_without(h, None).contains(&j)
    }
}

fn targets(t: &Target, index: &IndexMap<StepId, usize>, exit: usize, kind: Edge, out: &mut Vec<(usize, Edge)>) {
    match t {
        Target::Step { step } => out.extend(index.get(step).map(|&i| (i, kind))),
        Target::End => out.push((exit, kind)),
        Target::Parallel { branches, .. } => {
            out.extend(branches.iter().filter_map(|b| index.get(b).map(|&i| (i, kind))))
        }
    }
}

fn build(steps: &IndexMap<StepId, Step>) -> (Graph, Vec<Fork>) {
    let n = steps.len();
    let index: IndexMap<StepId, usize> = steps.keys().enumerate().map(|(i, k)| (k.clone(), i)).collect();
    let mut succ = vec![vec![]; n];
    let mut forks = vec![];
    for (i, s) in steps.values().enumerate() {
        let out = &mut succ[i];
        if matches!(s.action, Action::Return { .. }) {
            out.push((n, Edge::To));
        } else {
            match &s.next {
                Next::Default { to } => {
                    out.push((to.as_ref().and_then(|t| index.get(t).copied()).unwrap_or(n), Edge::Default))
                }
                Next::To { target } => {
                    targets(target, &index, n, Edge::To, out);
                    if let Target::Parallel { branches, .. } = target {
                        forks.push(fork(i, None, branches, &index));
                    }
                }
                Next::Cases { cases } => {
                    for (k, c) in cases.iter().enumerate() {
                        targets(&c.target, &index, n, Edge::Case, out);
                        if let Target::Parallel { branches, .. } = &c.target {
                            forks.push(fork(i, Some((k, c.label.as_str())), branches, &index));
                        }
                    }
                }
            }
        }
        if let agenz_model::OnError::Goto(t) = &s.on_error
            && let Some(&j) = index.get(t)
        {
            out.push((j, Edge::OnError));
        }
        if let Some(m) = &s.max_runs {
            match &m.on_max {
                OnMax::Goto(t) => out.extend(index.get(t).map(|&j| (j, Edge::OnMax))),
                OnMax::Stop => out.push((n, Edge::OnMax)),
                OnMax::Fail => {}
            }
        }
    }
    (Graph { n, succ }, forks)
}

fn fork(step: usize, case: Option<(usize, &str)>, branches: &[StepId], index: &IndexMap<StepId, usize>) -> Fork {
    Fork {
        step,
        case: case.map(|(k, _)| k),
        label: case.map(|(_, l)| l.to_string()),
        heads: branches.iter().filter_map(|b| index.get(b).copied()).collect(),
        join: None,
        regions: vec![],
    }
}

fn names(ids: &[&StepId], set: impl IntoIterator<Item = usize>) -> Vec<String> {
    set.into_iter().filter(|&i| i < ids.len()).map(|i| format!("`{}`", ids[i])).collect()
}

/// Run every graph check, and fill in each parallel target's join and `may_write`.
/// `nodes` are the steps as written, in the same order as `steps`.
pub(crate) fn analyze(
    steps: &mut IndexMap<StepId, Step>,
    reads: &[Reads],
    state: &IndexMap<String, FieldType>,
    tools: &IndexMap<String, ToolDecl>,
    types: &TypeTable,
    nodes: &[&Node],
    d: &mut Diags,
) {
    if steps.is_empty() {
        return;
    }
    let (g, mut forks) = build(steps);
    let ids: Vec<StepId> = steps.keys().cloned().collect();
    let id_refs: Vec<&StepId> = ids.iter().collect();
    let path = |i: usize| join("steps", ids[i].as_str());
    let span = |i: usize| Some(steps[i].span);
    // The key `key` of step `i`, as written: its path and span (the step's when absent).
    let key_at = |i: usize, key: &str| -> (String, Option<Span>) {
        let at = nodes.get(i).and_then(|n| n.get(key)).map(|n| n.span);
        (join(&path(i), key), at.or(span(i)))
    };
    // Diagnostics about a parallel group point at the fork: the step's `next:`, or the
    // case whose target it is.
    let fork_at = |f: &Fork| -> (String, Option<Span>) {
        let (next_path, next_span) = key_at(f.step, "next");
        match &f.label {
            Some(label) => {
                let at = nodes.get(f.step).and_then(|n| n.get("next")).and_then(|n| n.get(label)).map(|n| n.span);
                (join(&next_path, label), at.or(next_span))
            }
            None => (next_path, next_span),
        }
    };
    let exit = g.exit();

    // Reachability.
    let reachable = g.reach_without(0, None);
    for (i, id) in ids.iter().enumerate().take(g.n) {
        if !reachable.contains(&i) {
            d.push(
                DiagCode::UnreachableStep,
                &path(i),
                span(i),
                format!(
                    "step `{id}` can never run: no `next:` leads to it and it does not follow a step that falls through"
                ),
            );
        }
    }

    // Cycles: every cycle needs a step with `max_runs`.
    let bounded: Vec<bool> = steps.values().map(|s| s.max_runs.is_some()).collect();
    for scc in sccs(&g, &bounded) {
        let first = *scc.iter().min().expect("non-empty");
        let mut order: Vec<usize> = scc.into_iter().collect();
        order.sort();
        d.push(
            DiagCode::UnboundedCycle,
            &path(first),
            span(first),
            format!(
                "steps {} form a cycle with no `max_runs`: add `max_runs:` (and `on_max:`) to one of them so the loop ends",
                names(&id_refs, order).join(", ")
            ),
        );
    }

    // Joins and branch regions.
    for f in forks.iter_mut() {
        let candidates: Vec<usize> = (0..g.n).filter(|&j| f.heads.iter().all(|&h| g.post_dominates(j, h))).collect();
        let nearest =
            candidates.iter().copied().find(|&j| candidates.iter().all(|&k| k == j || g.post_dominates(k, j)));
        let where_ = match f.case {
            Some(_) => format!("the parallel steps of a case of `{}`", ids[f.step]),
            None => format!("the parallel steps of `{}`", ids[f.step]),
        };
        let heads_shown = names(&id_refs, f.heads.iter().copied()).join(", ");
        let (at_path, at_span) = fork_at(f);
        match nearest {
            None => d.push(
                DiagCode::UnjoinedBranches,
                &at_path,
                at_span,
                format!(
                    "{where_} ({heads_shown}) never meet at one step before the run can end: give them a common `next:` step"
                ),
            ),
            Some(j) if f.heads.contains(&j) => d.push(
                DiagCode::UnjoinedBranches,
                &at_path,
                at_span,
                format!(
                    "{where_}: `{}` is one of the parallel steps and also comes after the others; run it after them instead (`next:` it from each)",
                    ids[j]
                ),
            ),
            Some(j) => {
                f.join = Some(j);
                f.regions = f
                    .heads
                    .iter()
                    .map(|&h| g.reach_without(h, Some(j)).into_iter().filter(|&x| x != exit).collect())
                    .collect();
            }
        }
    }

    // Nesting: at most one level, and an inner group meets before the outer join.
    for (a, inner) in forks.iter().enumerate() {
        let outers: Vec<(usize, usize)> = forks
            .iter()
            .enumerate()
            .filter(|(b, _)| *b != a)
            .filter_map(|(b, o)| o.regions.iter().position(|r| r.contains(&inner.step)).map(|k| (b, k)))
            .collect();
        let (at_path, at_span) = fork_at(inner);
        if outers.len() >= 2 {
            d.push(
                DiagCode::NestingTooDeep,
                &at_path,
                at_span,
                format!(
                    "`{}` starts parallel steps inside parallel steps inside parallel steps; parallel steps nest one level at most",
                    ids[inner.step]
                ),
            );
            continue;
        }
        if let (Some(&(b, k)), Some(ij)) = (outers.first(), inner.join) {
            let outer = &forks[b];
            if !outer.regions[k].contains(&ij) {
                let oj = outer.join.map(|j| ids[j].to_string()).unwrap_or_default();
                d.push(
                    DiagCode::UnjoinedBranches,
                    &at_path,
                    at_span,
                    format!(
                        "the parallel steps of `{}` meet at `{}`, but they must meet before `{oj}`, where the parallel steps of `{}` meet",
                        ids[inner.step], ids[ij], ids[outer.step]
                    ),
                );
            }
        }
    }

    // What each branch may write, and overwrites.
    let saves: Vec<Option<String>> = steps.values().map(|s| s.save.clone()).collect();
    let mut may_writes: Vec<Vec<Vec<String>>> = vec![];
    for f in &forks {
        let mw: Vec<Vec<String>> = f
            .regions
            .iter()
            .map(|r| {
                let mut v: Vec<String> = vec![];
                for &i in r {
                    if let Some(s) = &saves[i]
                        && !v.contains(s)
                    {
                        v.push(s.clone());
                    }
                }
                v
            })
            .collect();
        let mut reported = HashSet::new();
        let (at_path, at_span) = fork_at(f);
        for x in 0..mw.len() {
            for y in x + 1..mw.len() {
                for field in mw[x].iter().filter(|f| mw[y].contains(f)) {
                    if let Some(FieldType::Last { of }) = state.get(field)
                        && reported.insert(field.clone())
                    {
                        d.push(
                            DiagCode::ParallelOverwrite,
                            &at_path,
                            at_span,
                            format!(
                                "`{field}` is written by two parallel steps and would keep only one. Use `list of {}` to keep both (under `state:`)",
                                word(of)
                            ),
                        );
                    }
                }
            }
        }
        may_writes.push(mw);
    }

    // Reads that can never be satisfied.
    let after: Vec<HashSet<usize>> = (0..g.n).map(|i| g.reach_after(i)).collect();
    for (si, r) in reads.iter().enumerate().take(g.n) {
        if !reachable.contains(&si) {
            continue;
        }
        for (field, in_match) in r.before.iter().map(|f| (f, false)).chain(r.in_match.iter().map(|f| (f, true))) {
            if in_match && r.before.contains(field) {
                continue;
            }
            let writers: Vec<usize> = (0..g.n).filter(|&w| saves[w].as_deref() == Some(field.as_str())).collect();
            let ok = writers.iter().any(|&w| after[w].contains(&si) || (in_match && w == si));
            if ok {
                continue;
            }
            let msg = if writers.is_empty() {
                format!("step `{}` reads `${field}`, but no step saves to it", ids[si])
            } else {
                format!(
                    "step `{}` reads `${field}`, but no step that saves it ({}) can run before it",
                    ids[si],
                    names(&id_refs, writers).join(", ")
                )
            };
            d.push(DiagCode::UnresolvableRead, &path(si), span(si), msg);
        }
    }

    // `wait: [a, b]` names steps that can run before the waiting step: each is reached
    // from the first step by some path that does not pass through it.
    for (w, s) in steps.values().enumerate() {
        let Wait::Steps(waited) = &s.wait else { continue };
        if !reachable.contains(&w) {
            continue;
        }
        let before = g.reach_without(0, Some(w));
        let late: Vec<usize> =
            waited.iter().filter_map(|t| ids.iter().position(|x| x == t)).filter(|t| !before.contains(t)).collect();
        if late.is_empty() {
            continue;
        }
        let (at_path, at_span) = key_at(w, "wait");
        let shown = names(&id_refs, late);
        let them = if shown.len() == 1 { "it" } else { "them" };
        d.push(
            DiagCode::UnresolvableRead,
            &at_path,
            at_span,
            format!(
                "step `{w}` waits for {}, which cannot run before it: no path from the first step reaches {them} without passing through `{w}`; remove {them} from `wait:`",
                shown.join(", "),
                w = ids[w],
            ),
        );
    }

    // How runs end.
    let mut ends: Vec<(usize, &'static str)> = vec![];
    for (i, s) in steps.values().enumerate() {
        let ends_here = g.succ[i].iter().any(|&(y, k)| y == exit && k != Edge::OnMax);
        if !ends_here || !reachable.contains(&i) {
            continue;
        }
        if let Action::Tool(t) = &s.action
            && tools.get(&t.tool).is_some_and(|t| t.confirm.is_some())
        {
            d.push(
                DiagCode::EndsOnConfirmedTool,
                &path(i),
                span(i),
                format!(
                    "a run can end right after `{}`, whose tool `{}` asks for confirmation; if the call is declined the run ends with the declined result",
                    ids[i], t.tool
                ),
            );
        }
        if matches!(s.action, Action::Route) {
            continue;
        }
        if let Some(k) = shape(types, &s.result_ty) {
            ends.push((i, k));
        }
    }
    // Reported at the first end, in file order, whose shape differs from an earlier one.
    if let Some(&(other, _)) = ends.iter().find(|(_, k)| *k != ends[0].1) {
        let shown: Vec<String> = ends.iter().map(|(i, k)| format!("`{}` gives {k}", ids[*i])).collect();
        d.push(
            DiagCode::MixedOutput,
            &path(other),
            span(other),
            format!(
                "runs can end with different kinds of results ({}); end every path with a `return:` of one shape",
                shown.join(", ")
            ),
        );
    }

    // Falling through after a case.
    let mut preds: Vec<Vec<Edge>> = vec![vec![]; g.n];
    for (x, out) in g.succ.iter().enumerate() {
        if !reachable.contains(&x) {
            continue;
        }
        for &(y, k) in out {
            if y < g.n {
                preds[y].push(k);
            }
        }
    }
    for (i, s) in steps.values().enumerate() {
        if i == 0 || matches!(s.action, Action::Return { .. }) {
            continue;
        }
        if let Next::Default { to: Some(t) } = &s.next
            && !preds[i].is_empty()
            && preds[i].iter().all(|k| *k == Edge::Case)
        {
            d.push(
                DiagCode::FallthroughAfterBranch,
                &path(i),
                span(i),
                format!(
                    "step `{}` is reached only from a case and falls through to `{t}`, the next step written; add `next: {t}` (or `next: end`) to be explicit",
                    ids[i]
                ),
            );
        }
    }

    // Fill in joins and may_write.
    for (f, mw) in forks.iter().zip(may_writes) {
        let Some(j) = f.join else { continue };
        let step = &mut steps[f.step];
        let target = match (&mut step.next, f.case) {
            (Next::To { target }, None) => target,
            (Next::Cases { cases }, Some(k)) => &mut cases[k].target,
            _ => continue,
        };
        if let Target::Parallel { join, may_write, .. } = target {
            *join = ids[j].clone();
            *may_write = mw;
        }
    }
}

/// Strongly connected parts of the graph without bounded steps that contain a cycle.
fn sccs(g: &Graph, bounded: &[bool]) -> Vec<BTreeSet<usize>> {
    // Tarjan, iterative enough for agent-sized graphs (recursion depth = steps).
    struct T<'a> {
        g: &'a Graph,
        bounded: &'a [bool],
        index: Vec<Option<usize>>,
        low: Vec<usize>,
        on: Vec<bool>,
        stack: Vec<usize>,
        next: usize,
        out: Vec<BTreeSet<usize>>,
    }
    impl T<'_> {
        fn succ(&self, v: usize) -> Vec<usize> {
            self.g.succ[v].iter().map(|(y, _)| *y).filter(|&y| y < self.g.n && !self.bounded[y]).collect()
        }
        fn visit(&mut self, v: usize) {
            self.index[v] = Some(self.next);
            self.low[v] = self.next;
            self.next += 1;
            self.stack.push(v);
            self.on[v] = true;
            for w in self.succ(v) {
                match self.index[w] {
                    None => {
                        self.visit(w);
                        self.low[v] = self.low[v].min(self.low[w]);
                    }
                    Some(iw) if self.on[w] => self.low[v] = self.low[v].min(iw),
                    _ => {}
                }
            }
            if Some(self.low[v]) == self.index[v] {
                let mut comp = BTreeSet::new();
                while let Some(w) = self.stack.pop() {
                    self.on[w] = false;
                    comp.insert(w);
                    if w == v {
                        break;
                    }
                }
                let cyclic = comp.len() > 1 || self.succ(v).contains(&v);
                if cyclic {
                    self.out.push(comp);
                }
            }
        }
    }
    let n = g.n;
    let mut t = T {
        g,
        bounded,
        index: vec![None; n],
        low: vec![0; n],
        on: vec![false; n],
        stack: vec![],
        next: 0,
        out: vec![],
    };
    for v in 0..n {
        if !t.bounded[v] && t.index[v].is_none() {
            t.visit(v);
        }
    }
    t.out
}
