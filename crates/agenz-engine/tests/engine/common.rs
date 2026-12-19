//! Test support: a small builder that makes `Program`s without the loader (expressions
//! compiled with `agenz_expr::Compiler`), step mocks, and a harness around an engine
//! with fake ports.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agenz_engine::{Engine, EngineOptions, MockReply, RunOptions, StepMocks};
use agenz_expr::{Compiled, Compiler, TypeEnv};
use agenz_model::{
    Action, AskAction, AskDecl, AskId, AskSite, Case, Channel, Check, ChoiceSource, Digest, Dur, EventEnvelope,
    ExprRef, FieldType, GatewayDecl, GatewayKind, Limits, MatchOn, MaxRuns, ModelDecl, Need, Next, OnError, OnMax,
    Pattern, PersonDecl, Pick, Program, PromptAction, Ready, ReadyAction, RecordTy, Requirements, RunAction, RunInput,
    RunResult, Step, StepId, SumTy, TemplateRef, ToolAction, ToolDecl, ToolRunner, Ty, TypeDef, TypeTable, ValueExpr,
    Wait,
};
use agenz_ports::{Clock, LlmAdapter};
use agenz_testkit::{FnHost, MemStore};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Map, Value};

pub use agenz_model::{OnError as OE, OnMax as OM, Pattern as P, Wait as W};

// -------------------------------------------------------------------------------------
// Values

/// A value position: a literal, an expression, a template or an object of those.
#[derive(Clone, Debug)]
pub enum V {
    Lit(Value),
    E(String),
    T(String),
    Obj(Vec<(String, V)>),
}

pub fn lit(v: Value) -> V {
    V::Lit(v)
}
pub fn ex(s: &str) -> V {
    V::E(s.into())
}
pub fn tpl(s: &str) -> V {
    V::T(s.into())
}
pub fn obj<const N: usize>(fields: [(&str, V); N]) -> V {
    V::Obj(fields.into_iter().map(|(k, v)| (k.to_string(), v)).collect())
}

// -------------------------------------------------------------------------------------
// Asks

#[derive(Clone, Debug)]
pub enum Choices {
    Type(String),
    YesNo,
    Expr(String),
}

/// An ask: an `ask:` step, an inline ask or a tool's `confirm:`.
#[derive(Clone, Debug)]
pub struct AskSpec {
    people: Vec<String>,
    need: Need,
    question: String,
    choices: Choices,
    pick: Pick,
    min: u32,
    max: Option<u32>,
    allow_other: bool,
    timeout: Option<Dur>,
    default: Option<Value>,
}

impl AskSpec {
    /// A yes/no question to `user`.
    pub fn new(question: &str) -> Self {
        AskSpec {
            people: vec![],
            need: Need::Any,
            question: question.into(),
            choices: Choices::YesNo,
            pick: Pick::One,
            min: 0,
            max: None,
            allow_other: false,
            timeout: None,
            default: None,
        }
    }
    pub fn to(mut self, people: &[&str]) -> Self {
        self.people = people.iter().map(|p| p.to_string()).collect();
        self
    }
    pub fn all(mut self) -> Self {
        self.need = Need::All;
        self
    }
    pub fn of_type(mut self, name: &str) -> Self {
        self.choices = Choices::Type(name.into());
        self
    }
    pub fn from(mut self, expr: &str) -> Self {
        self.choices = Choices::Expr(expr.into());
        self
    }
    pub fn many(mut self, min: u32, max: Option<u32>) -> Self {
        self.pick = Pick::Many;
        self.min = min;
        self.max = max;
        self
    }
    pub fn other(mut self) -> Self {
        self.allow_other = true;
        self
    }
    pub fn timeout(mut self, ms: u64, default: Option<Value>) -> Self {
        self.timeout = Some(Dur::from_millis(ms));
        self.default = default;
        self
    }

    fn answer_ty(&self) -> Ty {
        match (&self.pick, &self.choices) {
            (Pick::Many, _) => Ty::Json,
            (_, _) if self.allow_other => Ty::Json,
            (_, Choices::Type(n)) => Ty::Named(n.clone()),
            (_, Choices::YesNo) => Ty::Bool,
            (_, Choices::Expr(_)) => Ty::Json,
        }
    }
    fn result_ty(&self) -> Ty {
        if self.need == Need::All { Ty::Json } else { self.answer_ty() }
    }
}

// -------------------------------------------------------------------------------------
// Steps

#[derive(Clone, Debug)]
pub enum T {
    Step(String),
    End,
    Par(Vec<String>, String),
}

pub fn to(s: &str) -> T {
    T::Step(s.into())
}
pub fn par(branches: &[&str], join: &str) -> T {
    T::Par(branches.iter().map(|b| b.to_string()).collect(), join.into())
}

#[derive(Clone, Debug)]
enum N {
    Default,
    To(T),
    Cases(Vec<(Pattern, T)>),
}

#[derive(Clone, Debug)]
enum A {
    Prompt { prompt: String, system: Option<String>, tools: Vec<String>, max_tool_rounds: u32, returns: Option<Ty> },
    Tool { tool: String, with: Option<V> },
    Classify { value: V, categories: Vec<String>, min_confidence: Option<f64> },
    Ask(AskSpec),
    Run { handler: String, with: Option<V> },
    Return(V),
    Route,
}

/// One step.
#[derive(Clone, Debug)]
pub struct S {
    id: String,
    action: A,
    /// `None`: the default (the step name); `Some(None)`: not saved.
    save: Option<Option<String>>,
    next: N,
    match_on: Vec<V>,
    wait: Wait,
    max_runs: Option<MaxRuns>,
    checks: Vec<(String, Ty, Option<String>)>,
    timeout: Option<Dur>,
    on_error: OnError,
    /// Inline asks, by path: the n-th is `$__ask<n>` in this step's expressions.
    inline: Vec<(String, AskSpec)>,
}

impl S {
    fn new(id: &str, action: A) -> Self {
        S {
            id: id.into(),
            action,
            save: None,
            next: N::Default,
            match_on: vec![],
            wait: Wait::All,
            max_runs: None,
            checks: vec![],
            timeout: None,
            on_error: OnError::Fail,
            inline: vec![],
        }
    }
    pub fn prompt(id: &str, prompt: &str) -> Self {
        S::new(id, A::Prompt { prompt: prompt.into(), system: None, tools: vec![], max_tool_rounds: 5, returns: None })
    }
    pub fn tool(id: &str, tool: &str) -> Self {
        S::new(id, A::Tool { tool: tool.into(), with: None })
    }
    pub fn classify(id: &str, value: V, categories: &[&str]) -> Self {
        S::new(
            id,
            A::Classify { value, categories: categories.iter().map(|c| c.to_string()).collect(), min_confidence: None },
        )
    }
    pub fn ask(id: &str, spec: AskSpec) -> Self {
        S::new(id, A::Ask(spec))
    }
    pub fn run(id: &str, handler: &str) -> Self {
        S::new(id, A::Run { handler: handler.into(), with: None })
    }
    pub fn ret(id: &str, value: V) -> Self {
        S::new(id, A::Return(value))
    }
    pub fn route(id: &str) -> Self {
        S::new(id, A::Route)
    }

    pub fn with(mut self, v: V) -> Self {
        match &mut self.action {
            A::Tool { with, .. } | A::Run { with, .. } => *with = Some(v),
            _ => panic!("`with` on a step without one"),
        }
        self
    }
    pub fn returns(mut self, ty: Ty) -> Self {
        if let A::Prompt { returns, .. } = &mut self.action {
            *returns = Some(ty);
        }
        self
    }
    pub fn system(mut self, t: &str) -> Self {
        if let A::Prompt { system, .. } = &mut self.action {
            *system = Some(t.into());
        }
        self
    }
    pub fn tools(mut self, names: &[&str], rounds: u32) -> Self {
        if let A::Prompt { tools, max_tool_rounds, .. } = &mut self.action {
            *tools = names.iter().map(|n| n.to_string()).collect();
            *max_tool_rounds = rounds;
        }
        self
    }
    pub fn min_confidence(mut self, m: f64) -> Self {
        if let A::Classify { min_confidence, .. } = &mut self.action {
            *min_confidence = Some(m);
        }
        self
    }
    pub fn save(mut self, field: &str) -> Self {
        self.save = Some(Some(field.into()));
        self
    }
    pub fn no_save(mut self) -> Self {
        self.save = Some(None);
        self
    }
    pub fn next(mut self, t: T) -> Self {
        self.next = N::To(t);
        self
    }
    pub fn end(self) -> Self {
        self.next(T::End)
    }
    pub fn cases(mut self, cases: Vec<(Pattern, T)>) -> Self {
        self.next = N::Cases(cases);
        self
    }
    pub fn matching(mut self, values: Vec<V>) -> Self {
        self.match_on = values;
        self
    }
    pub fn wait(mut self, w: Wait) -> Self {
        self.wait = w;
        self
    }
    pub fn max_runs(mut self, max: u32, on_max: OnMax) -> Self {
        self.max_runs = Some(MaxRuns { max, on_max });
        self
    }
    pub fn check(mut self, value: &str, ty: Ty, cond: Option<&str>) -> Self {
        self.checks.push((value.into(), ty, cond.map(str::to_string)));
        self
    }
    pub fn timeout(mut self, ms: u64) -> Self {
        self.timeout = Some(Dur::from_millis(ms));
        self
    }
    pub fn on_error(mut self, e: OnError) -> Self {
        self.on_error = e;
        self
    }
    /// An inline ask at `path`, read as `$__ask<n>` (n counts this step's inline asks).
    pub fn inline(mut self, path: &str, spec: AskSpec) -> Self {
        self.inline.push((path.into(), spec));
        self
    }

    fn result_ty(&self, agent: &Agent) -> Ty {
        match &self.action {
            A::Prompt { returns, .. } => returns.clone().unwrap_or(Ty::String),
            A::Classify { .. } => Ty::String,
            A::Ask(a) => a.result_ty(),
            A::Tool { tool, .. } if agent.tools.get(tool).is_some_and(|t| t.confirm.is_some()) => Ty::Json,
            A::Tool { .. } | A::Run { .. } | A::Return(_) => Ty::Json,
            A::Route => Ty::Null,
        }
    }

    /// The field this step's result is saved under.
    fn save_field(&self) -> Option<String> {
        if matches!(self.action, A::Route | A::Return(_)) {
            return None;
        }
        match &self.save {
            None => Some(self.id.clone()),
            Some(f) => f.clone(),
        }
    }

    fn targets(&self) -> Vec<&T> {
        match &self.next {
            N::Default => vec![],
            N::To(t) => vec![t],
            N::Cases(cs) => cs.iter().map(|(_, t)| t).collect(),
        }
    }

    /// Every source text in the step (for `reads`).
    fn sources(&self) -> Vec<String> {
        fn of_v(v: &V, out: &mut Vec<String>) {
            match v {
                V::Lit(_) => {}
                V::E(s) | V::T(s) => out.push(s.clone()),
                V::Obj(fs) => fs.iter().for_each(|(_, v)| of_v(v, out)),
            }
        }
        fn of_ask(a: &AskSpec, out: &mut Vec<String>) {
            out.push(a.question.clone());
            if let Choices::Expr(e) = &a.choices {
                out.push(e.clone());
            }
        }
        let mut out = vec![];
        match &self.action {
            A::Prompt { prompt, system, .. } => {
                out.push(prompt.clone());
                out.extend(system.iter().cloned());
            }
            A::Tool { with, .. } | A::Run { with, .. } => with.iter().for_each(|v| of_v(v, &mut out)),
            A::Classify { value, .. } => of_v(value, &mut out),
            A::Ask(a) => of_ask(a, &mut out),
            A::Return(v) => of_v(v, &mut out),
            A::Route => {}
        }
        self.match_on.iter().for_each(|v| of_v(v, &mut out));
        for (v, _, c) in &self.checks {
            out.push(v.clone());
            out.extend(c.iter().cloned());
        }
        for (_, a) in &self.inline {
            of_ask(a, &mut out);
        }
        out
    }
}

/// The `$name` roots a text mentions (state fields and the like).
fn refs(src: &str) -> Vec<String> {
    let b = src.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'$' {
            let start = i + 1;
            let mut j = start;
            while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_') {
                j += 1;
            }
            if j > start {
                out.push(src[start..j].to_string());
            }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

// -------------------------------------------------------------------------------------
// Tools and the agent

#[derive(Clone, Debug)]
pub struct ToolSpec {
    name: String,
    confirm: Option<AskSpec>,
    timeout: Option<Dur>,
    retries: u32,
}

impl ToolSpec {
    pub fn new(name: &str) -> Self {
        ToolSpec { name: name.into(), confirm: None, timeout: None, retries: 0 }
    }
    pub fn confirm(mut self, a: AskSpec) -> Self {
        self.confirm = Some(a);
        self
    }
    pub fn timeout(mut self, ms: u64) -> Self {
        self.timeout = Some(Dur::from_millis(ms));
        self
    }
    pub fn retries(mut self, n: u32) -> Self {
        self.retries = n;
        self
    }
}

/// An agent under construction.
#[derive(Clone, Debug, Default)]
pub struct Agent {
    types: TypeTable,
    state: IndexMap<String, FieldType>,
    steps: Vec<S>,
    tools: IndexMap<String, ToolSpec>,
    people: Vec<String>,
    limits: Limits,
    fallback: Vec<(String, String)>,
    /// Gateways of `type: custom` (served by the host).
    custom: Vec<String>,
}

impl Agent {
    pub fn new(steps: Vec<S>) -> Self {
        Agent { steps, ..Default::default() }
    }
    /// A state field with a reducer.
    pub fn field(mut self, name: &str, ft: FieldType) -> Self {
        self.state.insert(name.into(), ft);
        self
    }
    pub fn list(self, name: &str) -> Self {
        self.field(name, FieldType::List { of: Ty::Json })
    }
    /// A unit-only sum type, plus variants with a `{note: string}` payload.
    pub fn choice(mut self, name: &str, unit: &[&str], with_note: &[&str]) -> Self {
        let mut variants: IndexMap<String, Option<RecordTy>> = IndexMap::new();
        for v in unit {
            variants.insert(v.to_string(), None);
        }
        for v in with_note {
            let mut f = IndexMap::new();
            f.insert("note".to_string(), Ty::String);
            variants.insert(v.to_string(), Some(RecordTy::new(f)));
        }
        self.types.defs.insert(name.into(), TypeDef::Sum(SumTy { variants }));
        self
    }
    pub fn tool(mut self, t: ToolSpec) -> Self {
        self.tools.insert(t.name.clone(), t);
        self
    }
    pub fn people(mut self, names: &[&str]) -> Self {
        self.people = names.iter().map(|n| n.to_string()).collect();
        self
    }
    pub fn limits(mut self, f: impl FnOnce(&mut Limits)) -> Self {
        f(&mut self.limits);
        self
    }
    /// A second model (`backup`, on gateway `gw2`) the default model falls back to.
    /// Make a gateway (`gw`, `gw2`) a `type: custom` one, served by the host.
    pub fn custom_gateway(mut self, name: &str) -> Self {
        self.custom.push(name.into());
        self
    }
    pub fn with_fallback(mut self) -> Self {
        self.fallback.push(("backup".into(), "gw2".into()));
        self
    }

    fn spec(&self, id: &str) -> Option<&S> {
        self.steps.iter().find(|s| s.id == id)
    }

    /// Fields the steps reachable from `start` before `join` may save to.
    fn may_write(&self, start: &str, join: &str) -> Vec<String> {
        let mut seen: IndexSet<String> = IndexSet::new();
        let mut todo = vec![start.to_string()];
        let mut out: Vec<String> = vec![];
        while let Some(s) = todo.pop() {
            if s == join || !seen.insert(s.clone()) {
                continue;
            }
            let Some(spec) = self.spec(&s) else { continue };
            if let Some(f) = spec.save_field()
                && !out.contains(&f)
            {
                out.push(f);
            }
            let ts = spec.targets();
            if ts.is_empty() && matches!(spec.next, N::Default) {
                let i = self.steps.iter().position(|x| x.id == s).unwrap();
                if let Some(n) = self.steps.get(i + 1) {
                    todo.push(n.id.clone());
                }
            }
            for t in ts {
                match t {
                    T::Step(n) => todo.push(n.clone()),
                    T::End => {}
                    T::Par(bs, j) => {
                        todo.extend(bs.iter().cloned());
                        todo.push(j.clone());
                    }
                }
            }
            if let OnError::Goto(g) = &spec.on_error {
                todo.push(g.to_string());
            }
            if let Some(MaxRuns { on_max: OnMax::Goto(g), .. }) = &spec.max_runs {
                todo.push(g.to_string());
            }
        }
        out
    }

    pub fn build(self) -> (Arc<Program>, Arc<Compiled>) {
        let mut state = self.state.clone();
        for s in &self.steps {
            if let Some(f) = s.save_field() {
                state.entry(f).or_insert_with(|| FieldType::Last { of: s.result_ty(&self) });
            }
        }
        let state_tys: IndexMap<String, Ty> = state.iter().map(|(k, f)| (k.clone(), f.value_ty())).collect();
        let step_ids: IndexSet<String> = self.steps.iter().map(|s| s.id.clone()).collect();
        let mut c = Compiler::new();
        let mut asks: IndexMap<AskId, AskDecl> = IndexMap::new();
        let base_env = || TypeEnv::new(&self.types, &state_tys, &step_ids);

        let ask_decl = |c: &mut Compiler, id: &str, site: AskSite, a: &AskSpec, locals: &[String]| -> AskDecl {
            let mut env = base_env();
            for l in locals {
                env.locals.insert(l.clone(), Ty::Json);
            }
            let question = TemplateRef {
                id: c.template(&a.question, &env).unwrap_or_else(|e| panic!("question `{}`: {e}", a.question)),
                src: a.question.clone(),
                file: None,
            };
            let choices = match &a.choices {
                Choices::Type(n) => ChoiceSource::Type { name: n.clone() },
                Choices::YesNo => ChoiceSource::YesNo,
                Choices::Expr(e) => {
                    let (eid, ty) = c.expr(e, &env).unwrap_or_else(|d| panic!("choices `{e}`: {d}"));
                    ChoiceSource::Expr { expr: ExprRef { id: eid, src: e.clone(), ty, asks: vec![] } }
                }
            };
            AskDecl {
                id: AskId::from(id),
                site,
                people: a.people.clone(),
                need: a.need,
                question,
                questions: Default::default(),
                choices,
                pick: a.pick,
                min: a.min,
                max: a.max,
                allow_other: a.allow_other,
                timeout: a.timeout,
                default: a.default.clone(),
                choice_ty: Ty::Json,
                answer_ty: a.answer_ty(),
                result_ty: a.result_ty(),
            }
        };

        // Tools and their confirmations; tools steps use without declaring them are
        // plain app tools.
        let mut specs = self.tools.clone();
        for s in &self.steps {
            let used = match &s.action {
                A::Tool { tool, .. } => vec![tool.clone()],
                A::Prompt { tools, .. } => tools.clone(),
                _ => vec![],
            };
            for t in used {
                specs.entry(t.clone()).or_insert_with(|| ToolSpec::new(&t));
            }
        }
        let mut tools: IndexMap<String, ToolDecl> = IndexMap::new();
        for t in specs.values() {
            let confirm = t.confirm.as_ref().map(|a| {
                let id = format!("confirm:{}", t.name);
                let locals: Vec<String> = refs(&a.question);
                let d = ask_decl(&mut c, &id, AskSite::Confirm { tool: t.name.clone() }, a, &locals);
                asks.insert(d.id.clone(), d);
                AskId::from(id.as_str())
            });
            tools.insert(
                t.name.clone(),
                ToolDecl {
                    name: t.name.clone(),
                    description: Some(format!("the {} tool", t.name)),
                    input: None,
                    runner: ToolRunner::App,
                    config_src: Value::Null,
                    config: Value::Null,
                    timeout: t.timeout,
                    retries: t.retries,
                    confirm,
                },
            );
        }

        let mut steps: IndexMap<StepId, Step> = IndexMap::new();
        for (i, s) in self.steps.iter().enumerate() {
            // Inline asks: `$__ask<n>`.
            let mut env = base_env();
            let mut inline: Vec<(String, AskId)> = vec![];
            for (n, (path, a)) in s.inline.iter().enumerate() {
                let id = format!("{}.{path}", s.id);
                let d = ask_decl(&mut c, &id, AskSite::Inline, a, &[]);
                let ph = format!("__ask{n}");
                env.locals.insert(ph.clone(), d.result_ty.clone());
                inline.push((ph, d.id.clone()));
                asks.insert(d.id.clone(), d);
            }
            let expr = |c: &mut Compiler, env: &TypeEnv, src: &str| -> ExprRef {
                let (id, ty) = c.expr(src, env).unwrap_or_else(|e| panic!("`{src}` in step `{}`: {e}", s.id));
                let asks = inline.iter().filter(|(ph, _)| refs(src).contains(ph)).cloned().collect();
                ExprRef { id, src: src.into(), ty, asks }
            };
            let template = |c: &mut Compiler, env: &TypeEnv, src: &str| -> TemplateRef {
                let id = c.template(src, env).unwrap_or_else(|e| panic!("template `{src}` in `{}`: {e}", s.id));
                TemplateRef { id, src: src.into(), file: None }
            };
            fn value(
                c: &mut Compiler,
                env: &TypeEnv,
                v: &V,
                expr: &dyn Fn(&mut Compiler, &TypeEnv, &str) -> ExprRef,
                template: &dyn Fn(&mut Compiler, &TypeEnv, &str) -> TemplateRef,
            ) -> ValueExpr {
                match v {
                    V::Lit(v) => ValueExpr::Literal { value: v.clone() },
                    V::E(s) => ValueExpr::Expr(expr(c, env, s)),
                    V::T(s) => ValueExpr::Template(template(c, env, s)),
                    V::Obj(fs) => ValueExpr::Object {
                        fields: fs.iter().map(|(k, v)| (k.clone(), value(c, env, v, expr, template))).collect(),
                    },
                }
            }
            let action = match &s.action {
                A::Prompt { prompt, system, tools, max_tool_rounds, returns } => Action::Prompt(PromptAction {
                    prompt: template(&mut c, &env, prompt),
                    system: system.as_ref().map(|t| template(&mut c, &env, t)),
                    model: "default".into(),
                    tools: tools.clone(),
                    max_tool_rounds: *max_tool_rounds,
                    returns: returns.clone(),
                }),
                A::Tool { tool, with } => Action::Tool(ToolAction {
                    tool: tool.clone(),
                    with: with.as_ref().map(|v| value(&mut c, &env, v, &expr, &template)),
                }),
                A::Classify { value: v, categories, min_confidence } => Action::Ready(ReadyAction {
                    kind: Ready::Classify {
                        categories: categories.clone(),
                        min_confidence: min_confidence.unwrap_or(0.0),
                    },
                    from: value(&mut c, &env, v, &expr, &template),
                    model: "default".into(),
                }),
                A::Ask(a) => {
                    let d = ask_decl(&mut c, &s.id, AskSite::Step, a, &[]);
                    asks.insert(d.id.clone(), d);
                    Action::Ask(AskAction { ask: AskId::from(s.id.as_str()) })
                }
                A::Run { handler, with } => Action::Run(RunAction {
                    handler: handler.clone(),
                    with: with.as_ref().map(|v| value(&mut c, &env, v, &expr, &template)),
                }),
                A::Return(v) => Action::Return { value: value(&mut c, &env, v, &expr, &template) },
                A::Route => Action::Route,
            };
            let target = |t: &T| -> agenz_model::Target {
                match t {
                    T::Step(n) => agenz_model::Target::Step { step: StepId::from(n.as_str()) },
                    T::End => agenz_model::Target::End,
                    T::Par(bs, j) => agenz_model::Target::Parallel {
                        branches: bs.iter().map(|b| StepId::from(b.as_str())).collect(),
                        join: StepId::from(j.as_str()),
                        may_write: bs.iter().map(|b| self.may_write(b, j)).collect(),
                    },
                }
            };
            let next = match &s.next {
                N::Default => Next::Default { to: self.steps.get(i + 1).map(|n| StepId::from(n.id.as_str())) },
                N::To(t) => Next::To { target: target(t) },
                N::Cases(cs) => Next::Cases {
                    cases: cs
                        .iter()
                        .map(|(p, t)| Case {
                            pattern: p.clone(),
                            label: format!("{p:?}"),
                            target: target(t),
                            description: None,
                            say: vec![],
                        })
                        .collect(),
                },
            };
            let match_on = match s.match_on.len() {
                0 => None,
                1 => Some(MatchOn::One(value(&mut c, &env, &s.match_on[0], &expr, &template))),
                _ => {
                    Some(MatchOn::Tuple(s.match_on.iter().map(|v| value(&mut c, &env, v, &expr, &template)).collect()))
                }
            };
            let checks = s
                .checks
                .iter()
                .map(|(v, ty, cond)| {
                    let value = expr(&mut c, &env, v);
                    let cond = cond.as_ref().map(|src| {
                        let mut env2 = base_env();
                        env2.locals = env.locals.clone();
                        env2.locals.insert("_".into(), ty.clone());
                        expr(&mut c, &env2, src)
                    });
                    Check { value, ty: ty.clone(), cond, rule: format!("{ty:?}") }
                })
                .collect();
            let mut reads: Vec<String> = vec![];
            for src in s.sources() {
                for r in refs(&src) {
                    if state.contains_key(&r) && !reads.contains(&r) {
                        reads.push(r);
                    }
                }
            }
            let save = s.save_field();
            steps.insert(
                StepId::from(s.id.as_str()),
                Step {
                    id: StepId::from(s.id.as_str()),
                    action,
                    save,
                    next,
                    match_on,
                    wait: s.wait.clone(),
                    max_runs: s.max_runs.clone(),
                    checks,
                    timeout: s.timeout,
                    on_error: s.on_error.clone(),
                    say_before: vec![],
                    say: vec![],
                    on_error_say: vec![],
                    reads,
                    result_ty: s.result_ty(&self),
                    span: Default::default(),
                },
            );
        }

        let mut gateways = IndexMap::new();
        let mut models = IndexMap::new();
        let mut add_model = |name: &str, gw: &str, fallback: Vec<String>| {
            gateways.insert(
                gw.to_string(),
                GatewayDecl {
                    name: gw.into(),
                    kind: if self.custom.iter().any(|c| c == gw) { GatewayKind::Custom } else { GatewayKind::Openai },
                    config_src: Map::new(),
                    config: Map::new(),
                },
            );
            models.insert(
                name.to_string(),
                ModelDecl {
                    name: name.into(),
                    model: format!("{name}-model"),
                    gateway: gw.into(),
                    params: Map::new(),
                    timeout: Dur::from_secs(30),
                    retries: 0,
                    fallback,
                },
            );
        };
        add_model("default", "gw", self.fallback.iter().map(|(m, _)| m.clone()).collect());
        for (m, gw) in &self.fallback {
            add_model(m, gw, vec![]);
        }
        let people = self
            .people
            .iter()
            .map(|p| {
                (
                    p.clone(),
                    PersonDecl {
                        name: p.clone(),
                        channel: Channel { kind: "app".into(), config_src: Value::Null, config: Value::Null },
                        implicit: false,
                    },
                )
            })
            .collect();
        let mut program = Program {
            name: "test-agent".into(),
            version: Some("1".into()),
            description: None,
            digest: Digest(String::new()),
            types: self.types.clone(),
            state,
            gateways,
            models,
            limits: self.limits.clone(),
            checkpoints: None,
            people,
            tools,
            handlers: vec![],
            steps,
            asks,
            trace_content: false,
            requirements: Requirements::default(),
        };
        program.digest = program.compute_digest();
        (Arc::new(program), Arc::new(c.finish()))
    }
}

// -------------------------------------------------------------------------------------
// Mocks and the harness

/// Mocked model answers by step; the n-th run of a step gets the n-th answer (the last
/// one once they run out).
#[derive(Clone, Default)]
pub struct Mocks(HashMap<String, Vec<MockReply>>);

impl Mocks {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn on(mut self, step: &str, r: MockReply) -> Self {
        self.0.entry(step.into()).or_default().push(r);
        self
    }
    pub fn value(self, step: &str, v: Value) -> Self {
        self.on(step, MockReply::value(v))
    }
}

impl StepMocks for Mocks {
    fn reply(&self, step: &str, run: u32) -> Option<MockReply> {
        let list = self.0.get(step)?;
        list.get(run.saturating_sub(1) as usize).or(list.last()).cloned()
    }
}

/// An engine with fake ports, recording events.
pub struct H {
    pub engine: Engine,
    pub host: FnHost,
    pub store: Arc<MemStore>,
    pub events: Arc<Mutex<Vec<EventEnvelope>>>,
}

pub struct Setup {
    pub mocks: Option<Mocks>,
    pub adapters: HashMap<String, Arc<dyn LlmAdapter>>,
    pub persist: bool,
    pub clock: Option<Arc<dyn Clock>>,
}

impl Default for Setup {
    fn default() -> Self {
        Setup { mocks: Some(Mocks::new()), adapters: HashMap::new(), persist: true, clock: None }
    }
}

impl H {
    pub fn new(agent: Agent, host: FnHost, mocks: Mocks) -> Self {
        H::with(agent, host, Setup { mocks: Some(mocks), ..Default::default() })
    }

    pub fn with(agent: Agent, host: FnHost, setup: Setup) -> Self {
        let store = MemStore::new();
        H::on_store(agent, host, setup, store)
    }

    pub fn on_store(agent: Agent, host: FnHost, setup: Setup, store: Arc<MemStore>) -> Self {
        let (program, compiled) = agent.build();
        let mut opts = EngineOptions {
            persist_every_step: setup.persist,
            mocks: setup.mocks.map(|m| Arc::new(m) as Arc<dyn StepMocks>),
            abandon_after: Duration::from_millis(200),
            ..Default::default()
        };
        if let Some(c) = setup.clock {
            opts.clock = c;
        }
        let engine = Engine::new(program, compiled, setup.adapters, Arc::new(host.clone()), store.clone(), opts);
        H { engine, host, store, events: Arc::default() }
    }

    pub fn opts(&self) -> RunOptions {
        let ev = self.events.clone();
        RunOptions { events: Some(Arc::new(move |e| ev.lock().unwrap().push(e))), ..Default::default() }
    }

    pub async fn run(&self, input: &str) -> RunResult {
        self.engine.start(RunInput { input: input.into(), context: Map::new() }, self.opts()).await.expect("start")
    }

    pub async fn resume(&self, r: &RunResult, answers: Value) -> RunResult {
        let Value::Object(m) = answers else { panic!("answers must be an object") };
        self.engine.resume(r.run_id, m, self.opts()).await.expect("resume")
    }

    /// The final state of a run.
    pub fn state(&self, r: &RunResult) -> IndexMap<String, Value> {
        self.store.get(r.run_id).expect("checkpoint").state
    }

    /// `step_started` events as `step` or `step@branch`.
    pub fn started(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match &e.event {
                agenz_model::Event::StepStarted { step, branch: None } => Some(step.to_string()),
                agenz_model::Event::StepStarted { step, branch: Some(b) } => Some(format!("{step}@{b}")),
                _ => None,
            })
            .collect()
    }

    /// Steps started, without branch ids.
    pub fn steps(&self) -> Vec<String> {
        self.started().into_iter().map(|s| s.split('@').next().unwrap().to_string()).collect()
    }
}
