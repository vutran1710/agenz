//! Agenz loader: agent YAML text to a validated [`Program`] plus its compiled
//! expressions.
//!
//! The loader does no I/O: it receives source text, and environment variables and
//! model capabilities through [`LoadOptions`].

mod compile;
mod config;
mod diags;
mod graph;
pub mod mermaid;
mod steps;
mod types;
mod typesyn;
pub mod yaml;

use std::collections::HashSet;

use agenz_expr::Compiled;
use agenz_model::{
    AdapterKind, Caps, ClassifyStep, CustomStep, DiagCode, Diagnostic, EndStep, FieldType, GatewayDecl, LlmStep,
    LoadErrors, MapStep, MatchStep, OnError, OnLimit, ParallelStep, Program, Requirements, Step, StepId, StepKind,
    StoreKind, ToolStep, Ty, TypeDef, ValueExpr,
};
use indexmap::{IndexMap, IndexSet};

use crate::compile::{Compile, tn};
use crate::config::{expect_map, get_str, known_keys};
use crate::diags::{Diags, join};
use crate::steps::{CaseArm, DKind, Draft};
use crate::types::{Resolver, record_fields};
use crate::yaml::NodeKind;

/// Known capabilities of a model on a gateway.
pub type CapsFn = dyn Fn(&GatewayDecl, &str) -> Option<Caps>;

/// Reads a `prompts:` directory, given as written in the file: every `.md` file directly
/// in it, as (file name, text), or a message saying why it cannot be read.
pub type PromptsFn = dyn Fn(&str) -> Result<Vec<(String, String)>, String>;

/// What the loader needs from the outside world.
pub struct LoadOptions<'a> {
    /// Environment variables, for `$env.X` in config values.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// Known capabilities of a model on a gateway; `None` when unknown. Without this
    /// callback no capability checks run.
    pub caps: Option<&'a CapsFn>,
    /// Report missing environment variables in config values as errors. When false
    /// they resolve to nothing (for tests and `graph`).
    pub strict_env: bool,
    /// Shown in error reports (usually the file path).
    pub origin: Option<String>,
    /// Reads the `prompts:` directory. Without it an agent that sets `prompts:` fails to
    /// load (there is nowhere to read the files from).
    pub prompts: Option<&'a PromptsFn>,
}

fn no_env(_: &str) -> Option<String> {
    None
}

impl Default for LoadOptions<'_> {
    fn default() -> Self {
        LoadOptions { env: &no_env, caps: None, strict_env: true, origin: None, prompts: None }
    }
}

/// A loaded agent.
#[derive(Debug)]
pub struct Loaded {
    pub program: Program,
    pub compiled: Compiled,
    /// Warnings (errors fail the load).
    pub warnings: Vec<Diagnostic>,
}

const TOP_KEYS: &[&str] = &[
    "agenz",
    "kind",
    "name",
    "version",
    "description",
    "inputs",
    "outputs",
    "types",
    "state",
    "gateways",
    "models",
    "limits",
    "checkpoints",
    "prompts",
    "humans",
    "human_hook", // gone; reported with a pointer to `humans:` below
    "requires",
    "entry",
    "steps",
    "trace_content",
];

/// Run every validation rule and return all diagnostics (errors and warnings).
pub fn validate(src: &str, opts: &LoadOptions) -> Vec<Diagnostic> {
    match load(src, opts) {
        Ok(l) => l.warnings,
        Err(e) => e.diagnostics,
    }
}

/// Load an agent file.
pub fn load(src: &str, opts: &LoadOptions) -> Result<Loaded, LoadErrors> {
    let mut d = Diags::new(src);
    let result = load_inner(src, opts, &mut d);
    let mut diagnostics = std::mem::take(&mut d.items);
    diagnostics
        .sort_by_key(|x| (x.span.map(|s| s.offset).unwrap_or(u32::MAX), x.level == agenz_model::Level::Warning));
    match result {
        Some((program, compiled)) if !diagnostics.iter().any(Diagnostic::is_error) => {
            Ok(Loaded { program, compiled, warnings: diagnostics })
        }
        _ => Err(LoadErrors { origin: opts.origin.clone(), diagnostics }),
    }
}

fn load_inner(src: &str, opts: &LoadOptions, d: &mut Diags) -> Option<(Program, Compiled)> {
    let root = match yaml::parse(src) {
        Ok(n) => n,
        Err(e) => {
            d.push(DiagCode::Parse, "", Some(e.span), format!("invalid YAML: {}", e.message));
            return None;
        }
    };
    if root.as_map().is_none() {
        d.at(DiagCode::Parse, "", &root, "an agent file must be a YAML mapping");
        return None;
    }
    known_keys(&root, "", TOP_KEYS, d);
    if root.get("when").is_some() {
        // Reported by known_keys; `when:` is reserved (D-7).
    }
    match root.get("agenz") {
        None => d.at(DiagCode::Parse, "agenz", &root, "`agenz: 1` is required"),
        Some(v) => {
            if v.kind != NodeKind::Int(1) {
                d.at(
                    DiagCode::Parse,
                    "agenz",
                    v,
                    format!(
                        "unsupported spec version `{}`; this runtime reads `agenz: 1`",
                        v.scalar_text().unwrap_or_else(|| v.kind_name().into())
                    ),
                );
                return None;
            }
        }
    }
    if let Some(k) = get_str(&root, "kind", "", d)
        && k != "agent"
    {
        let msg = if k == "agent_swarm" {
            "`kind: agent_swarm` is reserved and not supported in v1".to_string()
        } else {
            format!("unknown kind `{k}` (expected `agent`)")
        };
        d.at(DiagCode::Parse, "kind", root.get("kind").unwrap_or(&root), msg);
    }
    let name = match get_str(&root, "name", "", d) {
        Some(n) if agenz_model::ids::is_agent_name(&n) => n,
        Some(n) => {
            d.at(
                DiagCode::Parse,
                "name",
                root.get("name").unwrap_or(&root),
                format!("`{n}` is not a valid name ([a-z0-9-]+)"),
            );
            n
        }
        None => {
            if root.get("name").is_none() {
                d.at(DiagCode::Parse, "name", &root, "`name` is required");
            }
            String::new()
        }
    };
    let version = root.get("version").and_then(|v| match &v.kind {
        NodeKind::Str(s) if is_semver(s) => Some(s.clone()),
        _ => {
            d.at(DiagCode::Parse, "version", v, "`version` must be a semantic version like 1.0.0 (quote it if needed)");
            None
        }
    });
    let description = get_str(&root, "description", "", d);
    let trace_content = match root.get("trace_content") {
        None => false,
        Some(v) => match v.kind {
            NodeKind::Bool(b) => b,
            _ => {
                d.at(DiagCode::Parse, "trace_content", v, "`trace_content` must be true or false");
                false
            }
        },
    };
    if let Some(h) = root.get("human_hook") {
        d.at(
            DiagCode::Parse,
            "human_hook",
            h,
            "`human_hook` is gone: a plain `ask(...)` asks the run's caller; declare other people under `humans:` and ask them with `ask:<name>(...)`",
        );
    }
    let humans = config::humans(root.get("humans"), opts, d);

    // Types and state.
    let table = types::declare_types(root.get("types"), d);
    let resolver = Resolver { table: &table };
    let mut fields: IndexMap<String, FieldType> = IndexMap::new();
    if let Some(st) = root.get("state")
        && let Some(entries) = expect_map(st, "state", d)
    {
        for (f, kspan, v) in entries {
            let path = join("state", f);
            if agenz_model::RESERVED_NAMES.contains(&f.as_str()) {
                d.push(
                    DiagCode::ReservedName,
                    &path,
                    Some(*kspan),
                    format!("`{f}` is reserved (`$input`, `$run`, `$env`)"),
                );
                continue;
            }
            if !agenz_model::ids::is_ident(f) || f.starts_with("__") {
                d.push(DiagCode::Parse, &path, Some(*kspan), format!("`{f}` is not a valid field name"));
                continue;
            }
            let te = match types::node_type_expr(v) {
                Ok(t) => t,
                Err(e) => {
                    d.at(DiagCode::Parse, &path, v, e);
                    continue;
                }
            };
            match resolver.field(&te) {
                Ok(ft) => {
                    fields.insert(f.clone(), ft);
                }
                Err((code, msg)) => d.at(code, &path, v, msg),
            }
        }
    }
    let state_tys: IndexMap<String, Ty> = fields.iter().map(|(k, f)| (k.clone(), f.value_ty())).collect();
    let state_names: IndexSet<String> = fields.keys().cloned().collect();
    let inputs = match root.get("inputs") {
        None => IndexMap::new(),
        Some(n) => record_fields(n, "inputs", &resolver, d).unwrap_or_default(),
    };
    let outputs = root.get("outputs").map(|n| record_fields(n, "outputs", &resolver, d).unwrap_or_default());

    // Gateways, models, limits, checkpoints, tool contracts.
    let mut gateways = config::gateways(root.get("gateways"), opts, d);
    let models = config::models(root.get("models"), &mut gateways, opts, d);
    let limits = config::limits(root.get("limits"), d);
    let checkpoints = config::checkpoints(root.get("checkpoints"), opts, d);
    let tools = config::requires(root.get("requires"), &resolver, d);
    let prompt_dir = config::prompts(&root, opts, d);

    // Steps: structure.
    let Some(steps_node) = root.get("steps") else {
        d.at(DiagCode::Parse, "steps", &root, "`steps` is required");
        return None;
    };
    let drafts = steps::drafts(steps_node, &state_names, &resolver, prompt_dir.as_ref(), d);
    if let Some(p) = &prompt_dir {
        steps::unused_prompt_files(p, &drafts, d);
    }
    let step_ids: IndexSet<String> = drafts.iter().map(|s| s.id.to_string()).collect();
    for (key, lim) in [("limits.on_limit", &limits.on_limit), ("limits.on_timeout", &limits.on_timeout)] {
        if let OnLimit::Goto(s) = lim
            && !step_ids.contains(s.as_str())
        {
            d.at(DiagCode::UnknownStep, key, root.get("limits").unwrap_or(&root), format!("no step named `{s}`"));
        }
    }
    if drafts.is_empty() {
        if steps_node.as_map().is_some_and(|m| m.is_empty()) {
            d.at(DiagCode::Parse, "steps", steps_node, "`steps` must have at least one step");
        }
        return None;
    }
    let entry = match get_str(&root, "entry", "", d) {
        Some(e) => match drafts.iter().position(|s| s.id.as_str() == e) {
            Some(i) => i,
            None => {
                d.at(
                    DiagCode::UnknownStep,
                    "entry",
                    root.get("entry").unwrap_or(&root),
                    format!("no step named `{e}`"),
                );
                return None;
            }
        },
        None => {
            if steps_node.as_map().map(<[_]>::len).unwrap_or(0) != 1 {
                d.at(DiagCode::Parse, "entry", &root, "`entry` is required when there is more than one step");
            }
            0
        }
    };

    // Graph analyses.
    let global_gotos: Vec<StepId> = [&limits.on_limit, &limits.on_timeout]
        .into_iter()
        .filter_map(|l| match l {
            OnLimit::Goto(s) if step_ids.contains(s.as_str()) => Some(s.clone()),
            _ => None,
        })
        .collect();
    let g = graph::analyze(&drafts, entry, &global_gotos, d);
    graph::check_parallel_writes(&drafts, &g, &fields, d);

    // Compile.
    let mut c = Compile {
        d,
        compiler: agenz_expr::Compiler::new(),
        types: &table,
        state_tys: &state_tys,
        fields: &fields,
        inputs: &inputs,
        step_ids: &step_ids,
        tools: &tools,
        models: &models,
        gateways: &gateways,
        humans: &humans,
        asks: IndexMap::new(),
        ask_counter: 0,
        opts,
        caps_warned: HashSet::new(),
    };
    let built = build_steps(&mut c, &drafts, &g, outputs.as_ref());
    let asks = std::mem::take(&mut c.asks);
    let compiled = c.compiler.finish();
    let steps = built?;

    // Requirements.
    let mut req = Requirements::default();
    let add = |v: &mut Vec<String>, s: &str| {
        if !v.iter().any(|x| x == s) {
            v.push(s.to_string());
        }
    };
    for s in steps.values() {
        match &s.kind {
            StepKind::Tool(t) => add(&mut req.tools, &t.tool),
            StepKind::Llm(l) => l.tools.iter().for_each(|t| add(&mut req.tools, t)),
            StepKind::Custom(h) => add(&mut req.handlers, &h.handler),
            _ => {}
        }
    }
    for m in models.values() {
        for t in m.targets() {
            if let Some(gw) = gateways.get(&t.gateway)
                && gw.adapter == AdapterKind::Custom
                && let Some(h) = &gw.handler
            {
                add(&mut req.adapters, h);
            }
        }
    }

    let mut program = Program {
        name,
        version,
        description,
        digest: Default::default(),
        inputs,
        outputs,
        types: table.clone(),
        state: fields.clone(),
        gateways: gateways.clone(),
        models: models.clone(),
        limits,
        checkpoints,
        humans,
        tools: tools.clone(),
        entry: drafts[entry].id.clone(),
        steps,
        asks,
        trace_content,
        requirements: req,
    };
    // Without a `checkpoints:` block the host chooses the store (memory by default, which
    // is enough for one process); only a file that pins `memory` itself is warned.
    if program.can_pause() && program.checkpoints.as_ref().is_some_and(|c| c.store == StoreKind::Memory) {
        let first = program.asks.values().next().map(|a| a.id.to_string()).unwrap_or_default();
        d.push(
            DiagCode::PausableWithMemoryStore,
            "checkpoints",
            root.get("checkpoints").map(|n| n.span),
            format!("this agent can pause (`{first}`), but checkpoints use the memory store; paused runs are lost when the process exits"),
        );
    }
    program.digest = program.compute_digest();
    Some((program, compiled))
}

fn is_semver(s: &str) -> bool {
    let core = s.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Locals visible in a step: the map bindings common to every context it runs in.
fn locals_for(g: &graph::Graph, i: usize, map_bindings: &IndexMap<usize, (String, Ty)>) -> IndexMap<String, Ty> {
    let mut out: Option<IndexMap<String, Ty>> = None;
    for ctx in &g.contexts[i] {
        let here: IndexMap<String, Ty> = match ctx.fork().and_then(|f| map_bindings.get(&f)) {
            Some((n, t)) => [(n.clone(), t.clone())].into_iter().collect(),
            None => IndexMap::new(),
        };
        out = Some(match out {
            None => here,
            Some(prev) => prev.into_iter().filter(|(k, v)| here.get(k) == Some(v)).collect(),
        });
    }
    out.unwrap_or_default()
}

fn build_steps(
    c: &mut Compile,
    drafts: &[Draft],
    g: &graph::Graph,
    outputs: Option<&IndexMap<String, Ty>>,
) -> Option<IndexMap<StepId, Step>> {
    let mut ok = true;
    let empty = IndexMap::new();

    // 1. Map element types, so bodies can use the binding.
    let mut map_bindings: IndexMap<usize, (String, Ty)> = IndexMap::new();
    let mut map_over: IndexMap<usize, (ValueExpr, Vec<agenz_model::AskId>)> = IndexMap::new();
    for (i, s) in drafts.iter().enumerate() {
        let DKind::Map { over, binding, .. } = &s.kind else { continue };
        let Some(over) = over else {
            ok = false;
            continue;
        };
        let env = c.env(&empty, &g.narrowed[i]);
        let mut asks = vec![];
        let path = join(&s.path, "over");
        let Some(text) = over.as_str() else {
            c.d.at(DiagCode::Parse, &path, over, "`over` must be an expression like `$docs`");
            ok = false;
            continue;
        };
        match c.expr(&env, text, over, &path, "over", &s.id, &mut asks) {
            Some((e, t)) => {
                let elem = match &t {
                    Ty::List(e) => (**e).clone(),
                    Ty::Json => Ty::Json,
                    other => {
                        c.d.at(
                            DiagCode::TypeMismatch,
                            &path,
                            over,
                            format!("`over` must be a list, found `{}`", tn(other)),
                        );
                        ok = false;
                        continue;
                    }
                };
                if let Some(b) = binding {
                    map_bindings.insert(i, (b.clone(), elem));
                }
                map_over.insert(i, (ValueExpr::Expr(e), asks));
            }
            None => ok = false,
        }
    }

    // 2. Every step.
    let mut kinds: Vec<Option<StepKind>> = Vec::with_capacity(drafts.len());
    let mut values: Vec<Ty> = vec![Ty::Json; drafts.len()];
    let mut step_asks: Vec<Vec<agenz_model::AskId>> = vec![vec![]; drafts.len()];
    for (i, s) in drafts.iter().enumerate() {
        let locals = locals_for(g, i, &map_bindings);
        let env = c.env(&locals, &g.narrowed[i]);
        let mut asks = vec![];
        let built = build_kind(c, s, &env, &mut asks, &mut values[i], &map_over, i, outputs);
        if built.is_none() {
            ok = false;
        }
        kinds.push(built);
        step_asks[i].extend(asks);
    }

    // 3. Fork results and outputs.
    for (i, s) in drafts.iter().enumerate() {
        let Some(kind) = kinds[i].as_mut() else { continue };
        let result_ty = || -> Ty {
            let mut t: Option<Ty> = None;
            for f in g.finishers.get(&i).into_iter().flatten() {
                t = Some(match t {
                    None => values[*f].clone(),
                    Some(prev) => c.types.unify(&prev, &values[*f]),
                });
            }
            t.unwrap_or(Ty::Null)
        };
        let (on_error, out_field) = match &s.kind {
            DKind::Parallel { on_error, output, .. } | DKind::Map { on_error, output, .. } => {
                (*on_error, output.clone())
            }
            _ => continue,
        };
        let r = result_ty();
        let item = if on_error == OnError::Collect { Ty::Result(Box::new(r.clone())) } else { r.clone() };
        let list = Ty::list(item);
        values[i] = list.clone();
        let out_ref = match &out_field {
            Some(f) => match c.check_write(f, &list, &s.path, s.node) {
                Some(o) => Some(o),
                None => {
                    ok = false;
                    None
                }
            },
            None => None,
        };
        match kind {
            StepKind::Parallel(p) => {
                p.result_ty = r;
                p.output = out_ref;
            }
            StepKind::Map(m) => {
                m.result_ty = r;
                m.output = out_ref;
            }
            _ => {}
        }
    }

    // 4. Implicit ends with declared outputs (D-10).
    if let Some(outs) = outputs
        && let Some(&site) = g.implicit_ends.first()
    {
        let s = &drafts[site];
        for (name, ty) in outs {
            match c.state_tys.get(name) {
                Some(ft) if c.types.assignable(ft, ty) => {}
                Some(ft) => {
                    c.d.at(
                        DiagCode::OutputsMismatch,
                        &s.path,
                        s.node,
                        format!("the run can end after `{}` with output `{name}` taken from `${name}`, but `{}` is not `{}`", s.id, tn(ft), tn(ty)),
                    );
                    ok = false;
                }
                None => {
                    c.d.at(
                        DiagCode::OutputsMismatch,
                        &s.path,
                        s.node,
                        format!(
                            "the run can end after `{}` without an `end` step, so output `{name}` must come from a state field `${name}`; add an `end` step with `output:`",
                            s.id
                        ),
                    );
                    ok = false;
                }
            }
        }
    }

    if !ok {
        return None;
    }
    let mut out = IndexMap::new();
    for (i, s) in drafts.iter().enumerate() {
        let kind = kinds[i].take()?;
        out.insert(
            s.id.clone(),
            Step {
                id: s.id.clone(),
                kind,
                timeout: s.timeout,
                on_timeout: s.on_timeout.clone(),
                loop_spec: s.loop_spec.clone(),
                next: s.next.clone(),
                asks: step_asks[i].clone(),
                span: s.span,
            },
        );
    }
    Some(out)
}

/// Validate cases against the type matched on. Returns the arms and wildcard.
fn check_cases(c: &mut Compile, s: &Draft, arms: &[CaseArm], on_ty: &Ty, what: &str) -> Option<agenz_model::Cases> {
    let cpath = join(&s.path, "cases");
    let mut cases = agenz_model::Cases::default();
    for a in arms {
        if a.key == "_" {
            cases.wildcard = Some(a.target.clone());
        } else {
            cases.arms.insert(a.key.clone(), a.target.clone());
        }
    }
    // The keys a value of this type can produce, or None when open-ended.
    let base = on_ty;
    let (keys, type_label): (Option<Vec<String>>, String) = match base {
        Ty::Bool => (Some(vec!["true".into(), "false".into()]), "bool".into()),
        Ty::Named(n) => match c.types.get(n) {
            Some(TypeDef::Sum(sum)) => (Some(sum.variants.keys().cloned().collect()), n.clone()),
            _ => {
                c.d.at(
                    DiagCode::TypeMismatch,
                    &s.path,
                    s.node,
                    format!("cannot {what} on a value of type `{n}` (a record)"),
                );
                return None;
            }
        },
        Ty::OrCustom(inner) => match &**inner {
            Ty::Named(n) if c.types.sum(n).is_some() => {
                let mut k: Vec<String> =
                    c.types.sum(n).map(|s| s.variants.keys().cloned().collect()).unwrap_or_default();
                k.push("custom".into());
                (Some(k), format!("{n} or a custom answer"))
            }
            Ty::Bool => (Some(vec!["true".into(), "false".into(), "custom".into()]), "bool or a custom answer".into()),
            _ => (None, tn(base)),
        },
        Ty::String | Ty::Int | Ty::Json => (None, tn(base)),
        Ty::Optional(_) => {
            c.d.at(
                DiagCode::TypeMismatch,
                &s.path,
                s.node,
                format!("cannot {what} on an optional value (`{}`); give a default with `??`", tn(base)),
            );
            return None;
        }
        other => {
            c.d.at(
                DiagCode::TypeMismatch,
                &s.path,
                s.node,
                format!("cannot {what} on a value of type `{}`", tn(other)),
            );
            return None;
        }
    };
    match keys {
        Some(keys) => {
            let mut ok = true;
            for a in arms {
                if a.key != "_" && !keys.contains(&a.key) {
                    c.d.push(
                        DiagCode::TypeMismatch,
                        &join(&cpath, &a.key),
                        Some(a.span),
                        format!("`{}` is not a case of {type_label} (cases: {})", a.key, keys.join(", ")),
                    );
                    ok = false;
                }
            }
            let missing: Vec<&String> = keys.iter().filter(|k| !cases.arms.contains_key(*k)).collect();
            if cases.wildcard.is_none() && !missing.is_empty() {
                c.d.at(
                    DiagCode::NonExhaustiveMatch,
                    &cpath,
                    s.node.get("cases").unwrap_or(s.node),
                    format!(
                        "cases do not cover {}",
                        missing.iter().map(|m| format!("`{m}`")).collect::<Vec<_>>().join(", ")
                    ),
                );
                ok = false;
            }
            if cases.wildcard.is_some() && !missing.is_empty() {
                let span = arms.iter().find(|a| a.key == "_").map(|a| a.span);
                c.d.push(
                    DiagCode::WildcardHidesVariants,
                    &join(&cpath, "_"),
                    span,
                    format!(
                        "`_` covers {}; listing them keeps the match exhaustive when variants are added",
                        missing.iter().map(|m| format!("`{m}`")).collect::<Vec<_>>().join(", ")
                    ),
                );
            }
            ok.then_some(cases)
        }
        None => {
            if cases.wildcard.is_none() {
                c.d.at(
                    DiagCode::NonExhaustiveMatch,
                    &cpath,
                    s.node.get("cases").unwrap_or(s.node),
                    format!("matching on `{}` needs a `_` case", tn(base)),
                );
                return None;
            }
            Some(cases)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_kind(
    c: &mut Compile,
    s: &Draft,
    env: &agenz_expr::TypeEnv,
    asks: &mut Vec<agenz_model::AskId>,
    value_ty: &mut Ty,
    map_over: &IndexMap<usize, (ValueExpr, Vec<agenz_model::AskId>)>,
    idx: usize,
    outputs: Option<&IndexMap<String, Ty>>,
) -> Option<StepKind> {
    let path = s.path.as_str();
    let node = s.node;
    match &s.kind {
        DKind::Llm {
            model,
            system,
            prompt,
            prompt_file,
            system_file,
            input,
            tools,
            max_tool_rounds,
            response,
            output,
        } => {
            let alias = c.model_for(model.as_deref(), path, node);
            let mut ok = alias.is_some();
            for t in tools {
                if !c.tools.contains_key(t) {
                    c.d.at(
                        DiagCode::UnknownField,
                        &join(path, "tools"),
                        node.get("tools").unwrap_or(node),
                        format!("tool `{t}` is not declared in `requires.tools`"),
                    );
                    ok = false;
                }
            }
            let system = match (system, system_file) {
                (Some(n), _) => {
                    let t = c.template(env, n, &join(path, "system"));
                    ok &= t.is_some();
                    t
                }
                (None, Some(f)) => {
                    let t = c.template_file(env, f, &join(path, "system"), node);
                    ok &= t.is_some();
                    t
                }
                (None, None) => None,
            };
            let prompt = match (prompt, prompt_file) {
                (Some(n), _) => {
                    let t = c.template(env, n, &join(path, "prompt"));
                    ok &= t.is_some();
                    t
                }
                (None, Some(f)) => {
                    let t = c.template_file(env, f, &join(path, "prompt"), node);
                    ok &= t.is_some();
                    t
                }
                (None, None) => None,
            };
            let input = match input {
                Some(n) => match c.value(env, n, &join(path, "input"), "input", &s.id, asks) {
                    Some((v, _)) => Some(v),
                    None => {
                        ok = false;
                        None
                    }
                },
                None => None,
            };
            *value_ty = response.clone().unwrap_or(Ty::String);
            if let Some(a) = &alias {
                c.check_caps(a, response.is_some(), !tools.is_empty(), path, node);
            }
            let out = match output {
                Some(f) => {
                    let o = c.check_write(f, value_ty, path, node);
                    ok &= o.is_some();
                    o
                }
                None => None,
            };
            ok.then(|| {
                StepKind::Llm(LlmStep {
                    model: alias.unwrap_or_default(),
                    system,
                    prompt,
                    input,
                    tools: tools.clone(),
                    max_tool_rounds: *max_tool_rounds,
                    response: response.clone(),
                    output: out,
                })
            })
        }
        DKind::Classify { model, input, classes, descriptions, min_confidence, on_low_confidence, output, cases } => {
            let alias = c.model_for(model.as_deref(), path, node);
            let mut ok = alias.is_some();
            let input = match input {
                Some(n) => match c.value(env, n, &join(path, "input"), "input", &s.id, asks) {
                    Some((v, _)) => Some(v),
                    None => {
                        ok = false;
                        None
                    }
                },
                None => None,
            };
            let classes = classes.clone()?;
            match c.types.sum(&classes) {
                Some(sum) if sum.unit_only() => {
                    for v in sum.variants.keys() {
                        if !descriptions.contains_key(v) {
                            c.d.at(
                                DiagCode::Parse,
                                &join(path, "descriptions"),
                                node.get("descriptions").unwrap_or(node),
                                format!("missing a description for `{v}`"),
                            );
                            ok = false;
                        }
                    }
                    for k in descriptions.keys() {
                        if !sum.variants.contains_key(k) {
                            c.d.at(
                                DiagCode::TypeMismatch,
                                &join(&join(path, "descriptions"), k),
                                node,
                                format!("`{k}` is not a variant of {classes}"),
                            );
                            ok = false;
                        }
                    }
                }
                Some(_) => {
                    c.d.at(
                        DiagCode::TypeMismatch,
                        &join(path, "classes"),
                        node.get("classes").unwrap_or(node),
                        format!("`{classes}` has payload variants; `classify` needs unit variants only"),
                    );
                    return None;
                }
                None => {
                    let code =
                        if c.types.get(&classes).is_some() { DiagCode::TypeMismatch } else { DiagCode::UnknownType };
                    c.d.at(
                        code,
                        &join(path, "classes"),
                        node.get("classes").unwrap_or(node),
                        format!("`classes` must name a sum type; `{classes}` is not one"),
                    );
                    return None;
                }
            }
            let class_ty = Ty::Named(classes.clone());
            *value_ty = class_ty.clone();
            let cases = check_cases(c, s, cases, &class_ty, "classify");
            ok &= cases.is_some();
            if let Some(a) = &alias {
                c.check_caps(a, true, false, path, node);
            }
            let out = match output {
                Some(f) => {
                    let o = c.check_write(f, &class_ty, path, node);
                    ok &= o.is_some();
                    o
                }
                None => None,
            };
            if !ok {
                return None;
            }
            Some(StepKind::Classify(ClassifyStep {
                model: alias?,
                input: input?,
                classes,
                descriptions: descriptions.clone(),
                min_confidence: *min_confidence,
                on_low_confidence: on_low_confidence.clone(),
                output: out,
                cases: cases?,
            }))
        }
        DKind::Match { on, cases, output, .. } => {
            let on = (*on)?;
            let opath = join(path, "on");
            let (on_v, on_ty) = match &on.kind {
                NodeKind::Str(text) => {
                    let (e, t) = c.expr(env, text, on, &opath, "on", &s.id, asks)?;
                    (ValueExpr::Expr(e), t)
                }
                _ => c.value(env, on, &opath, "on", &s.id, asks)?,
            };
            if let ValueExpr::Expr(e) = &on_v
                && e.asks.len() == 1
                && let Some(a) = c.asks.get(&e.asks[0].1)
                && a.select == agenz_model::SelectMode::Many
            {
                c.d.at(DiagCode::TypeMismatch, &opath, on, "`match` on an `ask` needs `select: one`");
                return None;
            }
            *value_ty = on_ty.clone();
            let cases = check_cases(c, s, cases, &on_ty, "match")?;
            let out = match output {
                Some(f) => Some(c.check_write(f, &on_ty, path, node)?),
                None => None,
            };
            Some(StepKind::Match(MatchStep { on: on_v, cases, output: out }))
        }
        DKind::Tool { tool, input, output } => {
            let tool = tool.clone()?;
            let Some(contract) = c.tools.get(&tool).cloned() else {
                c.d.at(
                    DiagCode::UnknownField,
                    &join(path, "tool"),
                    node.get("tool").unwrap_or(node),
                    format!("tool `{tool}` is not declared in `requires.tools`"),
                );
                return None;
            };
            let (input_v, input_ty) = match input {
                Some(n) => c.value(env, n, &join(path, "input"), "input", &s.id, asks)?,
                None => (ValueExpr::Literal { value: serde_json::json!({}) }, Ty::record([])),
            };
            if !c.types.assignable(&input_ty, &contract.input) {
                c.d.at(
                    DiagCode::TypeMismatch,
                    &join(path, "input"),
                    input.unwrap_or(node),
                    format!(
                        "input `{}` does not match the contract of `{tool}`: `{}`",
                        tn(&input_ty),
                        tn(&contract.input)
                    ),
                );
                return None;
            }
            *value_ty = contract.output.clone();
            let out = match output {
                Some(f) => Some(c.check_write(f, &contract.output, path, node)?),
                None => None,
            };
            Some(StepKind::Tool(ToolStep { tool, input: input_v, output: out }))
        }
        DKind::Custom { handler } => {
            *value_ty = Ty::Null;
            Some(StepKind::Custom(CustomStep { handler: handler.clone()? }))
        }
        DKind::Parallel { branches, join: j, on_error, .. } => Some(StepKind::Parallel(ParallelStep {
            branches: branches.clone(),
            join: j.clone(),
            on_error: *on_error,
            output: None,
            result_ty: Ty::Json,
        })),
        DKind::Map { binding, body, max_concurrency, on_error, .. } => {
            let (over, over_asks) = map_over.get(&idx)?.clone();
            asks.extend(over_asks);
            Some(StepKind::Map(MapStep {
                over,
                binding: binding.clone()?,
                body: body.clone()?,
                max_concurrency: *max_concurrency,
                on_error: *on_error,
                output: None,
                result_ty: Ty::Json,
            }))
        }
        DKind::End { output } => {
            let opath = join(path, "output");
            match (output, outputs) {
                (None, None) => Some(StepKind::End(EndStep { output: IndexMap::new(), implicit: true })),
                (None, Some(outs)) => {
                    let mut ok = true;
                    for (name, ty) in outs {
                        match c.state_tys.get(name) {
                            Some(ft) if c.types.assignable(ft, ty) => {}
                            _ => {
                                c.d.at(
                                    DiagCode::OutputsMismatch,
                                    path,
                                    node,
                                    format!("`end` has no `output`, so output `{name}` must come from a state field `${name}` of type `{}`", tn(ty)),
                                );
                                ok = false;
                            }
                        }
                    }
                    ok.then(|| StepKind::End(EndStep { output: IndexMap::new(), implicit: true }))
                }
                (Some(o), None) => {
                    c.d.at(
                        DiagCode::OutputsMismatch,
                        &opath,
                        o,
                        "this `end` has an `output`, but the agent declares no `outputs`",
                    );
                    None
                }
                (Some(o), Some(outs)) => {
                    let Some(entries) = o.as_map() else {
                        c.d.at(DiagCode::Parse, &opath, o, "`output` must map each declared output to a value");
                        return None;
                    };
                    let mut ok = true;
                    let mut map = IndexMap::new();
                    for (k, kspan, v) in entries {
                        let Some(want) = outs.get(k) else {
                            c.d.push(
                                DiagCode::OutputsMismatch,
                                &join(&opath, k),
                                Some(*kspan),
                                format!("`{k}` is not a declared output"),
                            );
                            ok = false;
                            continue;
                        };
                        match c.value(env, v, &join(&opath, k), &format!("output.{k}"), &s.id, asks) {
                            Some((ve, t)) => {
                                if !c.types.assignable(&t, want) {
                                    c.d.at(
                                        DiagCode::TypeMismatch,
                                        &join(&opath, k),
                                        v,
                                        format!("output `{k}` is `{}`, expected `{}`", tn(&t), tn(want)),
                                    );
                                    ok = false;
                                }
                                map.insert(k.clone(), ve);
                            }
                            None => ok = false,
                        }
                    }
                    for k in outs.keys() {
                        if !entries.iter().any(|(e, _, _)| e == k) {
                            c.d.at(DiagCode::OutputsMismatch, &opath, o, format!("output `{k}` is missing"));
                            ok = false;
                        }
                    }
                    ok.then(|| StepKind::End(EndStep { output: map, implicit: false }))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
