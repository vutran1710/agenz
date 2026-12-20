//! Static type checking of expressions against a [`TypeEnv`].

use std::sync::Arc;

use agenz_model::{RecordTy, Ty, TypeDef, TypeTable};
use indexmap::{IndexMap, IndexSet};
use serde_json::Value;

use crate::ExprDiag;
use crate::ast::{BinOp, Expr, Kind, MacroKind, UnOp};

/// Built-in opaque types, spelled as reserved names.
pub(crate) const DURATION: &str = "$duration";
pub(crate) const TIMESTAMP: &str = "$timestamp";
pub(crate) const RUNS: &str = "$runs";
pub(crate) const ENV: &str = "$env";
/// `$x._meta`: `confidence` is a number; any other field is untyped.
pub(crate) const META: &str = "$meta";

pub(crate) fn duration_ty() -> Ty {
    Ty::Named(DURATION.into())
}
pub(crate) fn timestamp_ty() -> Ty {
    Ty::Named(TIMESTAMP.into())
}

/// Everything an expression may reference.
#[derive(Clone, Debug)]
pub struct TypeEnv<'a> {
    pub types: &'a TypeTable,
    /// State field name -> the type `$field` reads as.
    pub state: &'a IndexMap<String, Ty>,
    /// Step ids, for `$run.runs.<step>`.
    pub steps: &'a IndexSet<String>,
    /// What `$input` reads as: the type of what the step receives. Text by default
    /// (the first step receives what the user typed).
    pub input: Ty,
    /// Local bindings by name without `$`: `_` in a `check:` rule, inline-ask
    /// placeholders, a confirmation's tool input fields.
    pub locals: IndexMap<String, Ty>,
    /// Field path -> choice known to be picked. Unused: a choice's fields type-check
    /// everywhere (`$refund.partial.amount` is a step error at run time when another
    /// choice was picked), so this does not change types.
    pub narrowed: IndexMap<String, String>,
}

impl<'a> TypeEnv<'a> {
    pub fn new(types: &'a TypeTable, state: &'a IndexMap<String, Ty>, steps: &'a IndexSet<String>) -> Self {
        TypeEnv { types, state, steps, input: Ty::String, locals: IndexMap::new(), narrowed: IndexMap::new() }
    }

    /// The type of a root reference `$name`, if it resolves.
    pub fn root(&self, name: &str) -> Option<Ty> {
        if let Some(t) = self.locals.get(name) {
            return Some(t.clone());
        }
        match name {
            "input" => Some(self.input.clone()),
            // App facts: untyped; a missing key reads as null.
            "context" => Some(Ty::Json),
            "run" => Some(Ty::record([
                ("id".to_string(), Ty::String),
                ("input".to_string(), Ty::String),
                ("steps".to_string(), Ty::Int),
                ("runs".to_string(), Ty::Named(RUNS.into())),
            ])),
            "env" => Some(Ty::Named(ENV.into())),
            n => self.state.get(n).cloned(),
        }
    }
}

/// A human-readable name for a type, hiding the internal spelling of built-ins.
pub fn ty_name(t: &Ty) -> String {
    match t {
        Ty::Named(n) if n == DURATION => "duration".into(),
        Ty::Named(n) if n == TIMESTAMP => "timestamp".into(),
        Ty::Named(n) if n == RUNS => "map<string, int>".into(),
        Ty::Named(n) if n == ENV => "map<string, string>".into(),
        Ty::Named(n) if n == META => "metadata".into(),
        t => t.to_string(),
    }
}

pub(crate) struct Checker<'e, 'a> {
    pub env: &'e TypeEnv<'a>,
    vars: Vec<(String, Ty)>,
}

fn err<T>(e: &Expr, msg: impl Into<String>) -> Result<T, ExprDiag> {
    Err(ExprDiag::new(msg, e.start, e.end))
}

fn is_named(t: &Ty, n: &str) -> bool {
    matches!(t, Ty::Named(x) if x == n)
}

impl<'e, 'a> Checker<'e, 'a> {
    pub fn new(env: &'e TypeEnv<'a>) -> Self {
        Checker { env, vars: vec![] }
    }

    fn types(&self) -> &TypeTable {
        self.env.types
    }

    fn is_json(t: &Ty) -> bool {
        matches!(t, Ty::Json)
    }

    fn numeric(t: &Ty) -> bool {
        matches!(t.strip_optional(), Ty::Int | Ty::Number | Ty::Json)
    }

    pub fn check(&mut self, e: &mut Expr) -> Result<Ty, ExprDiag> {
        let start = e.start;
        let end = e.end;
        let t = match &mut e.kind {
            Kind::Lit(v) => match v {
                Value::Null => Ty::Null,
                Value::Bool(_) => Ty::Bool,
                Value::Number(n) if n.is_i64() || n.is_u64() => Ty::Int,
                Value::Number(_) => Ty::Number,
                Value::String(_) => Ty::String,
                _ => Ty::Json,
            },
            Kind::Ref(name) => match self.env.root(name) {
                Some(t) => t,
                None if name == "output" => {
                    return Err(ExprDiag::new(
                        "`$output` (the step's result) cannot be read here: it exists once the action is done, in `say:`, `match:`, a case's `say:`, `split:` and `meta:`, outside inline asks, and only on a step that has a result",
                        start,
                        end,
                    )
                    .with_code(DiagKind::UnknownField));
                }
                None => {
                    return Err(ExprDiag::new(format!("unknown reference `${name}`"), start, end)
                        .with_code(DiagKind::UnknownField));
                }
            },
            Kind::Ident(name) => match self.vars.iter().rev().find(|(n, _)| n == name) {
                Some((_, t)) => t.clone(),
                None => {
                    return Err(ExprDiag::new(
                        format!("unknown identifier `{name}` (state, inputs and run data are referenced with `$`, e.g. `${name}`)"),
                        start,
                        end,
                    )
                    .with_code(DiagKind::UnknownField));
                }
            },
            Kind::Select(inner, field) if field == "_meta" => {
                self.check(inner)?;
                Ty::Named(META.into())
            }
            Kind::Select(inner, field) => {
                let field = field.clone();
                let path = inner.ref_path();
                let it = self.check(inner)?;
                match self.select_ty(&it, &field, path.as_deref(), start, end)? {
                    SelectResult::Plain(t) => t,
                    SelectResult::Variant { ty, unit } => {
                        let inner_owned = std::mem::replace(&mut **inner, Expr::new(Kind::Lit(Value::Null), 0, 0));
                        e.kind = Kind::Variant { of: Box::new(inner_owned), name: field, unit };
                        ty
                    }
                }
            }
            Kind::Variant { of, unit, name } => {
                let unit = *unit;
                let name = name.clone();
                let it = self.check(of)?;
                if unit {
                    Ty::Bool
                } else {
                    match self.types().sum_of(&it).and_then(|(_, s)| s.variants.get(&name).cloned().flatten()) {
                        Some(r) => Ty::optional(Ty::Record(Arc::new(r))),
                        None => Ty::Json,
                    }
                }
            }
            Kind::Index(a, i) => {
                let at = self.check(a)?;
                let itt = self.check(i)?;
                match at.strip_optional() {
                    Ty::List(t) => {
                        if !matches!(itt.strip_optional(), Ty::Int | Ty::Json) {
                            return err(i, format!("list index must be int, found {}", ty_name(&itt)));
                        }
                        (**t).clone()
                    }
                    Ty::Map(_, v) => {
                        if !matches!(itt.strip_optional(), Ty::String | Ty::Json) {
                            return err(i, format!("map key must be string, found {}", ty_name(&itt)));
                        }
                        (**v).clone()
                    }
                    Ty::Json => Ty::Json,
                    t if is_named(t, RUNS) => Ty::Int,
                    t if is_named(t, ENV) => Ty::String,
                    t => {
                        if let Some(r) = self.types().record_of(t) {
                            let _ = r;
                            Ty::Json
                        } else {
                            return err(a, format!("cannot index a value of type {}", ty_name(&at)));
                        }
                    }
                }
            }
            Kind::Call(name, args) => {
                let name = name.clone();
                self.call(&name, args, start, end)?
            }
            Kind::Method(target, name, args) => {
                let name = name.clone();
                let tt = self.check(target)?;
                self.method(&tt, &name, args, start, end)?
            }
            Kind::Unary(op, a) => {
                let op = *op;
                let at = self.check(a)?;
                match op {
                    UnOp::Not => {
                        self.want_bool(a, &at)?;
                        Ty::Bool
                    }
                    UnOp::Neg => {
                        if is_named(&at, DURATION) {
                            at
                        } else if Self::numeric(&at) {
                            at.strip_optional().clone()
                        } else {
                            return err(a, format!("cannot negate {}", ty_name(&at)));
                        }
                    }
                }
            }
            Kind::Binary(op, a, b) => {
                let op = *op;
                let at = self.check(a)?;
                let bt = self.check(b)?;
                self.binary(op, &at, &bt, start, end)?
            }
            Kind::And(a, b) | Kind::Or(a, b) => {
                let at = self.check(a)?;
                self.want_bool(a, &at)?;
                let bt = self.check(b)?;
                self.want_bool(b, &bt)?;
                Ty::Bool
            }
            Kind::Coalesce(a, b) => {
                let at = self.check(a)?;
                let bt = self.check(b)?;
                let left = at.strip_optional().clone();
                if Self::is_json(&left) {
                    if Self::is_json(&bt) { Ty::Json } else { bt }
                } else {
                    let u = self.types().unify(&left, &bt);
                    if matches!(u, Ty::Json) && !Self::is_json(&bt) && !matches!(bt, Ty::Null) {
                        return Err(ExprDiag::new(
                            format!(
                                "both sides of `??` must have compatible types, found {} and {}",
                                ty_name(&left),
                                ty_name(&bt)
                            ),
                            start,
                            end,
                        )
                        .with_code(DiagKind::TypeMismatch));
                    }
                    u
                }
            }
            Kind::Cond(c, a, b) => {
                let ct = self.check(c)?;
                self.want_bool(c, &ct)?;
                let at = self.check(a)?;
                let bt = self.check(b)?;
                self.types().unify(&at, &bt)
            }
            Kind::List(items) => {
                let mut t: Option<Ty> = None;
                for it in items.iter_mut() {
                    let x = self.check(it)?;
                    t = Some(match t {
                        None => x,
                        Some(p) => self.types().unify(&p, &x),
                    });
                }
                Ty::List(Box::new(t.unwrap_or(Ty::Json)))
            }
            Kind::Map(entries) => {
                let mut vt: Option<Ty> = None;
                let mut fields = IndexMap::new();
                let mut all_lit_keys = true;
                for (k, v) in entries.iter_mut() {
                    let kt = self.check(k)?;
                    if !matches!(kt, Ty::String | Ty::Json) {
                        return err(k, format!("map keys must be strings, found {}", ty_name(&kt)));
                    }
                    let x = self.check(v)?;
                    match &k.kind {
                        Kind::Lit(Value::String(s)) => {
                            fields.insert(s.clone(), x.clone());
                        }
                        _ => all_lit_keys = false,
                    }
                    vt = Some(match vt {
                        None => x,
                        Some(p) => self.types().unify(&p, &x),
                    });
                }
                if all_lit_keys && !fields.is_empty() {
                    // A map literal with constant keys is also a valid record.
                    Ty::Record(Arc::new(RecordTy { fields }))
                } else {
                    Ty::Map(Box::new(Ty::String), Box::new(vt.unwrap_or(Ty::Json)))
                }
            }
            Kind::Macro { kind, target, var, a, b } => {
                let kind = *kind;
                let var = var.clone();
                let tt = self.check(target)?;
                let elem = match tt.strip_optional() {
                    Ty::List(t) => (**t).clone(),
                    Ty::Map(k, _) => (**k).clone(),
                    Ty::Json => Ty::Json,
                    other => return err(target, format!("`{kind:?}` needs a list or map, found {}", ty_name(other))),
                };
                self.vars.push((var, elem.clone()));
                let res = (|| -> Result<Ty, ExprDiag> {
                    let at = self.check(a)?;
                    match kind {
                        MacroKind::All | MacroKind::Exists | MacroKind::ExistsOne => {
                            self.want_bool(a, &at)?;
                            Ok(Ty::Bool)
                        }
                        MacroKind::Filter => {
                            self.want_bool(a, &at)?;
                            Ok(Ty::List(Box::new(elem.clone())))
                        }
                        MacroKind::Map => match b {
                            Some(bx) => {
                                self.want_bool(a, &at)?;
                                let bt = self.check(bx)?;
                                Ok(Ty::List(Box::new(bt)))
                            }
                            None => Ok(Ty::List(Box::new(at))),
                        },
                    }
                })();
                self.vars.pop();
                res?
            }
        };
        Ok(t)
    }

    /// A condition: a yes/no value, or a value that may be missing (true when present,
    /// as with `$refund.partial`), or an untyped value checked when the step runs.
    fn want_bool(&self, e: &Expr, t: &Ty) -> Result<(), ExprDiag> {
        if matches!(t, Ty::Bool | Ty::Json | Ty::Null | Ty::Optional(_)) {
            Ok(())
        } else {
            Err(ExprDiag::new(format!("expected yes/no, found {}", ty_name(t)), e.start, e.end)
                .with_code(DiagKind::TypeMismatch))
        }
    }

    fn select_ty(
        &self,
        t: &Ty,
        field: &str,
        path: Option<&str>,
        start: usize,
        end: usize,
    ) -> Result<SelectResult, ExprDiag> {
        let mismatch = |msg: String| Err(ExprDiag::new(msg, start, end).with_code(DiagKind::TypeMismatch));
        let shown = || path.map(|p| format!("`${p}`")).unwrap_or_else(|| "the value".into());
        let base = t.strip_optional();
        if is_named(base, RUNS) {
            if !self.env.steps.contains(field) {
                return Err(ExprDiag::new(format!("`$run.runs.{field}`: no step named `{field}`"), start, end)
                    .with_code(DiagKind::UnknownStep));
            }
            return Ok(SelectResult::Plain(Ty::Int));
        }
        if is_named(base, ENV) {
            return Ok(SelectResult::Plain(Ty::String));
        }
        if is_named(base, META) {
            return Ok(SelectResult::Plain(if field == "confidence" { Ty::Number } else { Ty::Json }));
        }
        match base {
            Ty::Json => Ok(SelectResult::Plain(Ty::Json)),
            Ty::Map(k, v) => {
                if let Ty::Named(n) = &**k
                    && let Some(s) = self.types().sum(n)
                    && !s.variants.contains_key(field)
                {
                    return mismatch(format!("`{field}` is not a key of {n}"));
                }
                Ok(SelectResult::Plain((**v).clone()))
            }
            Ty::Record(r) => match r.fields.get(field) {
                Some(ft) => Ok(SelectResult::Plain(ft.clone())),
                None => mismatch(format!(
                    "{} has no field `{field}` (fields: {})",
                    shown(),
                    r.fields.keys().cloned().collect::<Vec<_>>().join(", ")
                )),
            },
            Ty::OrCustom(inner) => {
                if field == agenz_model::ask::OTHER {
                    return Ok(SelectResult::Plain(Ty::optional(Ty::String)));
                }
                self.select_ty(inner, field, path, start, end)
            }
            Ty::Named(n) => match self.types().get(n) {
                Some(TypeDef::Record(r)) => match r.fields.get(field) {
                    Some(ft) => Ok(SelectResult::Plain(ft.clone())),
                    None => mismatch(format!(
                        "{} ({n}) has no field `{field}` (fields: {})",
                        shown(),
                        r.fields.keys().cloned().collect::<Vec<_>>().join(", ")
                    )),
                },
                Some(TypeDef::Sum(s)) => match s.variants.get(field) {
                    Some(None) => Ok(SelectResult::Variant { ty: Ty::Bool, unit: true }),
                    Some(Some(rec)) => {
                        Ok(SelectResult::Variant { ty: Ty::optional(Ty::Record(Arc::new(rec.clone()))), unit: false })
                    }
                    None => mismatch(format!(
                        "{} ({n}) has no choice `{field}` (choices: {})",
                        shown(),
                        s.variants.keys().cloned().collect::<Vec<_>>().join(", ")
                    )),
                },
                None => mismatch(format!("unknown type {n}")),
            },
            other => mismatch(format!("cannot read `{field}` from {} ({})", shown(), ty_name(other))),
        }
    }

    fn call(&mut self, name: &str, args: &mut [Expr], start: usize, end: usize) -> Result<Ty, ExprDiag> {
        let arity = |n: usize| -> Result<(), ExprDiag> {
            if args.len() == n {
                Ok(())
            } else {
                Err(ExprDiag::new(format!("`{name}` takes {n} argument(s), found {}", args.len()), start, end))
            }
        };
        match name {
            "size" => {
                arity(1)?;
                let t = self.check(&mut args[0])?;
                self.sized(&args[0], &t)?;
                Ok(Ty::Int)
            }
            "has" => {
                arity(1)?;
                self.check(&mut args[0])?;
                Ok(Ty::Bool)
            }
            "min" | "max" | "avg" => {
                arity(1)?;
                let t = self.check(&mut args[0])?;
                let elem = match t.strip_optional() {
                    Ty::List(e) => e.strip_optional().clone(),
                    Ty::Json => Ty::Json,
                    other => {
                        return Err(ExprDiag::new(
                            format!("`{name}` takes a list of numbers, found {}", ty_name(other)),
                            args[0].start,
                            args[0].end,
                        )
                        .with_code(DiagKind::TypeMismatch));
                    }
                };
                match elem {
                    Ty::Int if name != "avg" => Ok(Ty::Int),
                    Ty::Int | Ty::Number | Ty::Json => Ok(Ty::Number),
                    Ty::Named(n) if n == META => Ok(Ty::Number),
                    other => Err(ExprDiag::new(
                        format!("`{name}` takes a list of numbers, found a list of {}", ty_name(&other)),
                        args[0].start,
                        args[0].end,
                    )
                    .with_code(DiagKind::TypeMismatch)),
                }
            }
            "first_of" => {
                if args.is_empty() {
                    return Err(ExprDiag::new("`first_of` needs at least one value", start, end));
                }
                let mut t: Option<Ty> = None;
                for a in args.iter_mut() {
                    let at = self.check(a)?.strip_optional().clone();
                    if matches!(at, Ty::Null) {
                        continue;
                    }
                    t = Some(match t {
                        None => at,
                        Some(p) => self.types().unify(&p, &at),
                    });
                }
                Ok(Ty::optional(t.unwrap_or(Ty::Null)))
            }
            "contains" => {
                arity(2)?;
                let a = self.check(&mut args[0])?;
                let b = self.check(&mut args[1])?;
                match a.strip_optional() {
                    Ty::List(_) | Ty::Json | Ty::Map(..) => {}
                    _ => {
                        self.want_string(&args[0], &a)?;
                        self.want_string(&args[1], &b)?;
                    }
                }
                Ok(Ty::Bool)
            }
            "startsWith" | "endsWith" => {
                arity(2)?;
                let a = self.check(&mut args[0])?;
                let b = self.check(&mut args[1])?;
                self.want_string(&args[0], &a)?;
                self.want_string(&args[1], &b)?;
                Ok(Ty::Bool)
            }
            "int" | "double" | "string" | "bool" | "dyn" => {
                arity(1)?;
                let t = self.check(&mut args[0])?;
                let ok = match name {
                    "int" => {
                        matches!(t.strip_optional(), Ty::Int | Ty::Number | Ty::String | Ty::Json | Ty::Bool)
                            || is_named(&t, TIMESTAMP)
                    }
                    "double" => matches!(t.strip_optional(), Ty::Int | Ty::Number | Ty::String | Ty::Json),
                    "bool" => matches!(t.strip_optional(), Ty::Bool | Ty::String | Ty::Json),
                    _ => true,
                };
                if !ok {
                    return Err(ExprDiag::new(format!("cannot convert {} with `{name}`", ty_name(&t)), start, end)
                        .with_code(DiagKind::TypeMismatch));
                }
                Ok(match name {
                    "int" => Ty::Int,
                    "double" => Ty::Number,
                    "string" => Ty::String,
                    "bool" => Ty::Bool,
                    _ => Ty::Json,
                })
            }
            "duration" | "timestamp" => {
                arity(1)?;
                let t = self.check(&mut args[0])?;
                if !matches!(t, Ty::String | Ty::Json) {
                    return err(&args[0], format!("`{name}` needs a string"));
                }
                if let Kind::Lit(Value::String(s)) = &args[0].kind {
                    let ok = if name == "duration" {
                        agenz_model::Dur::parse(s).is_ok()
                    } else {
                        crate::time::parse_rfc3339(s).is_some()
                    };
                    if !ok {
                        return err(&args[0], format!("invalid {name} literal `{s}`"));
                    }
                }
                Ok(if name == "duration" { duration_ty() } else { timestamp_ty() })
            }
            "matches" => {
                arity(2)?;
                let a = self.check(&mut args[0])?;
                let b = self.check(&mut args[1])?;
                self.want_string(&args[0], &a)?;
                self.want_string(&args[1], &b)?;
                self.check_regex(&args[1])?;
                Ok(Ty::Bool)
            }
            "is" => {
                arity(2)?;
                let vt = self.check(&mut args[0])?;
                let variant = match &args[1].kind {
                    Kind::Lit(Value::String(s)) => s.clone(),
                    _ => return err(&args[1], "the second argument of `is` must be a variant name string"),
                };
                match vt.strip_optional() {
                    Ty::Json => {}
                    Ty::OrCustom(inner) => {
                        if variant != agenz_model::ask::OTHER {
                            self.check_variant(inner, &variant, &args[1])?;
                        }
                    }
                    t => self.check_variant(t, &variant, &args[1])?,
                }
                Ok(Ty::Bool)
            }
            other => Err(ExprDiag::new(format!("unknown function `{other}`"), start, end)),
        }
    }

    fn check_variant(&self, t: &Ty, variant: &str, at: &Expr) -> Result<(), ExprDiag> {
        match self.types().sum_of(t) {
            Some((n, s)) => {
                if s.variants.contains_key(variant) {
                    Ok(())
                } else {
                    Err(ExprDiag::new(format!("{n} has no variant `{variant}`"), at.start, at.end)
                        .with_code(DiagKind::TypeMismatch))
                }
            }
            None => Err(ExprDiag::new(format!("`is` needs a sum type, found {}", ty_name(t)), at.start, at.end)
                .with_code(DiagKind::TypeMismatch)),
        }
    }

    fn check_regex(&self, e: &Expr) -> Result<(), ExprDiag> {
        if let Kind::Lit(Value::String(s)) = &e.kind
            && let Err(x) = regex::Regex::new(s)
        {
            return err(e, format!("invalid regular expression: {x}"));
        }
        Ok(())
    }

    fn sized(&self, e: &Expr, t: &Ty) -> Result<(), ExprDiag> {
        match t.strip_optional() {
            Ty::String | Ty::List(_) | Ty::Map(..) | Ty::Json => Ok(()),
            t if is_named(t, RUNS) || is_named(t, ENV) => Ok(()),
            other => Err(ExprDiag::new(
                format!("`size` needs a string, list or map, found {}", ty_name(other)),
                e.start,
                e.end,
            )
            .with_code(DiagKind::TypeMismatch)),
        }
    }

    fn want_string(&self, e: &Expr, t: &Ty) -> Result<(), ExprDiag> {
        if matches!(t.strip_optional(), Ty::String | Ty::Json) {
            Ok(())
        } else {
            Err(ExprDiag::new(format!("expected string, found {}", ty_name(t)), e.start, e.end)
                .with_code(DiagKind::TypeMismatch))
        }
    }

    fn method(&mut self, tt: &Ty, name: &str, args: &mut [Expr], start: usize, end: usize) -> Result<Ty, ExprDiag> {
        let mut arg_tys = vec![];
        for a in args.iter_mut() {
            arg_tys.push(self.check(a)?);
        }
        let n = args.len();
        let bad_arity = || Err(ExprDiag::new(format!("wrong number of arguments to `{name}`"), start, end));
        let base = tt.strip_optional();
        let is_str = matches!(base, Ty::String | Ty::Json);
        let is_list = matches!(base, Ty::List(_) | Ty::Json);
        match name {
            "size" => {
                if n != 0 {
                    return bad_arity();
                }
                self.sized(&Expr::new(Kind::Lit(Value::Null), start, end), tt)?;
                Ok(Ty::Int)
            }
            "contains" if matches!(base, Ty::List(_) | Ty::Map(..)) => {
                if n != 1 {
                    return bad_arity();
                }
                Ok(Ty::Bool)
            }
            "contains" | "startsWith" | "endsWith" | "matches" if is_str => {
                if n != 1 {
                    return bad_arity();
                }
                self.want_string(&args[0], &arg_tys[0])?;
                if name == "matches" {
                    self.check_regex(&args[0])?;
                }
                Ok(Ty::Bool)
            }
            "lowerAscii" | "upperAscii" | "trim" if is_str => {
                if n != 0 {
                    return bad_arity();
                }
                Ok(Ty::String)
            }
            "split" if is_str => {
                if n != 1 {
                    return bad_arity();
                }
                self.want_string(&args[0], &arg_tys[0])?;
                Ok(Ty::list(Ty::String))
            }
            "replace" if is_str => {
                if n != 2 {
                    return bad_arity();
                }
                self.want_string(&args[0], &arg_tys[0])?;
                self.want_string(&args[1], &arg_tys[1])?;
                Ok(Ty::String)
            }
            "indexOf" if is_str => {
                if n != 1 {
                    return bad_arity();
                }
                self.want_string(&args[0], &arg_tys[0])?;
                Ok(Ty::Int)
            }
            "join" if is_list => {
                if n > 1 {
                    return bad_arity();
                }
                if n == 1 {
                    self.want_string(&args[0], &arg_tys[0])?;
                }
                Ok(Ty::String)
            }
            _ => Err(ExprDiag::new(format!("no method `{name}` on {}", ty_name(tt)), start, end)
                .with_code(DiagKind::TypeMismatch)),
        }
    }

    fn binary(&self, op: BinOp, a: &Ty, b: &Ty, start: usize, end: usize) -> Result<Ty, ExprDiag> {
        let ta = a.strip_optional();
        let tb = b.strip_optional();
        let fail = || {
            Err(ExprDiag::new(
                format!("operator `{}` cannot be applied to {} and {}", op_text(op), ty_name(a), ty_name(b)),
                start,
                end,
            )
            .with_code(DiagKind::TypeMismatch))
        };
        let json = matches!(ta, Ty::Json) || matches!(tb, Ty::Json);
        let dur = |t: &Ty| is_named(t, DURATION);
        let ts = |t: &Ty| is_named(t, TIMESTAMP);
        match op {
            BinOp::Add => match (ta, tb) {
                (Ty::Int, Ty::Int) => Ok(Ty::Int),
                (x, y) if x.is_numeric() && y.is_numeric() => Ok(Ty::Number),
                (Ty::String, Ty::String) => Ok(Ty::String),
                (Ty::List(x), Ty::List(y)) => Ok(Ty::List(Box::new(self.types().unify(x, y)))),
                (x, y) if dur(x) && dur(y) => Ok(duration_ty()),
                (x, y) if (ts(x) && dur(y)) || (dur(x) && ts(y)) => Ok(timestamp_ty()),
                _ if json => Ok(Ty::Json),
                _ => fail(),
            },
            BinOp::Sub => match (ta, tb) {
                (Ty::Int, Ty::Int) => Ok(Ty::Int),
                (x, y) if x.is_numeric() && y.is_numeric() => Ok(Ty::Number),
                (x, y) if dur(x) && dur(y) => Ok(duration_ty()),
                (x, y) if ts(x) && ts(y) => Ok(duration_ty()),
                (x, y) if ts(x) && dur(y) => Ok(timestamp_ty()),
                _ if json => Ok(Ty::Json),
                _ => fail(),
            },
            BinOp::Mul | BinOp::Div => match (ta, tb) {
                (Ty::Int, Ty::Int) => Ok(Ty::Int),
                (x, y) if x.is_numeric() && y.is_numeric() => Ok(Ty::Number),
                _ if json && Self::numeric(ta) && Self::numeric(tb) => Ok(Ty::Json),
                _ => fail(),
            },
            BinOp::Rem => match (ta, tb) {
                (Ty::Int | Ty::Json, Ty::Int | Ty::Json) => Ok(Ty::Int),
                _ => fail(),
            },
            BinOp::Eq | BinOp::Ne => {
                let is_sum = |t: &Ty| self.types().sum_of(t).is_some() || matches!(t, Ty::OrCustom(_));
                let ok = json
                    || matches!(ta, Ty::Null)
                    || matches!(tb, Ty::Null)
                    || (is_sum(ta) && matches!(tb, Ty::String))
                    || (matches!(ta, Ty::String) && is_sum(tb))
                    || (ta.is_numeric() && tb.is_numeric())
                    || self.types().assignable(ta, tb)
                    || self.types().assignable(tb, ta)
                    || matches!((ta, tb), (Ty::OrCustom(_), _) | (_, Ty::OrCustom(_)));
                if ok { Ok(Ty::Bool) } else { fail() }
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let ok = json
                    || (ta.is_numeric() && tb.is_numeric())
                    || matches!((ta, tb), (Ty::String, Ty::String))
                    || (dur(ta) && dur(tb))
                    || (ts(ta) && ts(tb));
                if ok { Ok(Ty::Bool) } else { fail() }
            }
            BinOp::In => match tb {
                Ty::Json => Ok(Ty::Bool),
                Ty::List(e) => {
                    if matches!(ta, Ty::Json)
                        || self.types().assignable(ta, e)
                        || self.types().assignable(e, ta)
                        || (ta.is_numeric() && e.is_numeric())
                    {
                        Ok(Ty::Bool)
                    } else {
                        fail()
                    }
                }
                Ty::Map(..) => {
                    if matches!(ta, Ty::String | Ty::Json) {
                        Ok(Ty::Bool)
                    } else {
                        fail()
                    }
                }
                t if is_named(t, RUNS) || is_named(t, ENV) => Ok(Ty::Bool),
                _ => fail(),
            },
        }
    }
}

enum SelectResult {
    Plain(Ty),
    /// `$refund.partial`: a choice of a choice value.
    Variant {
        ty: Ty,
        unit: bool,
    },
}

pub(crate) fn op_text(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "/",
        BinOp::Rem => "%",
        BinOp::Eq => "==",
        BinOp::Ne => "!=",
        BinOp::Lt => "<",
        BinOp::Le => "<=",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::In => "in",
    }
}

/// Which validation code a diagnostic maps to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DiagKind {
    /// Syntax or other problems (the loader reports them as `Parse`).
    #[default]
    Syntax,
    /// A `$` reference to a name that is not known.
    UnknownField,
    UnknownStep,
    TypeMismatch,
}
