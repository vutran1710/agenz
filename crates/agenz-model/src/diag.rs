//! Load-time diagnostics.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A source span. Lines and columns are 1-based; `offset`/`len` are byte offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Span {
    pub line: u32,
    pub col: u32,
    pub offset: u32,
    pub len: u32,
}

impl Span {
    pub fn is_known(&self) -> bool {
        self.line > 0
    }
}

/// Diagnostic severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Error,
    Warning,
}

/// Validation codes, as in the spec's "Validation rules" table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DiagCode {
    Parse,
    UnknownStep,
    UnknownField,
    UnknownType,
    ReservedName,
    TypeMismatch,
    InvalidReducer,
    NonExhaustiveMatch,
    UnboundedCycle,
    MissingReturn,
    ReturnWithoutCall,
    NonCommutativeParallel,
    NestedParallel,
    BranchReachesEnd,
    MissingCapability,
    AskOptionsInvalid,
    UnknownHuman,
    PromptConflict,
    OutputsMismatch,
    UnreachableStep,
    WildcardHidesVariants,
    PausableWithMemoryStore,
    UnknownModelCaps,
    UnusedPromptFile,
}

impl DiagCode {
    pub fn level(self) -> Level {
        match self {
            DiagCode::UnreachableStep
            | DiagCode::WildcardHidesVariants
            | DiagCode::PausableWithMemoryStore
            | DiagCode::UnknownModelCaps
            | DiagCode::UnusedPromptFile => Level::Warning,
            _ => Level::Error,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DiagCode::Parse => "Parse",
            DiagCode::UnknownStep => "UnknownStep",
            DiagCode::UnknownField => "UnknownField",
            DiagCode::UnknownType => "UnknownType",
            DiagCode::ReservedName => "ReservedName",
            DiagCode::TypeMismatch => "TypeMismatch",
            DiagCode::InvalidReducer => "InvalidReducer",
            DiagCode::NonExhaustiveMatch => "NonExhaustiveMatch",
            DiagCode::UnboundedCycle => "UnboundedCycle",
            DiagCode::MissingReturn => "MissingReturn",
            DiagCode::ReturnWithoutCall => "ReturnWithoutCall",
            DiagCode::NonCommutativeParallel => "NonCommutativeParallel",
            DiagCode::NestedParallel => "NestedParallel",
            DiagCode::BranchReachesEnd => "BranchReachesEnd",
            DiagCode::MissingCapability => "MissingCapability",
            DiagCode::AskOptionsInvalid => "AskOptionsInvalid",
            DiagCode::UnknownHuman => "UnknownHuman",
            DiagCode::PromptConflict => "PromptConflict",
            DiagCode::OutputsMismatch => "OutputsMismatch",
            DiagCode::UnreachableStep => "UnreachableStep",
            DiagCode::WildcardHidesVariants => "WildcardHidesVariants",
            DiagCode::PausableWithMemoryStore => "PausableWithMemoryStore",
            DiagCode::UnknownModelCaps => "UnknownModelCaps",
            DiagCode::UnusedPromptFile => "UnusedPromptFile",
        }
    }

    pub fn all() -> &'static [DiagCode] {
        use DiagCode::*;
        &[
            Parse,
            UnknownStep,
            UnknownField,
            UnknownType,
            ReservedName,
            TypeMismatch,
            InvalidReducer,
            NonExhaustiveMatch,
            UnboundedCycle,
            MissingReturn,
            ReturnWithoutCall,
            NonCommutativeParallel,
            NestedParallel,
            BranchReachesEnd,
            MissingCapability,
            AskOptionsInvalid,
            UnknownHuman,
            PromptConflict,
            OutputsMismatch,
            UnreachableStep,
            WildcardHidesVariants,
            PausableWithMemoryStore,
            UnknownModelCaps,
            UnusedPromptFile,
        ]
    }

    pub fn parse(s: &str) -> Option<DiagCode> {
        DiagCode::all().iter().copied().find(|c| c.as_str() == s)
    }
}

impl fmt::Display for DiagCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One finding of validation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Diagnostic {
    pub code: DiagCode,
    pub level: Level,
    pub message: String,
    /// YAML path, e.g. `steps.route.cases.tech`.
    pub path: String,
    pub span: Option<Span>,
}

impl Diagnostic {
    pub fn new(code: DiagCode, path: impl Into<String>, message: impl Into<String>) -> Self {
        Diagnostic { code, level: code.level(), message: message.into(), path: path.into(), span: None }
    }
    pub fn at(mut self, span: Option<Span>) -> Self {
        self.span = span.filter(Span::is_known);
        self
    }
    pub fn is_error(&self) -> bool {
        self.level == Level::Error
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let lvl = match self.level {
            Level::Error => "error",
            Level::Warning => "warning",
        };
        write!(f, "{lvl}[{}]", self.code)?;
        if let Some(s) = self.span {
            write!(f, " {}:{}", s.line, s.col)?;
        }
        if !self.path.is_empty() {
            write!(f, " {}", self.path)?;
        }
        write!(f, ": {}", self.message)
    }
}

/// Every diagnostic of a failed load.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, thiserror::Error)]
pub struct LoadErrors {
    pub origin: Option<String>,
    pub diagnostics: Vec<Diagnostic>,
}

impl LoadErrors {
    pub fn errors(&self) -> impl Iterator<Item = &Diagnostic> {
        self.diagnostics.iter().filter(|d| d.is_error())
    }
}

impl fmt::Display for LoadErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let n = self.errors().count();
        match &self.origin {
            Some(o) => writeln!(f, "{o}: {n} error(s)")?,
            None => writeln!(f, "{n} error(s)")?,
        }
        for d in &self.diagnostics {
            writeln!(f, "  {d}")?;
        }
        Ok(())
    }
}
