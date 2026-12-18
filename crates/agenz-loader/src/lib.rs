//! Agenz loader: agent YAML text to a validated [`Program`] plus its compiled
//! expressions and templates.
//!
//! The loader does no I/O: it receives the file's text, and environment variables,
//! model capabilities and the prompts folder through [`LoadOptions`].

mod decls;
mod diags;
mod env;
mod flow_in;
mod graph;
pub mod mermaid;
mod names;
mod prompts;
mod steps;
mod types;
mod util;
pub mod yaml;

use agenz_expr::{Compiled, Compiler, TypeEnv};
use agenz_model::{
    Action, Caps, DiagCode, Diagnostic, FieldType, GatewayDecl, GatewayKind, Level, LoadErrors, MaxRuns, ModelDecl,
    Next, OnError, OnMax, Program, ReadyKind, Requirements, Step, StepId, Target, ToolRunner, Ty, channel_kind,
};
use indexmap::{IndexMap, IndexSet};

use crate::diags::{Diags, join};
use crate::steps::{Act, Decls, Pass2, Reads, Shape, StepSrc};
use crate::util::{expect_map, get_str, word};
use crate::yaml::NodeKind;

pub use crate::prompts::DEFAULT_PROMPTS;
pub use crate::util::did_you_mean;

/// The file name of an agent kept in its own folder (`support/agent.yaml`).
pub const AGENT_FILE: &str = "agent.yaml";
/// The suffix of an agent file (`support.agent.yaml`).
pub const AGENT_SUFFIX: &str = ".agent.yaml";

/// Whether a file name names an agent file: `*.agent.yaml` or `agent.yaml`.
pub fn is_agent_file(name: &str) -> bool {
    name == AGENT_FILE || (name.ends_with(AGENT_SUFFIX) && name.len() > AGENT_SUFFIX.len())
}

/// Known capabilities of a model on a gateway; `None` when unknown.
pub type CapsFn = dyn Fn(&GatewayDecl, &str) -> Option<Caps>;

/// Reads a prompts folder, given as written (`./prompts`), relative to the agent file:
/// every file under it, recursively, as (path relative to the folder with `/`
/// separators, text): `("plan.md", ..)`, `("partials/report-format.md", ..)`.
/// `Ok(None)` when the folder does not exist; `Err` with a message when it cannot be
/// read.
pub type PromptsFn = dyn Fn(&str) -> Result<Option<Vec<(String, String)>>, String>;

/// What the loader needs from the outside world.
pub struct LoadOptions<'a> {
    /// Environment variables, for `$env.X` in config values.
    pub env: &'a dyn Fn(&str) -> Option<String>,
    /// Known capabilities of a model on a gateway. Without this callback no capability
    /// checks run.
    pub caps: Option<&'a CapsFn>,
    /// Report missing environment variables in config values as errors. When false
    /// they resolve to nothing (for tests and `graph`).
    pub strict_env: bool,
    /// Shown in error reports (usually the file path).
    pub origin: Option<String>,
    /// Reads the prompts folder. Without it, `prompts: <folder>` fails to load and the
    /// default `./prompts` is not looked for (the agent did not come from a file).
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
    "name",
    "version",
    "description",
    "prompts",
    "model",
    "models",
    "gateways",
    "state",
    "types",
    "tools",
    "ask",
    "limits",
    "checkpoints",
    "steps",
    "trace_content",
];

/// Keys of the earlier format, with what to write instead.
const OLD_KEYS: &[(&str, &str)] = &[
    ("agenz", "there is no format-version field; remove it"),
    ("kind", "remove it: an agent file always describes one agent"),
    ("inputs", "there is no `inputs`: the input is one text, `$input`, and app facts are `$context.<key>`"),
    ("outputs", "there is no `outputs`: a run's output is its last step's result; end with `return:` to shape it"),
    ("entry", "there is no `entry`: a run starts at the first step written"),
    ("humans", "people are declared under `ask:`"),
    ("requires", "declare tools under `tools:`; a tool with no runner (`{}`) is provided by the app"),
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
    diagnostics.sort_by_key(|x| (x.span.map(|s| s.offset).unwrap_or(u32::MAX), x.level == Level::Warning));
    match result {
        Some((program, compiled)) if !diagnostics.iter().any(Diagnostic::is_error) => {
            Ok(Loaded { program, compiled, warnings: diagnostics })
        }
        _ => Err(LoadErrors { origin: opts.origin.clone(), diagnostics }),
    }
}

fn is_semver(s: &str) -> bool {
    let core = s.split(['-', '+']).next().unwrap_or_default();
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// A duplicate key reported by the YAML parser, as `DuplicateStep` when it is a step.
fn yaml_error(src: &str, e: &yaml::YamlError, d: &mut Diags) {
    let msg = e.message.to_lowercase();
    if msg.contains("duplicate") {
        // Find the parent key of the duplicated line by indentation.
        let line = e.span.line as usize;
        let lines: Vec<&str> = src.lines().collect();
        if line >= 1 && line <= lines.len() {
            let indent = |l: &str| l.len() - l.trim_start().len();
            let here = lines[line - 1];
            let key = here.trim_start().split(':').next().unwrap_or_default().trim().to_string();
            let mine = indent(here);
            let parent = lines[..line - 1]
                .iter()
                .rev()
                .find(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#') && indent(l) < mine)
                .map(|l| l.trim().trim_end_matches(':').to_string());
            if mine > 0 && parent.as_deref() == Some("steps") {
                d.push(
                    DiagCode::DuplicateStep,
                    &join("steps", &key),
                    Some(e.span),
                    format!("step `{key}` is written twice; step names are unique (rename one)"),
                );
                return;
            }
        }
    }
    d.push(DiagCode::Parse, "", Some(e.span), format!("invalid YAML: {}", e.message));
}

fn load_inner(src: &str, opts: &LoadOptions, d: &mut Diags) -> Option<(Program, Compiled)> {
    let root = match yaml::parse(src) {
        Ok(n) => n,
        Err(e) => {
            yaml_error(src, &e, d);
            return None;
        }
    };
    let Some(top) = root.as_map() else {
        d.at(DiagCode::Parse, "", &root, "an agent file is a YAML mapping with `name`, `model` and `steps`");
        return None;
    };
    for (k, span, _) in top {
        if TOP_KEYS.contains(&k.as_str()) {
            continue;
        }
        let msg = match OLD_KEYS.iter().find(|(o, _)| o == k) {
            Some((_, hint)) => format!("unknown key `{k}`: {hint}"),
            None => format!("unknown key `{k}`{}", did_you_mean(k, TOP_KEYS)),
        };
        d.push(DiagCode::Parse, k, Some(*span), msg);
    }
    let name = match get_str(&root, "name", "", d) {
        Some(n) if agenz_model::ids::is_agent_name(&n) => n,
        Some(n) => {
            d.at(
                DiagCode::Parse,
                "name",
                root.get("name").unwrap_or(&root),
                format!("`{n}` is not a valid name: lowercase letters, digits and dashes"),
            );
            n
        }
        None => {
            if root.get("name").is_none() {
                d.at(DiagCode::Parse, "name", &root, "`name` is required: lowercase letters, digits and dashes");
            }
            String::new()
        }
    };
    let version = root.get("version").and_then(|v| match &v.kind {
        NodeKind::Str(s) if is_semver(s) => Some(s.clone()),
        _ => {
            d.at(DiagCode::Parse, "version", v, "`version` is a semantic version like 1.0.0 (quote it if needed)");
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

    let mut types = types::types_block(root.get("types"), d);
    names::check_names(&root, &types, d);
    let people = decls::people(root.get("ask"), opts, d);
    let mut gateways = decls::gateways(root.get("gateways"), opts, d);
    let models = decls::models(&root, &mut gateways, opts, d);
    let (tools, confirms) = decls::tools(root.get("tools"), &types, opts, d);
    let limits = decls::limits(root.get("limits"), d);
    let (checkpoints, pinned_memory) = decls::checkpoints(root.get("checkpoints"), opts, d);
    let mut prompts = prompts::Prompts::load(&root, opts, d);

    // Steps.
    let Some(steps_node) = root.get("steps") else {
        d.at(DiagCode::Parse, "steps", &root, "`steps` is required: the named steps of the agent");
        return None;
    };
    let entries = expect_map(steps_node, "steps", d)?;
    if entries.is_empty() {
        d.at(DiagCode::Parse, "steps", steps_node, "`steps` needs at least one step");
        return None;
    }
    let mut srcs: Vec<StepSrc> = vec![];
    for (id, span, node) in entries {
        let path = join("steps", id);
        if agenz_model::RESERVED_NAMES.contains(&id.as_str()) {
            d.push(
                DiagCode::ReservedName,
                &path,
                Some(*span),
                format!("`{id}` is a reserved name; name the step something else"),
            );
            continue;
        }
        if !agenz_model::ids::is_ident(id) || id.starts_with("__") {
            d.push(
                DiagCode::Parse,
                &path,
                Some(*span),
                format!("`{id}` is not a valid step name (letters, digits, `_`)"),
            );
            continue;
        }
        srcs.push(StepSrc { id: id.clone(), span: *span, node, path });
    }
    let dc = Decls { types: &types, people: &people, prompts: &prompts };
    let shapes: Vec<Shape> = srcs.iter().map(|s| steps::shape(s, &dc, d)).collect();
    steps::add_category_types(&mut types, &srcs, &shapes);
    if models.is_empty()
        && root.get("model").is_none()
        && root.get("models").is_none()
        && let Some((s, _)) =
            srcs.iter().zip(&shapes).find(|(_, sh)| matches!(sh.act, Act::Prompt | Act::PromptFromFile | Act::Ready(_)))
    {
        d.at(
            DiagCode::Parse,
            "model",
            &root,
            format!("`model` is required: step `{}` calls a model (e.g. `model: anthropic/claude-haiku-5-5`)", s.id),
        );
    }
    let state = infer_state(root.get("state"), &srcs, &shapes, &types, d);
    let input_tys = flow_in::input_types(&srcs, &shapes);

    // Pass 2.
    let state_tys: IndexMap<String, Ty> = state.iter().map(|(k, f)| (k.clone(), f.value_ty())).collect();
    let ids: Vec<String> = srcs.iter().map(|s| s.id.clone()).collect();
    let id_set: IndexSet<String> = ids.iter().cloned().collect();
    let env = TypeEnv::new(&types, &state_tys, &id_set);
    let mut compiler = Compiler::new();
    let mut asks = IndexMap::new();
    let mut handlers: Vec<String> = vec![];
    let mut steps: IndexMap<StepId, Step> = IndexMap::new();
    let mut reads: Vec<Reads> = vec![];
    let mut all_ok = true;
    {
        let mut p2 = Pass2::new(
            d,
            &mut compiler,
            env,
            &types,
            &state,
            &ids,
            &people,
            &tools,
            &models,
            &mut prompts,
            &mut asks,
            &mut handlers,
        );
        for spec in &confirms {
            p2.confirm(spec, tools.get(&spec.tool).and_then(|t| t.input.as_ref()));
        }
        for (i, (s, sh)) in srcs.iter().zip(&shapes).enumerate() {
            p2.env.input = input_tys[i].clone();
            match p2.step(i, s, sh) {
                Some((step, r)) => {
                    steps.insert(step.id.clone(), step);
                    reads.push(r);
                }
                None => all_ok = false,
            }
        }
    }
    prompts.report_unused(d);
    if !all_ok || steps.is_empty() {
        return None;
    }
    let nodes: Vec<&yaml::Node> = srcs.iter().map(|s| s.node).collect();
    graph::analyze(&mut steps, &reads, &state, &tools, &types, &nodes, d);
    join_input(&steps, &reads, &srcs, d);

    // Capabilities.
    if let Some(caps_fn) = opts.caps {
        let caps = model_caps(&root, &models, &gateways, caps_fn, d);
        for (s, src) in steps.values().zip(&srcs) {
            // What the step needs of its model, each at the key that asks for it.
            let (model, needs) = match &s.action {
                Action::Prompt(p) => {
                    let mut needs = vec![];
                    if p.returns.is_some() {
                        needs.push(("returns", CapNeed::Json));
                    }
                    if !p.tools.is_empty() {
                        needs.push(("tools", CapNeed::Tools));
                    }
                    (&p.model, needs)
                }
                Action::Ready(r) => match r.kind.kind() {
                    ReadyKind::Classify | ReadyKind::Guard | ReadyKind::Extract => {
                        (&r.model, vec![("type", CapNeed::Json)])
                    }
                    ReadyKind::Reply | ReadyKind::Summarize => continue,
                },
                _ => continue,
            };
            for (key, need) in needs {
                let at = src.node.get(key).unwrap_or(src.node);
                missing_caps(model, need, key, &join(&src.path, key), at, &models, &caps, d);
            }
        }
    }
    if pinned_memory && !asks.is_empty() {
        d.at(
            DiagCode::PausableWithMemoryStore,
            "checkpoints",
            root.get("checkpoints").unwrap_or(&root),
            "this agent can pause to ask people, but `checkpoints: memory` loses paused runs when the process exits; use `sqlite`",
        );
    }

    let requirements = Requirements {
        tools: tools.values().filter(|t| t.runner == ToolRunner::App).map(|t| t.name.clone()).collect(),
        handlers: handlers.clone(),
        people: people.values().filter(|p| p.channel.kind == channel_kind::APP).map(|p| p.name.clone()).collect(),
        adapters: gateways.values().filter(|g| g.kind == GatewayKind::Custom).map(|g| g.name.clone()).collect(),
    };
    let mut program = Program {
        name,
        version,
        description,
        digest: Default::default(),
        types,
        state,
        gateways,
        models,
        limits,
        checkpoints,
        people,
        tools,
        handlers,
        steps,
        asks,
        trace_content,
        requirements,
    };
    program.digest = program.compute_digest();
    Some((program, compiler.finish()))
}

/// A step where parallel branches join has no single previous step, so it cannot read
/// `$input` (`JoinInput`).
fn join_input(steps: &IndexMap<StepId, Step>, reads: &[Reads], srcs: &[StepSrc], d: &mut Diags) {
    // Where parallel branches meet, a step has no single previous step: it receives
    // nothing. So does every step it hands its input on to (a routing step, `say`,
    // `classify`, `guard`, `on_error: skip`, `on_error:` and `on_max:` steps): `from[i]`
    // names the join step `i` gets its nothing from.
    let mut from: Vec<Option<StepId>> = vec![None; steps.len()];
    let mut work: Vec<usize> = vec![];
    for s in steps.values() {
        for t in next_targets(&s.next) {
            if let Target::Parallel { join, .. } = t
                && let Some(j) = steps.get_index_of(join)
                && from[j].is_none()
            {
                from[j] = Some(join.clone());
                work.push(j);
            }
        }
    }
    while let Some(i) = work.pop() {
        let s = &steps[i];
        let mut to: Vec<&StepId> = vec![];
        let passes_input = matches!(s.action, Action::Route | Action::Say(_))
            || matches!(&s.action, Action::Ready(r) if matches!(r.kind.kind(), ReadyKind::Classify | ReadyKind::Guard));
        if passes_input || s.on_error == OnError::Skip {
            if let Next::Default { to: Some(t) } = &s.next {
                to.push(t);
            }
            for t in next_targets(&s.next) {
                match t {
                    Target::Step { step } => to.push(step),
                    Target::Parallel { branches, .. } => to.extend(branches),
                    Target::End => {}
                }
            }
        }
        if let OnError::Goto(t) = &s.on_error {
            to.push(t);
        }
        if let Some(MaxRuns { on_max: OnMax::Goto(t), .. }) = &s.max_runs {
            to.push(t);
        }
        for t in to {
            if let Some(k) = steps.get_index_of(t)
                && from[k].is_none()
            {
                from[k] = from[i].clone();
                work.push(k);
            }
        }
    }
    for (i, (id, _)) in steps.iter().enumerate() {
        let Some(j) = &from[i] else { continue };
        if !reads.get(i).is_some_and(|r| r.input) {
            continue;
        }
        let why = if j == id {
            format!("parallel branches meet at `{j}`, so it has no single previous step to receive `$input` from")
        } else {
            format!(
                "parallel branches meet at `{j}`, which receives nothing, and the steps from there to `{id}` \
                 pass that on, so `{id}` has no `$input`"
            )
        };
        let src = &srcs[i];
        d.push(
            DiagCode::JoinInput,
            &src.path,
            Some(src.span),
            format!(
                "{why}; read the branches' results by name instead (`$a`, `$b`), or give a ready-made step `from:`"
            ),
        );
    }
}

/// The places a `next:` can send a run, other than the step written after.
fn next_targets(next: &Next) -> Vec<&Target> {
    match next {
        Next::To { target } => vec![target],
        Next::Cases { cases } => cases.iter().map(|c| &c.target).collect(),
        Next::Default { .. } => vec![],
    }
}

/// Every state field: `state:` declarations, then step results under their `save`
/// names (latest value wins unless declared).
fn infer_state(
    node: Option<&yaml::Node>,
    srcs: &[StepSrc],
    shapes: &[Shape],
    types: &agenz_model::TypeTable,
    d: &mut Diags,
) -> IndexMap<String, FieldType> {
    let mut declared: IndexMap<String, FieldType> = IndexMap::new();
    if let Some(node) = node
        && let Some(entries) = expect_map(node, "state", d)
    {
        for (f, span, v) in entries {
            let path = join("state", f);
            if agenz_model::RESERVED_NAMES.contains(&f.as_str()) {
                d.push(
                    DiagCode::ReservedName,
                    &path,
                    Some(*span),
                    format!("`{f}` is a reserved name; name the field something else"),
                );
                continue;
            }
            if !agenz_model::ids::is_ident(f) {
                d.push(
                    DiagCode::Parse,
                    &path,
                    Some(*span),
                    format!("`{f}` is not a valid field name (letters, digits, `_`)"),
                );
                continue;
            }
            if let Some(ft) = types::state_word(v, &path, types, d) {
                declared.insert(f.clone(), ft);
            }
        }
    }
    let mut out = declared.clone();
    for (s, sh) in srcs.iter().zip(shapes) {
        let Some(field) = &sh.save else { continue };
        if sh.act == Act::Invalid {
            continue;
        }
        let r = &sh.result_ty;
        match declared.get(field) {
            Some(ft) => {
                if !ft.accepts(types, r) {
                    // At `save:` when written; a step that saves under its own name, at the step.
                    let (path, at) = match s.node.get("save") {
                        Some(v) => (join(&s.path, "save"), v),
                        None => (s.path.clone(), s.node),
                    };
                    d.at(
                        DiagCode::TypeMismatch,
                        &path,
                        at,
                        format!("step `{}` gives {}, which `{field}` ({}) cannot hold", s.id, word(r), field_word(ft)),
                    );
                }
            }
            None => {
                let ft = match out.get(field) {
                    Some(FieldType::Last { of }) => FieldType::Last { of: types.unify(of, r) },
                    _ => FieldType::Last { of: r.clone() },
                };
                out.insert(field.clone(), ft);
            }
        }
    }
    out
}

fn field_word(ft: &FieldType) -> String {
    match ft {
        FieldType::Last { of } => word(of),
        FieldType::List { of } => format!("list of {}", word(of)),
        FieldType::Set { of } => format!("unique list of {}", word(of)),
        FieldType::Sum { .. } => "total".into(),
        FieldType::Max { .. } => "highest".into(),
        FieldType::Min { .. } => "lowest".into(),
        FieldType::Map { inner, .. } => format!("map of {}", field_word(inner)),
    }
}

/// A capability a step needs of its model.
#[derive(Clone, Copy)]
enum CapNeed {
    /// Structured output: `returns:`, and the ready-made steps that need it.
    Json,
    /// Tool calls: `tools:`.
    Tools,
}

/// Each model's capabilities from the table (`None` when unknown), with an
/// `UnknownModelCaps` warning at every model the table does not know, used or not.
/// Models on a custom gateway, or on one that does not exist (reported), are not looked
/// up.
fn model_caps(
    root: &yaml::Node,
    models: &IndexMap<String, ModelDecl>,
    gateways: &IndexMap<String, GatewayDecl>,
    caps_fn: &CapsFn,
    d: &mut Diags,
) -> IndexMap<String, Option<Caps>> {
    let mut out = IndexMap::new();
    for (name, m) in models {
        let Some(g) = gateways.get(&m.gateway).filter(|g| g.kind != GatewayKind::Custom) else { continue };
        let caps = caps_fn(g, &m.model);
        if caps.is_none() {
            let (path, at) = match root.get("models").and_then(|n| n.get(name)) {
                Some(n) => (join("models", name), n),
                None => ("model".to_string(), root.get("model").unwrap_or(root)),
            };
            d.at(
                DiagCode::UnknownModelCaps,
                &path,
                at,
                format!(
                    "the capabilities of `{}` on `{}` are unknown; assuming it supports structured output and tool calls",
                    m.model, m.gateway
                ),
            );
        }
        out.insert(name.clone(), caps);
    }
    out
}

/// `MissingCapability` at `path` when `model`, or a model it falls back to, is known to
/// lack what the step's `key` needs.
#[allow(clippy::too_many_arguments)]
fn missing_caps(
    model: &str,
    need: CapNeed,
    key: &str,
    path: &str,
    at: &yaml::Node,
    models: &IndexMap<String, ModelDecl>,
    caps: &IndexMap<String, Option<Caps>>,
    d: &mut Diags,
) {
    let Some(m) = models.get(model) else { return };
    for t in std::iter::once(m).chain(m.fallback.iter().filter_map(|f| models.get(f))) {
        let Some(Some(c)) = caps.get(&t.name) else { continue };
        let (has, what) = match need {
            CapNeed::Json => (c.json_schema, "structured output"),
            CapNeed::Tools => (c.tools, "tool calls"),
        };
        if !has {
            d.at(
                DiagCode::MissingCapability,
                path,
                at,
                format!("model `{}` on `{}` does not support {what}, which `{key}:` needs", t.model, t.gateway),
            );
        }
    }
}
