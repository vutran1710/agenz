//! Collecting diagnostics with source positions.

use agenz_expr::{DiagKind, ExprDiag};
use agenz_model::{DiagCode, Diagnostic, Span};

use crate::yaml::{Node, NodeKind};

pub(crate) struct Diags<'s> {
    src: &'s str,
    line_starts: Vec<usize>,
    pub items: Vec<Diagnostic>,
}

impl<'s> Diags<'s> {
    pub fn new(src: &'s str) -> Self {
        let mut line_starts = vec![0];
        for (i, b) in src.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(i + 1);
            }
        }
        Diags { src, line_starts, items: vec![] }
    }

    pub fn push(&mut self, code: DiagCode, path: &str, span: Option<Span>, msg: impl Into<String>) {
        let d = Diagnostic::new(code, path, msg).at(span);
        if !self.items.contains(&d) {
            self.items.push(d);
        }
    }

    pub fn at(&mut self, code: DiagCode, path: &str, node: &Node, msg: impl Into<String>) {
        self.push(code, path, Some(node.span), msg);
    }

    /// A span for a byte range of the source.
    pub fn span_at(&self, offset: usize, len: usize) -> Span {
        let offset = offset.min(self.src.len());
        let line = match self.line_starts.binary_search(&offset) {
            Ok(i) => i,
            Err(i) => i - 1,
        };
        let col = self.src[self.line_starts[line]..offset].chars().count();
        Span { line: line as u32 + 1, col: col as u32 + 1, offset: offset as u32, len: len as u32 }
    }

    /// Report an expression diagnostic found in the text of `node`. `text` is the text
    /// the expression was compiled from (offsets in the diagnostic refer to it).
    pub fn expr(&mut self, path: &str, node: &Node, text: &str, e: &ExprDiag) {
        let code = match e.kind {
            DiagKind::Syntax => DiagCode::Parse,
            DiagKind::UnknownField => DiagCode::UnknownField,
            DiagKind::UnknownStep => DiagCode::UnknownStep,
            DiagKind::TypeMismatch => DiagCode::TypeMismatch,
        };
        let span = self.expr_span(node, text, e.start, e.end);
        self.push(code, path, Some(span), e.message.clone());
    }

    fn expr_span(&self, node: &Node, text: &str, start: usize, end: usize) -> Span {
        let NodeKind::Str(s) = &node.kind else { return node.span };
        if s != text || start > end || end > text.len() {
            return node.span;
        }
        let base = node.span.offset as usize;
        let len = node.span.len as usize;
        let body = if len == text.len() && self.src.get(base..base + len) == Some(text) {
            base
        } else if len == text.len() + 2 && self.src.get(base + 1..base + 1 + text.len()) == Some(text) {
            base + 1
        } else {
            return node.span;
        };
        self.span_at(body + start, end - start)
    }
}

/// Join a YAML path.
pub(crate) fn join(path: &str, seg: &str) -> String {
    if path.is_empty() { seg.to_string() } else { format!("{path}.{seg}") }
}
