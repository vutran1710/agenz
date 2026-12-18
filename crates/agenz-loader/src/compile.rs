//! Phase 3: compile step values (expressions, templates, asks) and type-check them.

use std::collections::HashSet;

use agenz_expr::ask::{AskCall, AskChoices, extract_asks};
use agenz_expr::{Compiler, TypeEnv, ty_name};
use agenz_model::{
    AdapterKind, AskDecl, AskId, CALLER, Caps, ChoiceSource, DiagCode, Dur, ExprRef, FieldType, GatewayDecl, HumanDecl,
    ModelDecl, OutputRef, SelectMode, StepId, TemplateRef, ToolContract, Ty, TypeDef, TypeTable, ValueExpr,
};
use indexmap::{IndexMap, IndexSet};
use serde_json::Value;

use crate::LoadOptions;
use crate::config::PromptFile;
use crate::diags::{Diags, join};
use crate::yaml::{Node, NodeKind};

pub(crate) struct Compile<'a, 's, 'o> {
    pub d: &'a mut Diags<'s>,
    pub compiler: Compiler,
    pub types: &'a TypeTable,
    pub state_tys: &'a IndexMap<String, Ty>,
    pub fields: &'a IndexMap<String, FieldType>,
    pub inputs: &'a IndexMap<String, Ty>,
    pub step_ids: &'a IndexSet<String>,
    pub tools: &'a IndexMap<String, ToolContract>,
    pub models: &'a IndexMap<String, ModelDecl>,
    pub gateways: &'a IndexMap<String, GatewayDecl>,
    pub humans: &'a IndexMap<String, HumanDecl>,
    pub asks: IndexMap<AskId, AskDecl>,
    pub ask_counter: usize,
    pub opts: &'a LoadOptions<'o>,
    pub caps_warned: HashSet<(String, String)>,
}

/// The static type of a JSON literal.
pub(crate) fn json_ty(v: &Value) -> Ty {
    match v {
        Value::Null => Ty::Null,
        Value::Bool(_) => Ty::Bool,
        Value::Number(n) if n.is_i64() || n.is_u64() => Ty::Int,
        Value::Number(_) => Ty::Number,
        Value::String(_) => Ty::String,
        Value::Array(items) => {
            let mut t: Option<Ty> = None;
            for it in items {
                let it = json_ty(it);
                t = Some(match t {
                    None => it,
                    Some(prev) => TypeTable::default().unify(&prev, &it),
                });
            }
            Ty::list(t.unwrap_or(Ty::Json))
        }
        Value::Object(o) => Ty::record(o.iter().map(|(k, v)| (k.clone(), json_ty(v)))),
    }
}

/// Text for a type in messages.
pub(crate) fn tn(t: &Ty) -> String {
    ty_name(t)
}

impl<'a, 's, 'o> Compile<'a, 's, 'o> {
    pub fn env(&self, locals: &IndexMap<String, Ty>, narrowed: &IndexMap<String, String>) -> TypeEnv<'a> {
        let mut env = TypeEnv::new(self.types, self.state_tys, self.inputs, self.step_ids);
        env.locals = locals.clone();
        env.narrowed = narrowed.clone();
        env
    }

    /// Compile a template position (`prompt`, `system`).
    pub fn template(&mut self, env: &TypeEnv, node: &Node, path: &str) -> Option<TemplateRef> {
        let Some(text) = node.scalar_text().filter(|_| !matches!(node.kind, NodeKind::Null)) else {
            self.d.at(DiagCode::Parse, path, node, format!("expected a string, found {}", node.kind_name()));
            return None;
        };
        match self.compiler.template(&text, env) {
            Ok(id) => Some(TemplateRef { id, src: text }),
            Err(e) => {
                self.d.expr(path, node, &text, &e);
                None
            }
        }
    }

    /// Compile a prompt read from a `prompts:` file. Errors name the file, line and
    /// column, and point at the step in the agent file.
    pub fn template_file(&mut self, env: &TypeEnv, f: &PromptFile, path: &str, step: &Node) -> Option<TemplateRef> {
        match self.compiler.template(&f.text, env) {
            Ok(id) => Some(TemplateRef { id, src: f.text.clone() }),
            Err(e) => {
                self.d.expr_in_file(path, step, &f.shown, &f.text, &e);
                None
            }
        }
    }

    /// Compile a value position (D-5): strings with `{{` are templates, strings with a
    /// `$` reference or `ask(` are expressions, everything else is literal.
    #[allow(clippy::too_many_arguments)]
    pub fn value(
        &mut self,
        env: &TypeEnv,
        node: &Node,
        path: &str,
        field_path: &str,
        step: &StepId,
        step_asks: &mut Vec<AskId>,
    ) -> Option<(ValueExpr, Ty)> {
        match &node.kind {
            NodeKind::Str(s) if agenz_expr::is_expression_text(s) => {
                let (e, t) = self.expr(env, s, node, path, field_path, step, step_asks)?;
                Some((ValueExpr::Expr(e), t))
            }
            NodeKind::Str(s) if s.contains("{{") => {
                let t = self.template(env, node, path)?;
                Some((ValueExpr::Template(t), Ty::String))
            }
            NodeKind::Str(s) => {
                let v = Value::String(agenz_expr::unescape_literal(s));
                Some((ValueExpr::Literal { value: v }, Ty::String))
            }
            NodeKind::Map(entries) => {
                let mut fields = IndexMap::new();
                let mut tys = IndexMap::new();
                let mut ok = true;
                for (k, _, v) in entries {
                    match self.value(env, v, &join(path, k), &join(field_path, k), step, step_asks) {
                        Some((ve, t)) => {
                            fields.insert(k.clone(), ve);
                            tys.insert(k.clone(), t);
                        }
                        None => ok = false,
                    }
                }
                if !ok {
                    return None;
                }
                // Fully literal objects stay literal.
                if fields.values().all(|v| matches!(v, ValueExpr::Literal { .. })) {
                    let v = node_literal(node);
                    let t = Ty::record(tys);
                    return Some((ValueExpr::Literal { value: v }, t));
                }
                Some((ValueExpr::Object { fields }, Ty::record(tys)))
            }
            NodeKind::Seq(items) => {
                let mut out = vec![];
                let mut t: Option<Ty> = None;
                let mut ok = true;
                for (i, v) in items.iter().enumerate() {
                    match self.value(env, v, &format!("{path}[{i}]"), &format!("{field_path}.{i}"), step, step_asks) {
                        Some((ve, it)) => {
                            t = Some(match t {
                                None => it,
                                Some(prev) => self.types.unify(&prev, &it),
                            });
                            out.push(ve);
                        }
                        None => ok = false,
                    }
                }
                if !ok {
                    return None;
                }
                let ty = Ty::list(t.unwrap_or(Ty::Json));
                if out.iter().all(|v| matches!(v, ValueExpr::Literal { .. })) {
                    return Some((ValueExpr::Literal { value: node_literal(node) }, ty));
                }
                Some((ValueExpr::Array { items: out }, ty))
            }
            _ => {
                let v = node.to_json();
                let t = json_ty(&v);
                Some((ValueExpr::Literal { value: v }, t))
            }
        }
    }

    /// Compile expression text, extracting `ask(...)` calls first.
    #[allow(clippy::too_many_arguments)]
    pub fn expr(
        &mut self,
        env: &TypeEnv,
        text: &str,
        node: &Node,
        path: &str,
        field_path: &str,
        step: &StepId,
        step_asks: &mut Vec<AskId>,
    ) -> Option<(ExprRef, Ty)> {
        let (rewritten, calls) = match extract_asks(text, self.ask_counter) {
            Ok(x) => x,
            Err(e) => {
                self.d.expr(path, node, text, &e);
                return None;
            }
        };
        self.ask_counter += calls.len();
        let mut env2 = env.clone();
        let mut bindings = vec![];
        let mut ok = true;
        for (k, call) in calls.iter().enumerate() {
            let id = if k == 0 {
                AskId::new(format!("{step}.{field_path}.ask"))
            } else {
                AskId::new(format!("{step}.{field_path}.ask.{}", k + 1))
            };
            match self.ask(env, call, &id, step, node, path) {
                Some(answer_ty) => {
                    env2.locals.insert(call.placeholder.clone(), answer_ty);
                    bindings.push((call.placeholder.clone(), id.clone()));
                    step_asks.push(id);
                }
                None => {
                    ok = false;
                    // Keep checking the rest of the expression with a permissive type.
                    env2.locals.insert(call.placeholder.clone(), Ty::Json);
                }
            }
        }
        match self.compiler.expr(&rewritten, &env2) {
            Ok((id, ty)) => ok.then(|| (ExprRef { id, src: text.to_string(), ty: ty.clone(), asks: bindings }, ty)),
            Err(e) => {
                self.d.expr(path, node, &rewritten, &e);
                None
            }
        }
    }

    fn ask(&mut self, env: &TypeEnv, call: &AskCall, id: &AskId, step: &StepId, node: &Node, path: &str) -> Option<Ty> {
        let bad = |d: &mut Diags, msg: String| d.at(DiagCode::AskOptionsInvalid, path, node, format!("`{id}`: {msg}"));
        let mut ok = true;
        for a in &call.unknown_args {
            bad(self.d, format!("unknown argument `{a}` (expected select, min, max, custom, timeout, default)"));
            ok = false;
        }
        let question = match self.compiler.template(&call.question, env) {
            Ok(t) => Some(TemplateRef { id: t, src: call.question.clone() }),
            Err(e) => {
                self.d.at(DiagCode::TypeMismatch, path, node, format!("`{id}` question: {}", e.message));
                None
            }
        };
        let (choices, choice_ty) = match &call.choices {
            AskChoices::Type(name) => match self.types.get(name) {
                Some(TypeDef::Sum(_)) => (Some(ChoiceSource::Type { name: name.clone() }), Ty::Named(name.clone())),
                Some(TypeDef::Record(_)) => {
                    self.d.at(
                        DiagCode::TypeMismatch,
                        path,
                        node,
                        format!("`{id}`: choices `{name}` is a record; use a sum type or a list"),
                    );
                    (None, Ty::Json)
                }
                None => {
                    self.d.at(DiagCode::UnknownType, path, node, format!("`{id}`: unknown choices type `{name}`"));
                    (None, Ty::Json)
                }
            },
            AskChoices::Expr(src) => match self.compiler.expr(src, env) {
                Ok((eid, t)) => {
                    let elem = match &t {
                        Ty::List(e) => Some((**e).clone()),
                        Ty::Json => Some(Ty::Json),
                        _ => None,
                    };
                    match elem {
                        Some(e) => (
                            Some(ChoiceSource::Expr {
                                expr: ExprRef { id: eid, src: src.clone(), ty: t, asks: vec![] },
                            }),
                            e,
                        ),
                        None => {
                            self.d.at(
                                DiagCode::TypeMismatch,
                                path,
                                node,
                                format!("`{id}`: choices must be a list, found `{}`", tn(&t)),
                            );
                            (None, Ty::Json)
                        }
                    }
                }
                Err(e) => {
                    self.d.expr(path, node, src, &e);
                    (None, Ty::Json)
                }
            },
        };
        let select = match call.select.as_deref() {
            None | Some("one") => SelectMode::One,
            Some("many") => SelectMode::Many,
            Some(other) => {
                bad(self.d, format!("`select` must be one or many, not `{other}`"));
                ok = false;
                SelectMode::One
            }
        };
        let (mut min, mut max) = (0u32, None);
        if select == SelectMode::One && (call.min.is_some() || call.max.is_some()) {
            bad(self.d, "`min` and `max` are only allowed with `select: many`".into());
            ok = false;
        }
        if let Some(m) = call.min {
            if m < 0 {
                bad(self.d, "`min` must not be negative".into());
                ok = false;
            } else {
                min = m as u32;
            }
        }
        if let Some(m) = call.max {
            if m < 1 {
                bad(self.d, "`max` must be at least 1".into());
                ok = false;
            } else {
                max = Some(m as u32);
            }
        }
        if let Some(mx) = max
            && min > mx
        {
            bad(self.d, format!("`min` ({min}) is greater than `max` ({mx})"));
            ok = false;
        }
        let custom = call.custom.unwrap_or(false);
        if custom
            && let AskChoices::Type(name) = &call.choices
            && self.types.sum(name).is_some_and(|s| s.variants.contains_key("custom"))
        {
            bad(self.d, format!("`custom: true` cannot be used with `{name}`, which has a variant named `custom`"));
            ok = false;
        }
        let answer_ty = match (select, custom) {
            (SelectMode::One, false) => choice_ty.clone(),
            (SelectMode::One, true) => Ty::OrCustom(Box::new(choice_ty.clone())),
            (SelectMode::Many, false) => Ty::list(choice_ty.clone()),
            (SelectMode::Many, true) => Ty::record([
                ("picked".to_string(), Ty::list(choice_ty.clone())),
                ("custom".to_string(), Ty::optional(Ty::String)),
            ]),
        };
        let to = match call.to.as_deref() {
            None => CALLER.to_string(),
            Some(name) if self.humans.contains_key(name) => name.to_string(),
            Some(name) => {
                let known: Vec<&str> = self.humans.keys().map(String::as_str).collect();
                let hint = if known.is_empty() {
                    "the agent declares no `humans:`".to_string()
                } else {
                    format!("declared: {}", known.join(", "))
                };
                self.d.at(
                    DiagCode::UnknownHuman,
                    path,
                    node,
                    format!("`{id}` asks `{name}`, who is not declared under `humans:` ({hint})"),
                );
                ok = false;
                String::new()
            }
        };
        let timeout = match &call.timeout {
            None => None,
            Some(t) => match Dur::parse(t) {
                Ok(d) => Some(d),
                Err(e) => {
                    bad(self.d, format!("invalid `timeout`: {e}"));
                    ok = false;
                    None
                }
            },
        };
        let default = match &call.default {
            None => None,
            Some(v) => match self.types.conform(&answer_ty, v.clone()) {
                Ok(v) => {
                    if let (SelectMode::Many, Value::Array(items)) = (select, &v) {
                        let n = items.len() as u32;
                        if n < min || max.is_some_and(|m| n > m) {
                            bad(self.d, "`default` does not respect `min`/`max`".into());
                            ok = false;
                        }
                    }
                    Some(v)
                }
                Err(e) => {
                    bad(self.d, format!("`default` is not a valid answer: {e}"));
                    ok = false;
                    None
                }
            },
        };
        let (Some(question), Some(choices)) = (question, choices) else { return None };
        if !ok {
            return None;
        }
        self.asks.insert(
            id.clone(),
            AskDecl {
                id: id.clone(),
                step: step.clone(),
                question,
                choices,
                select,
                min,
                max,
                custom,
                to,
                timeout,
                default,
                choice_ty,
                answer_ty: answer_ty.clone(),
            },
        );
        Some(answer_ty)
    }

    /// Check that a value of type `ty` can be written to `field`.
    pub fn check_write(&mut self, field: &str, ty: &Ty, path: &str, node: &Node) -> Option<OutputRef> {
        let ft = self.fields.get(field)?;
        if !ft.accepts(self.types, ty) {
            self.d.at(
                DiagCode::TypeMismatch,
                &join(path, "output"),
                node.get("output").unwrap_or(node),
                format!(
                    "this step produces `{}`, which cannot be written to `${field}` (`{}`)",
                    tn(ty),
                    field_type_name(ft)
                ),
            );
            return None;
        }
        Some(OutputRef { field: field.to_string() })
    }

    /// Resolve the model alias of an `llm`/`classify` step.
    pub fn model_for(&mut self, model: Option<&str>, path: &str, node: &Node) -> Option<String> {
        match model {
            Some(m) => {
                if self.models.contains_key(m) {
                    Some(m.to_string())
                } else {
                    self.d.at(
                        DiagCode::UnknownField,
                        &join(path, "model"),
                        node.get("model").unwrap_or(node),
                        format!("unknown model alias `{m}` (declare it under `models`)"),
                    );
                    None
                }
            }
            None => {
                if self.models.len() == 1 {
                    self.models.keys().next().cloned()
                } else if self.models.contains_key("default") {
                    Some("default".into())
                } else if self.models.is_empty() {
                    self.d.at(
                        DiagCode::Parse,
                        path,
                        node,
                        "this step needs a model, but the agent declares no `models`",
                    );
                    None
                } else {
                    self.d.at(
                        DiagCode::Parse,
                        path,
                        node,
                        "`model` is required when more than one model alias is declared (or name one alias `default`)",
                    );
                    None
                }
            }
        }
    }

    /// `MissingCapability` / `UnknownModelCaps` for every target of a model alias.
    pub fn check_caps(&mut self, alias: &str, need_json: bool, need_tools: bool, path: &str, node: &Node) {
        let Some(caps_fn) = self.opts.caps else { return };
        let Some(m) = self.models.get(alias) else { return };
        for t in m.targets() {
            let Some(g) = self.gateways.get(&t.gateway) else { continue };
            if g.adapter == AdapterKind::Custom {
                continue;
            }
            match caps_fn(g, &t.model) {
                Some(Caps { json_schema, tools, .. }) => {
                    if need_json && !json_schema {
                        self.d.at(
                            DiagCode::MissingCapability,
                            path,
                            node,
                            format!(
                                "model `{}` on `{}` does not support structured output (json_schema)",
                                t.model, t.gateway
                            ),
                        );
                    }
                    if need_tools && !tools {
                        self.d.at(
                            DiagCode::MissingCapability,
                            path,
                            node,
                            format!("model `{}` on `{}` does not support tool calls", t.model, t.gateway),
                        );
                    }
                }
                None => {
                    if (need_json || need_tools) && self.caps_warned.insert((t.gateway.clone(), t.model.clone())) {
                        self.d.at(
                            DiagCode::UnknownModelCaps,
                            &join("models", alias),
                            node,
                            format!(
                                "capabilities of `{}` on `{}` are unknown; assuming it supports what this agent uses",
                                t.model, t.gateway
                            ),
                        );
                    }
                }
            }
        }
    }
}

fn node_literal(node: &Node) -> Value {
    match &node.kind {
        NodeKind::Str(s) => Value::String(agenz_expr::unescape_literal(s)),
        NodeKind::Map(entries) => Value::Object(entries.iter().map(|(k, _, v)| (k.clone(), node_literal(v))).collect()),
        NodeKind::Seq(items) => Value::Array(items.iter().map(node_literal).collect()),
        _ => node.to_json(),
    }
}

pub(crate) fn field_type_name(ft: &FieldType) -> String {
    match ft {
        FieldType::Last { of } => tn(of),
        FieldType::List { of } => format!("list<{}>", tn(of)),
        FieldType::Set { of } => format!("set<{}>", tn(of)),
        FieldType::Sum { of } => format!("sum<{}>", tn(&of.ty())),
        FieldType::Max { of } => format!("max<{}>", tn(&of.ty())),
        FieldType::Min { of } => format!("min<{}>", tn(&of.ty())),
        FieldType::Map { key, inner } => format!("map<{}, {}>", tn(key), field_type_name(inner)),
    }
}
