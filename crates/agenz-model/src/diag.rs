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

/// Validation codes, as in the spec's "Validation rules" table, plus `UnjoinedBranches`
/// and `UnusedPromptFile`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DiagCode {
    /// Valid YAML; no unknown keys (with a "did you mean"); values of the right form.
    Parse,
    /// Step names are unique; duplicate keys are never merged.
    DuplicateStep,
    /// At most one action per step; a step without one has a `match:` or a prompt in `prompts:`.
    StepKind,
    /// A step's text (or system prompt) is given in one place only: inline, or in `prompts:`.
    PromptsBoth,
    /// Every `next`, case target, `on_error` and `wait:` names a step (or `end`).
    UnknownStep,
    /// Every `$` reference, type, model, gateway and handler name is known.
    UnknownName,
    /// No step or field named `input`, `context`, `run`, `env`, `result` or `end`.
    ReservedName,
    /// Declared names are `snake_case` (types PascalCase), at most 3 words and 24 characters.
    InvalidName,
    /// Steps and prompt `tools:` use only tools in `tools:`.
    UnknownTool,
    /// `ask:` and `confirm:` use only people in `ask:` (or the implicit `user`).
    UnknownPerson,
    /// `_meta` is set by the engine: a record written in the file may not have it.
    ReservedField,
    /// `meta.confidence` is `min`, `max`, `avg` or an expression giving a number 0 to 1.
    InvalidMeta,
    /// `next:` cases cover every possible value, or include `_`.
    NonExhaustiveMatch,
    /// A step never waits for a result that cannot arrive.
    UnresolvableRead,
    /// Parallel groups nest at most one level.
    NestingTooDeep,
    /// Branches never both write a field that keeps only the latest value.
    ParallelOverwrite,
    /// The branches of `next: [a, b]` meet at a step before the run can end (extension).
    UnjoinedBranches,
    /// A loop ends only at a step's run limit (`max_runs`, then `on_max`): no written edge
    /// leads out of it.
    NoExit,
    /// A step where parallel branches join has no single previous step: it does not read
    /// `$input`, written or implicit.
    JoinInput,
    /// `returns`, `types`, tool `input` shapes, checks and match patterns type-check.
    TypeMismatch,
    /// `min`/`max` only with `pick: many`; `default` is a valid answer.
    AskOptions,
    /// `returns:` and `tools:` only on models that support them.
    MissingCapability,
    /// Every step can be reached from the first.
    UnreachableStep,
    /// Ends of the graph produce results of different shapes.
    MixedOutput,
    /// A run can end right after a tool with `confirm:`.
    EndsOnConfirmedTool,
    /// A step reached only from a case falls through to the next step written.
    FallthroughAfterBranch,
    /// The agent can pause but checkpoints are `memory`.
    PausableWithMemoryStore,
    /// A model's capabilities are unknown and assumed.
    UnknownModelCaps,
    /// A file in the prompts folder matches no step (extension).
    UnusedPromptFile,
}

impl DiagCode {
    pub fn level(self) -> Level {
        match self {
            DiagCode::UnreachableStep
            | DiagCode::NoExit
            | DiagCode::MixedOutput
            | DiagCode::EndsOnConfirmedTool
            | DiagCode::FallthroughAfterBranch
            | DiagCode::PausableWithMemoryStore
            | DiagCode::UnknownModelCaps
            | DiagCode::UnusedPromptFile => Level::Warning,
            _ => Level::Error,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            DiagCode::Parse => "Parse",
            DiagCode::DuplicateStep => "DuplicateStep",
            DiagCode::StepKind => "StepKind",
            DiagCode::PromptsBoth => "PromptsBoth",
            DiagCode::UnknownStep => "UnknownStep",
            DiagCode::UnknownName => "UnknownName",
            DiagCode::ReservedName => "ReservedName",
            DiagCode::UnknownTool => "UnknownTool",
            DiagCode::UnknownPerson => "UnknownPerson",
            DiagCode::ReservedField => "ReservedField",
            DiagCode::InvalidMeta => "InvalidMeta",
            DiagCode::NonExhaustiveMatch => "NonExhaustiveMatch",
            DiagCode::UnresolvableRead => "UnresolvableRead",
            DiagCode::NestingTooDeep => "NestingTooDeep",
            DiagCode::ParallelOverwrite => "ParallelOverwrite",
            DiagCode::UnjoinedBranches => "UnjoinedBranches",
            DiagCode::NoExit => "NoExit",
            DiagCode::JoinInput => "JoinInput",
            DiagCode::TypeMismatch => "TypeMismatch",
            DiagCode::AskOptions => "AskOptions",
            DiagCode::MissingCapability => "MissingCapability",
            DiagCode::UnreachableStep => "UnreachableStep",
            DiagCode::MixedOutput => "MixedOutput",
            DiagCode::EndsOnConfirmedTool => "EndsOnConfirmedTool",
            DiagCode::FallthroughAfterBranch => "FallthroughAfterBranch",
            DiagCode::PausableWithMemoryStore => "PausableWithMemoryStore",
            DiagCode::UnknownModelCaps => "UnknownModelCaps",
            DiagCode::UnusedPromptFile => "UnusedPromptFile",
            DiagCode::InvalidName => "InvalidName",
        }
    }

    pub fn all() -> &'static [DiagCode] {
        use DiagCode::*;
        &[
            Parse,
            DuplicateStep,
            StepKind,
            PromptsBoth,
            UnknownStep,
            UnknownName,
            ReservedName,
            InvalidName,
            UnknownTool,
            UnknownPerson,
            ReservedField,
            InvalidMeta,
            NonExhaustiveMatch,
            UnresolvableRead,
            NestingTooDeep,
            ParallelOverwrite,
            UnjoinedBranches,
            NoExit,
            JoinInput,
            TypeMismatch,
            AskOptions,
            MissingCapability,
            UnreachableStep,
            MixedOutput,
            EndsOnConfirmedTool,
            FallthroughAfterBranch,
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
