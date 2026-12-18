//! Phase 1 of step loading: the structure of each step (kind, targets, fields), with
//! value positions kept as YAML nodes for phase 3.

use agenz_model::{DiagCode, Dur, Join, LoopSpec, OnError, OnLimit, Span, StepId, Target, Ty};
use indexmap::{IndexMap, IndexSet};

use crate::config::{PromptDir, PromptFile, expect_map, get_bool, get_dur, get_str, get_u32, known_keys, on_limit};
use crate::diags::{Diags, join};
use crate::types::{Resolver, value_type};
use crate::yaml::{Node, NodeKind};

pub(crate) struct Draft<'n> {
    pub id: StepId,
    pub node: &'n Node,
    pub path: String,
    pub span: Span,
    pub kind: DKind<'n>,
    pub timeout: Option<Dur>,
    pub on_timeout: Option<OnLimit>,
    pub loop_spec: Option<LoopSpec>,
    pub next: Option<Target>,
}

pub(crate) struct CaseArm {
    pub key: String,
    pub span: Span,
    pub target: Target,
}

pub(crate) enum DKind<'n> {
    Llm {
        model: Option<String>,
        system: Option<&'n Node>,
        prompt: Option<&'n Node>,
        /// `<prompts>/<step>.md`, when the step has no inline `prompt`.
        prompt_file: Option<PromptFile>,
        /// `<prompts>/<step>.system.md`, when the step has no inline `system`.
        system_file: Option<PromptFile>,
        input: Option<&'n Node>,
        tools: Vec<String>,
        max_tool_rounds: u32,
        response: Option<Ty>,
        output: Option<String>,
    },
    Classify {
        model: Option<String>,
        input: Option<&'n Node>,
        classes: Option<String>,
        descriptions: IndexMap<String, String>,
        min_confidence: Option<f64>,
        on_low_confidence: Option<Target>,
        output: Option<String>,
        cases: Vec<CaseArm>,
    },
    Match {
        on: Option<&'n Node>,
        /// `on` as a plain reference path (`decision`, `x.y`), for narrowing.
        on_path: Option<String>,
        cases: Vec<CaseArm>,
        output: Option<String>,
    },
    Tool {
        tool: Option<String>,
        input: Option<&'n Node>,
        output: Option<String>,
    },
    Custom {
        handler: Option<String>,
    },
    Parallel {
        branches: Vec<Target>,
        join: Join,
        on_error: OnError,
        output: Option<String>,
    },
    Map {
        over: Option<&'n Node>,
        binding: Option<String>,
        body: Option<Target>,
        max_concurrency: u32,
        on_error: OnError,
        output: Option<String>,
    },
    End {
        output: Option<&'n Node>,
    },
}

impl DKind<'_> {
    pub fn type_name(&self) -> &'static str {
        match self {
            DKind::Llm { .. } => "llm",
            DKind::Classify { .. } => "classify",
            DKind::Match { .. } => "match",
            DKind::Tool { .. } => "tool",
            DKind::Custom { .. } => "custom",
            DKind::Parallel { .. } => "parallel",
            DKind::Map { .. } => "map",
            DKind::End { .. } => "end",
        }
    }
    /// The state field written through `output:`.
    pub fn output(&self) -> Option<&str> {
        match self {
            DKind::Llm { output, .. }
            | DKind::Classify { output, .. }
            | DKind::Match { output, .. }
            | DKind::Tool { output, .. }
            | DKind::Parallel { output, .. }
            | DKind::Map { output, .. } => output.as_deref(),
            DKind::Custom { .. } | DKind::End { .. } => None,
        }
    }
    pub fn is_fork(&self) -> bool {
        matches!(self, DKind::Parallel { .. } | DKind::Map { .. })
    }
    /// Whether control continues by `cases` rather than `next`.
    pub fn branches_by_cases(&self) -> bool {
        matches!(self, DKind::Match { .. } | DKind::Classify { .. })
    }
}

impl Draft<'_> {
    /// Targets control may move to from this step, other than fork bodies.
    pub fn flow_targets(&self) -> Vec<&Target> {
        let mut out: Vec<&Target> = vec![];
        if let Some(n) = &self.next {
            out.push(n);
        }
        match &self.kind {
            DKind::Classify { cases, on_low_confidence, .. } => {
                out.extend(cases.iter().map(|c| &c.target));
                out.extend(on_low_confidence.iter());
            }
            DKind::Match { cases, .. } => out.extend(cases.iter().map(|c| &c.target)),
            _ => {}
        }
        out
    }

    /// Step ids jumped to by limits on this step.
    pub fn limit_gotos(&self) -> Vec<&StepId> {
        let mut out = vec![];
        if let Some(OnLimit::Goto(s)) = &self.on_timeout {
            out.push(s);
        }
        if let Some(LoopSpec { on_limit: OnLimit::Goto(s), .. }) = &self.loop_spec {
            out.push(s);
        }
        out
    }

    /// Fork bodies (parallel branches, map body).
    pub fn fork_targets(&self) -> Vec<&Target> {
        match &self.kind {
            DKind::Parallel { branches, .. } => branches.iter().collect(),
            DKind::Map { body: Some(b), .. } => vec![b],
            _ => vec![],
        }
    }

    /// Whether the step has no `next` and continues to the implicit end (or finishes a
    /// branch).
    pub fn falls_through(&self) -> bool {
        self.next.is_none() && !self.kind.branches_by_cases() && !matches!(self.kind, DKind::End { .. })
    }
}

/// Parse a target: `step_id`, `end`, `return` or `{ call: target, then: step_id }`.
pub(crate) fn target(node: &Node, path: &str, ids: &IndexSet<String>, d: &mut Diags) -> Option<Target> {
    let check = |s: &str, p: &str, n: &Node, d: &mut Diags| -> bool {
        if ids.contains(s) {
            true
        } else {
            d.at(DiagCode::UnknownStep, p, n, format!("no step named `{s}`"));
            false
        }
    };
    match &node.kind {
        NodeKind::Str(s) => match s.as_str() {
            "end" => Some(Target::End),
            "return" => Some(Target::Return),
            s if agenz_model::ids::is_ident(s) => check(s, path, node, d).then(|| Target::step(s)),
            s => {
                d.at(
                    DiagCode::Parse,
                    path,
                    node,
                    format!("`{s}` is not a step id, `end`, `return` or `{{ call, then }}`"),
                );
                None
            }
        },
        NodeKind::Map(_) => {
            known_keys(node, path, &["call", "then"], d);
            let call = get_str(node, "call", path, d);
            let then = get_str(node, "then", path, d);
            let Some(call) = call else {
                d.at(DiagCode::Parse, path, node, "a call target needs `call: <step>`");
                return None;
            };
            let cnode = node.get("call").unwrap_or(node);
            if !check(&call, &join(path, "call"), cnode, d) {
                return None;
            }
            let then = match then {
                None => None,
                Some(t) => {
                    let tnode = node.get("then").unwrap_or(node);
                    if !check(&t, &join(path, "then"), tnode, d) {
                        return None;
                    }
                    Some(StepId::new(t))
                }
            };
            Some(Target::Call { target: StepId::new(call), then })
        }
        _ => {
            d.at(DiagCode::Parse, path, node, format!("expected a target, found {}", node.kind_name()));
            None
        }
    }
}

/// Parse `output: $field`.
fn output_field(node: &Node, key: &str, path: &str, state: &IndexSet<String>, d: &mut Diags) -> Option<String> {
    let v = node.get(key)?;
    let p = join(path, key);
    let Some(s) = v.as_str() else {
        d.at(DiagCode::Parse, &p, v, "`output` must be a state field reference like `$answer`");
        return None;
    };
    let Some(name) = s.strip_prefix('$').filter(|n| agenz_model::ids::is_ident(n)) else {
        d.at(DiagCode::Parse, &p, v, format!("`{s}`: `output` must be a state field reference like `$answer`"));
        return None;
    };
    if !state.contains(name) {
        let why = if agenz_model::RESERVED_NAMES.contains(&name) {
            format!("`${name}` is read-only")
        } else {
            format!("no state field `{name}` (declare it under `state`)")
        };
        d.at(DiagCode::UnknownField, &p, v, why);
        return None;
    }
    Some(name.to_string())
}

fn cases(node: &Node, path: &str, ids: &IndexSet<String>, d: &mut Diags) -> Vec<CaseArm> {
    let Some(c) = node.get("cases") else {
        d.at(DiagCode::Parse, path, node, "`cases` is required");
        return vec![];
    };
    let cpath = join(path, "cases");
    let Some(entries) = expect_map(c, &cpath, d) else { return vec![] };
    let mut out = vec![];
    for (k, span, v) in entries {
        if let Some(t) = target(v, &join(&cpath, k), ids, d) {
            out.push(CaseArm { key: k.clone(), span: *span, target: t });
        }
    }
    out
}

/// Warn about `.md` files in the `prompts:` directory that belong to no `llm` step (a
/// renamed step, or a typo in the file name). `README.md` is left alone.
pub(crate) fn unused_prompt_files(p: &PromptDir, drafts: &[Draft], d: &mut Diags) {
    let llm: IndexSet<&str> =
        drafts.iter().filter(|s| matches!(s.kind, DKind::Llm { .. })).map(|s| s.id.as_str()).collect();
    for name in p.files.keys() {
        if name.eq_ignore_ascii_case("readme.md") {
            continue;
        }
        let step = name.strip_suffix(".system.md").or_else(|| name.strip_suffix(".md")).unwrap_or(name);
        if !llm.contains(step) {
            let dir = p.dir.trim_end_matches('/');
            d.push(
                DiagCode::UnusedPromptFile,
                "prompts",
                Some(p.span),
                format!("`{dir}/{name}` is not used: there is no `llm` step named `{step}`"),
            );
        }
    }
}

const COMMON: &[&str] = &["type", "timeout", "on_timeout", "loop", "next"];

fn keys_for(kind: &str) -> &'static [&'static str] {
    match kind {
        "llm" => &["model", "system", "prompt", "input", "tools", "max_tool_rounds", "response", "output"],
        "classify" => {
            &["model", "input", "classes", "descriptions", "min_confidence", "on_low_confidence", "output", "cases"]
        }
        "match" => &["on", "cases", "output"],
        "tool" => &["tool", "input", "output"],
        "custom" => &["handler"],
        "parallel" => &["branches", "join", "on_error", "output"],
        "map" => &["over", "as", "do", "max_concurrency", "on_error", "output"],
        "end" => &["output"],
        _ => &[],
    }
}

fn on_error(node: &Node, path: &str, d: &mut Diags) -> OnError {
    match get_str(node, "on_error", path, d).as_deref() {
        None | Some("fail_fast") => OnError::FailFast,
        Some("collect") => OnError::Collect,
        Some(other) => {
            d.at(
                DiagCode::Parse,
                &join(path, "on_error"),
                node.get("on_error").unwrap_or(node),
                format!("unknown on_error `{other}` (expected fail_fast or collect)"),
            );
            OnError::FailFast
        }
    }
}

/// Parse every step's structure.
pub(crate) fn drafts<'n>(
    steps: &'n Node,
    state: &IndexSet<String>,
    resolver: &Resolver,
    prompts: Option<&PromptDir>,
    d: &mut Diags,
) -> Vec<Draft<'n>> {
    let Some(entries) = expect_map(steps, "steps", d) else { return vec![] };
    let mut ids: IndexSet<String> = IndexSet::new();
    for (id, span, _) in entries {
        let path = join("steps", id);
        if !agenz_model::ids::is_ident(id) {
            d.push(DiagCode::Parse, &path, Some(*span), format!("`{id}` is not a valid step id"));
        } else if matches!(id.as_str(), "end" | "return") {
            d.push(DiagCode::ReservedName, &path, Some(*span), format!("`{id}` is a reserved target name"));
        } else {
            ids.insert(id.clone());
        }
    }
    let mut out = vec![];
    for (id, kspan, node) in entries {
        if !ids.contains(id) {
            continue;
        }
        let path = join("steps", id);
        if expect_map(node, &path, d).is_none() {
            continue;
        }
        let Some(ty) = get_str(node, "type", &path, d) else {
            if node.get("type").is_none() {
                d.at(DiagCode::Parse, &path, node, "`type` is required");
            }
            continue;
        };
        let own = keys_for(&ty);
        if own.is_empty() {
            d.at(
                DiagCode::Parse,
                &join(&path, "type"),
                node.get("type").unwrap_or(node),
                format!("unknown step type `{ty}` (expected llm, classify, match, tool, custom, parallel, map or end)"),
            );
            continue;
        }
        let allowed: Vec<&str> = COMMON.iter().chain(own.iter()).copied().collect();
        known_keys(node, &path, &allowed, d);

        let timeout = get_dur(node, "timeout", &path, d);
        let on_timeout = node.get("on_timeout").and_then(|v| on_limit(v, &join(&path, "on_timeout"), d));
        if let Some(OnLimit::Goto(s)) = &on_timeout {
            if !ids.contains(s.as_str()) {
                d.at(DiagCode::UnknownStep, &join(&path, "on_timeout"), node, format!("no step named `{s}`"));
            } else if s.as_str() == id {
                d.at(DiagCode::Parse, &join(&path, "on_timeout"), node, "`on_timeout` must not target the step itself");
            }
        }
        let loop_spec = node.get("loop").and_then(|l| {
            let lpath = join(&path, "loop");
            expect_map(l, &lpath, d)?;
            known_keys(l, &lpath, &["max_visits", "on_limit"], d);
            let Some(max_visits) = get_u32(l, "max_visits", &lpath, d) else {
                if l.get("max_visits").is_none() {
                    d.at(DiagCode::Parse, &lpath, l, "`loop` needs `max_visits`");
                }
                return None;
            };
            if max_visits == 0 {
                d.at(DiagCode::Parse, &lpath, l, "`max_visits` must be at least 1");
                return None;
            }
            let on_lim = match l.get("on_limit") {
                None => OnLimit::Fail,
                Some(v) => on_limit(v, &join(&lpath, "on_limit"), d)?,
            };
            if let OnLimit::Goto(s) = &on_lim {
                if !ids.contains(s.as_str()) {
                    d.at(DiagCode::UnknownStep, &join(&lpath, "on_limit"), l, format!("no step named `{s}`"));
                    return None;
                }
                if s.as_str() == id {
                    d.at(DiagCode::Parse, &join(&lpath, "on_limit"), l, "`on_limit` must not target the step itself");
                    return None;
                }
            }
            Some(LoopSpec { max_visits, on_limit: on_lim })
        });
        let mut next = None;
        if let Some(n) = node.get("next") {
            if matches!(ty.as_str(), "match" | "classify" | "end") {
                d.at(DiagCode::Parse, &join(&path, "next"), n, format!("a `{ty}` step has no `next`"));
            } else {
                next = target(n, &join(&path, "next"), &ids, d);
            }
        }

        let out_field = |d: &mut Diags| output_field(node, "output", &path, state, d);
        let kind = match ty.as_str() {
            "llm" => {
                let tools = match node.get("tools") {
                    None => vec![],
                    Some(t) => match t.as_seq() {
                        Some(items) => items
                            .iter()
                            .filter_map(|i| match i.as_str() {
                                Some(s) => Some(s.to_string()),
                                None => {
                                    d.at(DiagCode::Parse, &join(&path, "tools"), i, "tool names must be strings");
                                    None
                                }
                            })
                            .collect(),
                        None => {
                            d.at(DiagCode::Parse, &join(&path, "tools"), t, "`tools` must be a list of tool names");
                            vec![]
                        }
                    },
                };
                let response = node.get("response").and_then(|r| value_type(r, &join(&path, "response"), resolver, d));
                // A prompt is written inline or in `<prompts>/<step>.md`, never both.
                let from_file = |field: &str, suffix: &str, d: &mut Diags| {
                    let f = prompts?.file(&format!("{id}{suffix}"))?;
                    match node.get(field) {
                        Some(inline) => {
                            d.at(
                                DiagCode::PromptConflict,
                                &join(&path, field),
                                inline,
                                format!("`{id}` has an inline `{field}` and the file `{}`; keep one of them", f.shown),
                            );
                            None
                        }
                        None => Some(f),
                    }
                };
                let prompt_file = from_file("prompt", ".md", d);
                let system_file = from_file("system", ".system.md", d);
                if node.get("prompt").is_none() && prompt_file.is_none() && node.get("input").is_none() {
                    let hint = match prompts {
                        Some(p) => format!(" (inline, or in `{}/{id}.md`)", p.dir.trim_end_matches('/')),
                        None => String::new(),
                    };
                    d.at(DiagCode::Parse, &path, node, format!("an `llm` step needs `prompt`{hint} or `input`"));
                }
                DKind::Llm {
                    model: get_str(node, "model", &path, d),
                    system: node.get("system"),
                    prompt: node.get("prompt"),
                    prompt_file,
                    system_file,
                    input: node.get("input"),
                    tools,
                    max_tool_rounds: get_u32(node, "max_tool_rounds", &path, d).unwrap_or(5),
                    response,
                    output: out_field(d),
                }
            }
            "classify" => {
                let mut descriptions = IndexMap::new();
                if let Some(ds) = node.get("descriptions") {
                    if let Some(entries) = expect_map(ds, &join(&path, "descriptions"), d) {
                        for (k, _, v) in entries {
                            match v.scalar_text() {
                                Some(t) if !matches!(v.kind, NodeKind::Null) => {
                                    descriptions.insert(k.clone(), t);
                                }
                                _ => d.at(
                                    DiagCode::Parse,
                                    &join(&join(&path, "descriptions"), k),
                                    v,
                                    "a description must be a string",
                                ),
                            }
                        }
                    }
                }
                let min_confidence = match node.get("min_confidence") {
                    None => None,
                    Some(v) => match v.kind {
                        NodeKind::Float(f) if (0.0..=1.0).contains(&f) => Some(f),
                        NodeKind::Int(i) if (0..=1).contains(&i) => Some(i as f64),
                        _ => {
                            d.at(
                                DiagCode::Parse,
                                &join(&path, "min_confidence"),
                                v,
                                "`min_confidence` must be a number from 0 to 1",
                            );
                            None
                        }
                    },
                };
                let on_low =
                    node.get("on_low_confidence").and_then(|v| target(v, &join(&path, "on_low_confidence"), &ids, d));
                if node.get("min_confidence").is_some() != node.get("on_low_confidence").is_some() {
                    d.at(DiagCode::Parse, &path, node, "`min_confidence` and `on_low_confidence` go together");
                }
                if node.get("input").is_none() {
                    d.at(DiagCode::Parse, &path, node, "a `classify` step needs `input`");
                }
                let classes = get_str(node, "classes", &path, d);
                if classes.is_none() && node.get("classes").is_none() {
                    d.at(DiagCode::Parse, &path, node, "a `classify` step needs `classes` (a sum type)");
                }
                DKind::Classify {
                    model: get_str(node, "model", &path, d),
                    input: node.get("input"),
                    classes,
                    descriptions,
                    min_confidence,
                    on_low_confidence: on_low,
                    output: out_field(d),
                    cases: cases(node, &path, &ids, d),
                }
            }
            "match" => {
                let on = node.get("on");
                if on.is_none() {
                    d.at(DiagCode::Parse, &path, node, "a `match` step needs `on`");
                }
                let on_path = on.and_then(|n| n.as_str()).and_then(|s| {
                    if agenz_expr::ask::has_ask(s) {
                        return None;
                    }
                    agenz_expr::parse_expr(s).ok().and_then(|e| e.ref_path())
                });
                DKind::Match { on, on_path, cases: cases(node, &path, &ids, d), output: out_field(d) }
            }
            "tool" => {
                let tool = get_str(node, "tool", &path, d);
                if tool.is_none() && node.get("tool").is_none() {
                    d.at(DiagCode::Parse, &path, node, "a `tool` step needs `tool`");
                }
                DKind::Tool { tool, input: node.get("input"), output: out_field(d) }
            }
            "custom" => {
                let handler = get_str(node, "handler", &path, d);
                if handler.is_none() && node.get("handler").is_none() {
                    d.at(DiagCode::Parse, &path, node, "a `custom` step needs `handler`");
                }
                DKind::Custom { handler }
            }
            "parallel" => {
                let mut branches = vec![];
                match node.get("branches") {
                    None => d.at(DiagCode::Parse, &path, node, "a `parallel` step needs `branches`"),
                    Some(b) => match b.as_seq() {
                        Some(items) if !items.is_empty() => {
                            for (i, it) in items.iter().enumerate() {
                                let bpath = format!("{}[{i}]", join(&path, "branches"));
                                match target(it, &bpath, &ids, d) {
                                    Some(Target::End | Target::Return) => {
                                        d.at(DiagCode::Parse, &bpath, it, "a branch must be a step or a `{ call }`");
                                    }
                                    Some(t) => branches.push(t),
                                    None => {}
                                }
                            }
                        }
                        _ => d.at(DiagCode::Parse, &join(&path, "branches"), b, "`branches` must be a non-empty list"),
                    },
                }
                let join_mode = match node.get("join") {
                    None => Join::All,
                    Some(j) => match &j.kind {
                        NodeKind::Str(s) if s == "all" => Join::All,
                        NodeKind::Str(s) if s == "first" => Join::First,
                        NodeKind::Map(_) => {
                            known_keys(j, &join(&path, "join"), &["at_least"], d);
                            match get_u32(j, "at_least", &join(&path, "join"), d) {
                                Some(n) if n >= 1 && (n as usize) <= branches.len().max(1) => Join::AtLeast(n),
                                _ => {
                                    d.at(
                                        DiagCode::Parse,
                                        &join(&path, "join"),
                                        j,
                                        "`at_least` must be between 1 and the number of branches",
                                    );
                                    Join::All
                                }
                            }
                        }
                        _ => {
                            d.at(
                                DiagCode::Parse,
                                &join(&path, "join"),
                                j,
                                "`join` must be all, first or { at_least: n }",
                            );
                            Join::All
                        }
                    },
                };
                DKind::Parallel { branches, join: join_mode, on_error: on_error(node, &path, d), output: out_field(d) }
            }
            "map" => {
                let over = node.get("over");
                if over.is_none() {
                    d.at(DiagCode::Parse, &path, node, "a `map` step needs `over`");
                }
                let binding = match get_str(node, "as", &path, d) {
                    None => {
                        if node.get("as").is_none() {
                            d.at(DiagCode::Parse, &path, node, "a `map` step needs `as: $name`");
                        }
                        None
                    }
                    Some(s) => match s.strip_prefix('$').filter(|n| agenz_model::ids::is_ident(n)) {
                        Some(n) if agenz_model::RESERVED_NAMES.contains(&n) || state.contains(n) => {
                            d.at(
                                DiagCode::ReservedName,
                                &join(&path, "as"),
                                node.get("as").unwrap_or(node),
                                format!("`${n}` is already a state field or reserved name"),
                            );
                            None
                        }
                        Some(n) => Some(n.to_string()),
                        None => {
                            d.at(DiagCode::Parse, &join(&path, "as"), node, "`as` must be a binding like `$doc`");
                            None
                        }
                    },
                };
                let body = match node.get("do") {
                    None => {
                        d.at(DiagCode::Parse, &path, node, "a `map` step needs `do`");
                        None
                    }
                    Some(b) => match target(b, &join(&path, "do"), &ids, d) {
                        Some(Target::End | Target::Return) => {
                            d.at(DiagCode::Parse, &join(&path, "do"), b, "`do` must be a step or a `{ call }`");
                            None
                        }
                        t => t,
                    },
                };
                let max_concurrency = match get_u32(node, "max_concurrency", &path, d) {
                    Some(0) => {
                        d.at(
                            DiagCode::Parse,
                            &join(&path, "max_concurrency"),
                            node,
                            "`max_concurrency` must be at least 1",
                        );
                        4
                    }
                    Some(n) => n,
                    None => 4,
                };
                DKind::Map {
                    over,
                    binding,
                    body,
                    max_concurrency,
                    on_error: on_error(node, &path, d),
                    output: out_field(d),
                }
            }
            "end" => DKind::End { output: node.get("output") },
            _ => unreachable!("checked above"),
        };
        let _ = get_bool;
        out.push(Draft { id: StepId::new(id), node, path, span: *kspan, kind, timeout, on_timeout, loop_spec, next });
    }
    out
}
