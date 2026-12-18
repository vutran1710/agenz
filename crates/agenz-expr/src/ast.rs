//! Expression syntax tree.

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Expr {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Not,
    Neg,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MacroKind {
    All,
    Exists,
    ExistsOne,
    Map,
    Filter,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Lit(Value),
    /// `$name`
    Ref(String),
    /// A bare identifier: a macro-bound variable.
    Ident(String),
    Select(Box<Expr>, String),
    /// `$refund.partial` on a choice value (set by the checker): the choice's fields when
    /// that choice was picked (`true` for a choice without fields, `unit`), null (or
    /// `false`) otherwise.
    Variant {
        of: Box<Expr>,
        name: String,
        unit: bool,
    },
    Index(Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
    Method(Box<Expr>, String, Vec<Expr>),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Coalesce(Box<Expr>, Box<Expr>),
    Cond(Box<Expr>, Box<Expr>, Box<Expr>),
    List(Vec<Expr>),
    Map(Vec<(Expr, Expr)>),
    /// `target.macro(var, a[, b])`
    Macro {
        kind: MacroKind,
        target: Box<Expr>,
        var: String,
        a: Box<Expr>,
        b: Option<Box<Expr>>,
    },
}

impl Expr {
    pub fn new(kind: Kind, start: usize, end: usize) -> Self {
        Expr { kind, start, end }
    }

    /// For `$a.b.c` chains: the dotted path (`a.b.c`).
    pub fn ref_path(&self) -> Option<String> {
        match &self.kind {
            Kind::Ref(n) => Some(n.clone()),
            Kind::Select(e, f) => e.ref_path().map(|p| format!("{p}.{f}")),
            Kind::Variant { of, name, .. } => of.ref_path().map(|p| format!("{p}.{name}")),
            _ => None,
        }
    }

    /// Visit every node, children first.
    pub fn walk(&self, f: &mut dyn FnMut(&Expr)) {
        match &self.kind {
            Kind::Lit(_) | Kind::Ref(_) | Kind::Ident(_) => {}
            Kind::Select(e, _) | Kind::Variant { of: e, .. } | Kind::Unary(_, e) => e.walk(f),
            Kind::Index(a, b) | Kind::Binary(_, a, b) | Kind::And(a, b) | Kind::Or(a, b) | Kind::Coalesce(a, b) => {
                a.walk(f);
                b.walk(f);
            }
            Kind::Call(_, args) | Kind::List(args) => args.iter().for_each(|a| a.walk(f)),
            Kind::Method(t, _, args) => {
                t.walk(f);
                args.iter().for_each(|a| a.walk(f));
            }
            Kind::Cond(a, b, c) => {
                a.walk(f);
                b.walk(f);
                c.walk(f);
            }
            Kind::Map(entries) => entries.iter().for_each(|(k, v)| {
                k.walk(f);
                v.walk(f);
            }),
            Kind::Macro { target, a, b, .. } => {
                target.walk(f);
                a.walk(f);
                if let Some(b) = b {
                    b.walk(f);
                }
            }
        }
        f(self);
    }
}
