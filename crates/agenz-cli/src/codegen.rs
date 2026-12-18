//! `agenz codegen`: host types from an agent file (its `types:`, each classify step's
//! categories, the inputs of the tools the app provides, and the possible final
//! results), plus a typed wrapper around the binding's `agent(...)`.

use agenz::model::{Action, Next, Program, RecordTy, SumTy, Target, ToolRunner, Ty, TypeDef};

/// `snake_case` / `kebab-case` / `step.categories` → `PascalCase`.
pub fn pascal(s: &str) -> String {
    s.split(['_', '-', '.', ' '])
        .filter(|p| !p.is_empty())
        .map(|p| {
            let mut c = p.chars();
            match c.next() {
                Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

/// A declared type's name in generated code: as written, except the names the loader
/// makes up (`topic.categories` → `TopicCategories`).
fn type_name(n: &str) -> String {
    if n.contains('.') { pascal(n) } else { n.to_string() }
}

/// The tools the app provides (`{}` in the file), with their input type if declared.
fn app_tools(p: &Program) -> Vec<(&str, Option<&Ty>)> {
    p.tools.values().filter(|t| t.runner == ToolRunner::App).map(|t| (t.name.as_str(), t.input.as_ref())).collect()
}

/// The types a run can end with: the result of every step after which the run can end,
/// deduplicated, in file order. `None` when one of them is unknown (a step that only
/// routes passes on the result before it).
fn final_types(p: &Program) -> Option<Vec<Ty>> {
    let ends = |next: &Next| match next {
        Next::Default { to } => to.is_none(),
        Next::To { target } => matches!(target, Target::End),
        Next::Cases { cases } => cases.iter().any(|c| matches!(c.target, Target::End)),
    };
    let mut out: Vec<Ty> = vec![];
    for s in p.steps.values().filter(|s| ends(&s.next)) {
        if matches!(s.action, Action::Route) || s.result_ty == Ty::Json {
            return None;
        }
        if !out.contains(&s.result_ty) {
            out.push(s.result_ty.clone());
        }
    }
    (!out.is_empty()).then_some(out)
}

pub mod python {
    use super::*;

    const KEYWORDS: &[&str] = &[
        "False", "None", "True", "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del",
        "elif", "else", "except", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda", "nonlocal",
        "not", "or", "pass", "raise", "return", "try", "while", "with", "yield",
    ];

    struct Gen<'a> {
        p: &'a Program,
        out: String,
        /// Inline records met while mapping types, to emit as named classes.
        pending: Vec<(String, RecordTy)>,
        emitted: Vec<String>,
        needs_other: bool,
    }

    impl Gen<'_> {
        fn ty(&mut self, t: &Ty, hint: &str) -> String {
            match t {
                Ty::Bool => "bool".into(),
                Ty::Int => "int".into(),
                Ty::Number => "float".into(),
                Ty::String => "str".into(),
                Ty::Json => "Any".into(),
                Ty::Null => "None".into(),
                Ty::Optional(i) => format!("Optional[{}]", self.ty(i, hint)),
                Ty::List(i) => format!("list[{}]", self.ty(i, &format!("{hint}Item"))),
                Ty::Map(k, v) => {
                    let key = match &**k {
                        Ty::Named(n) if self.p.types.sum(n).is_some() => type_name(n),
                        _ => "str".into(),
                    };
                    format!("dict[{key}, {}]", self.ty(v, &format!("{hint}Value")))
                }
                Ty::Record(r) => {
                    self.pending.push((hint.to_string(), (**r).clone()));
                    hint.to_string()
                }
                Ty::Named(n) => type_name(n),
                Ty::OrCustom(i) => {
                    self.needs_other = true;
                    format!("Union[{}, Other]", self.ty(i, hint))
                }
                Ty::Result(i) => format!("dict[str, Any]  # {{'Ok': {}}} or {{'Err': {{...}}}}", self.ty(i, hint)),
            }
        }

        fn field_name(name: &str) -> (String, Option<String>) {
            let ok = name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !name.starts_with(|c: char| c.is_ascii_digit());
            if ok && !KEYWORDS.contains(&name) {
                (name.to_string(), None)
            } else {
                (format!("{}_", name.replace(|c: char| !c.is_ascii_alphanumeric(), "_")), Some(name.to_string()))
            }
        }

        fn record(&mut self, name: &str, r: &RecordTy, doc: Option<&str>) {
            let mut body = String::new();
            if let Some(d) = doc {
                body.push_str(&format!("    \"\"\"{}\"\"\"\n\n", d.replace("\"\"\"", "'''")));
            }
            body.push_str("    model_config = ConfigDict(extra=\"forbid\", populate_by_name=True)\n\n");
            for (f, t) in &r.fields {
                let ty = self.ty(t, &format!("{name}{}", pascal(f)));
                let (pyname, alias) = Self::field_name(f);
                let optional = matches!(t, Ty::Optional(_));
                let default = match (optional, &alias) {
                    (true, Some(a)) => format!(" = Field(default=None, alias=\"{a}\")"),
                    (true, None) => " = None".into(),
                    (false, Some(a)) => format!(" = Field(alias=\"{a}\")"),
                    (false, None) => String::new(),
                };
                body.push_str(&format!("    {pyname}: {ty}{default}\n"));
            }
            if r.fields.is_empty() {
                body.push_str("    pass\n");
            }
            self.out.push_str(&format!("\nclass {name}(BaseModel):\n{body}\n"));
            self.emitted.push(name.to_string());
        }

        fn sum(&mut self, name: &str, s: &SumTy) {
            let mut alts = vec![];
            let units: Vec<String> =
                s.variants.iter().filter(|(_, p)| p.is_none()).map(|(v, _)| format!("\"{v}\"")).collect();
            if !units.is_empty() {
                alts.push(format!("Literal[{}]", units.join(", ")));
            }
            for (v, fields) in &s.variants {
                if let Some(r) = fields {
                    let fname = format!("{name}{}", pascal(v));
                    self.record(&fname, r, None);
                    let case = format!("{fname}Case");
                    self.out.push_str(&format!(
                        "\nclass {case}(BaseModel):\n    \"\"\"`{{\"{v}\": {{...}}}}`\"\"\"\n\n    model_config = ConfigDict(extra=\"forbid\")\n\n    {v}: {fname}\n\n"
                    ));
                    alts.push(case);
                }
            }
            let rhs = if alts.len() == 1 { alts.remove(0) } else { format!("Union[{}]", alts.join(", ")) };
            self.out.push_str(&format!("\n{name} = {rhs}\n"));
            self.emitted.push(name.to_string());
        }

        fn flush_pending(&mut self) {
            while let Some((name, r)) = self.pending.pop() {
                if !self.emitted.contains(&name) {
                    self.record(&name, &r, None);
                }
            }
        }
    }

    /// Generate a Python module (Pydantic v2 models + a typed wrapper).
    pub fn generate(p: &Program, file_name: &str) -> String {
        let mut g = Gen { p, out: String::new(), pending: vec![], emitted: vec![], needs_other: false };
        for (name, def) in &p.types.defs {
            match def {
                TypeDef::Record(r) => g.record(&type_name(name), r, None),
                TypeDef::Sum(s) => g.sum(&type_name(name), s),
            }
            g.flush_pending();
        }
        let output = match final_types(p) {
            Some(tys) => {
                let alts: Vec<String> = tys.iter().map(|t| g.ty(t, "Output")).collect();
                if alts.len() == 1 { alts[0].clone() } else { format!("Union[{}]", alts.join(", ")) }
            }
            None => "Any".into(),
        };
        g.flush_pending();
        let mut tools = vec![];
        for (name, input) in app_tools(p) {
            let ty = match input {
                Some(t) => g.ty(t, &format!("{}Input", pascal(name))),
                None => "dict[str, Any]".into(),
            };
            g.flush_pending();
            let model = input.is_some_and(|t| p.types.record_of(t).is_some());
            tools.push((name.to_string(), ty, model));
        }

        let mut s = format!(
            "# Generated by `agenz codegen` from {file_name} (agent `{}`{}). Do not edit.\n\
             from __future__ import annotations\n\n\
             import inspect\n\
             from typing import Any, Awaitable, Callable, Literal, Optional, Union\n\n\
             from pydantic import BaseModel, ConfigDict, Field, TypeAdapter\n\n\
             AGENT_NAME = \"{}\"\n\
             AGENT_FILE = \"{file_name}\"\n",
            p.name,
            p.version.as_ref().map(|v| format!(" v{v}")).unwrap_or_default(),
            p.name
        );
        if g.needs_other {
            s.push_str("\n\nclass Other(BaseModel):\n    \"\"\"A free-text answer, where an ask allows one.\"\"\"\n\n    other: str\n");
        }
        s.push_str(&g.out);
        s.push_str(&format!(
            "\n# The possible final results: `result.output` when the run completed.\nOutput = {output}\n"
        ));
        s.push_str(
            "\n\nclass TypedResult:\n    \"\"\"A run result whose `output` is parsed into `Output` when the run completed.\"\"\"\n\n    def __init__(self, raw: Any) -> None:\n        self.raw = raw\n        self.status: str = raw.status\n        self.run_id: str = raw.run_id\n        self.partial = raw.partial\n        self.pending = raw.pending\n        self.error = raw.error\n        self.meta = raw.meta\n        self.output: Optional[Output] = TypeAdapter(Output).validate_python(raw.output) if raw.status == \"completed\" else None\n\n",
        );
        s.push_str(&format!(
            "\nclass {}Agent:\n    \"\"\"Typed wrapper around `agenz.agent(...)` for `{}`.\"\"\"\n\n    def __init__(self, path: str = AGENT_FILE, **kwargs: Any) -> None:\n        import agenz\n\n        self.raw = agenz.agent(path, **kwargs)\n\n    async def run(self, text: str, context: Optional[dict[str, Any]] = None) -> TypedResult:\n        return TypedResult(await self.raw.run(text, context=context))\n\n    def run_sync(self, text: str, context: Optional[dict[str, Any]] = None) -> TypedResult:\n        return TypedResult(self.raw.run_sync(text, context=context))\n\n    async def resume(self, run_id: str, answers: dict[str, Any]) -> TypedResult:\n        return TypedResult(await self.raw.resume(run_id, answers))\n",
            pascal(&p.name),
            p.name
        ));
        for (name, ty, model) in &tools {
            let arg = if *model { format!("{ty}.model_validate(kwargs)") } else { "kwargs".into() };
            s.push_str(&format!(
                "\n    def tool_{fname}(self, fn: Callable[[{ty}], Any]) -> Callable[[{ty}], Any]:\n        \"\"\"Register the `{name}` tool with a typed input.\"\"\"\n\n        async def _call(**kwargs: Any) -> Any:\n            out = fn({arg})\n            if inspect.isawaitable(out):\n                out = await out\n            return out.model_dump(mode=\"json\", by_alias=True, exclude_none=True) if isinstance(out, BaseModel) else out\n\n        _call.__doc__ = fn.__doc__\n        self.raw.tool(\"{name}\")(_call)\n        return fn\n",
                fname = name.replace(|c: char| !c.is_ascii_alphanumeric(), "_"),
            ));
        }
        s
    }
}

pub mod typescript {
    use super::*;

    struct Gen<'a> {
        p: &'a Program,
    }

    fn key(k: &str) -> String {
        let ok = k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
            && !k.starts_with(|c: char| c.is_ascii_digit());
        if ok { k.to_string() } else { format!("{k:?}") }
    }

    impl Gen<'_> {
        fn ty(&self, t: &Ty) -> String {
            match t {
                Ty::Bool => "boolean".into(),
                Ty::Int | Ty::Number => "number".into(),
                Ty::String => "string".into(),
                Ty::Json => "unknown".into(),
                Ty::Null => "null".into(),
                Ty::Optional(i) => format!("{} | null", self.ty(i)),
                Ty::List(i) => {
                    let inner = self.ty(i);
                    if inner.contains(' ') { format!("Array<{inner}>") } else { format!("{inner}[]") }
                }
                Ty::Map(k, v) => match &**k {
                    Ty::Named(n) if self.p.types.sum(n).is_some() => {
                        format!("Partial<Record<{}, {}>>", type_name(n), self.ty(v))
                    }
                    _ => format!("Record<string, {}>", self.ty(v)),
                },
                Ty::Record(r) => self.inline(r),
                Ty::Named(n) => type_name(n),
                Ty::OrCustom(i) => format!("{} | {{ other: string }}", self.ty(i)),
                Ty::Result(i) => {
                    format!("{{ Ok: {} }} | {{ Err: {{ kind: string; message: string; step?: string }} }}", self.ty(i))
                }
            }
        }

        fn fields(&self, r: &RecordTy, indent: &str) -> String {
            let mut s = String::new();
            for (f, t) in &r.fields {
                let opt = if matches!(t, Ty::Optional(_)) { "?" } else { "" };
                s.push_str(&format!("{indent}{}{opt}: {};\n", key(f), self.ty(t)));
            }
            s
        }

        fn inline(&self, r: &RecordTy) -> String {
            let parts: Vec<String> = r
                .fields
                .iter()
                .map(|(f, t)| {
                    format!("{}{}: {}", key(f), if matches!(t, Ty::Optional(_)) { "?" } else { "" }, self.ty(t))
                })
                .collect();
            format!("{{ {} }}", parts.join("; "))
        }

        fn interface(&self, name: &str, r: &RecordTy) -> String {
            format!("export interface {name} {{\n{}}}\n", self.fields(r, "  "))
        }

        fn sum(&self, name: &str, s: &SumTy) -> String {
            let alts: Vec<String> = s
                .variants
                .iter()
                .map(|(v, p)| match p {
                    None => format!("{v:?}"),
                    Some(r) => format!("{{ {}: {} }}", key(v), self.inline(r)),
                })
                .collect();
            format!("export type {name} =\n  | {};\n", alts.join("\n  | "))
        }
    }

    /// Generate a TypeScript module (types + a typed wrapper).
    pub fn generate(p: &Program, file_name: &str) -> String {
        let g = Gen { p };
        let mut s = format!(
            "// Generated by `agenz codegen` from {file_name} (agent `{}`{}). Do not edit.\n\
             import {{ agent as loadAgent }} from \"agenz\";\n\
             import type {{ RunResult }} from \"agenz\";\n\n\
             export const AGENT_NAME = {:?};\n\
             export const AGENT_FILE = {file_name:?};\n\n",
            p.name,
            p.version.as_ref().map(|v| format!(" v{v}")).unwrap_or_default(),
            p.name
        );
        for (name, def) in &p.types.defs {
            let name = type_name(name);
            s.push_str(&match def {
                TypeDef::Record(r) => g.interface(&name, r),
                TypeDef::Sum(sm) => g.sum(&name, sm),
            });
            s.push('\n');
        }
        let output = match final_types(p) {
            Some(tys) => tys.iter().map(|t| g.ty(t)).collect::<Vec<_>>().join(" | "),
            None => "unknown".into(),
        };
        s.push_str(&format!("/** The possible final results: `result.output` when the run completed. */\nexport type Output = {output};\n\n"));
        s.push_str("/** Tool implementations the app provides, by tool name. */\nexport interface Tools {\n");
        for (name, input) in app_tools(p) {
            let i = input.map(|t| g.ty(t)).unwrap_or_else(|| "Record<string, unknown>".into());
            s.push_str(&format!("  {}: (input: {i}, ctx?: unknown) => unknown;\n", key(name)));
        }
        s.push_str("}\n\n");
        s.push_str(
            "export type TypedRunResult = Omit<RunResult, \"output\"> & { output?: Output | null };\n\n\
             type LoadOptions = Parameters<typeof loadAgent>[1];\n\
             type RunOptions = { context?: Record<string, unknown>; signal?: AbortSignal };\n\n\
             /** Load the agent with typed `run`, `resume` and tool registration. */\n\
             export async function agent(path: string = AGENT_FILE, options?: LoadOptions) {\n\
             \x20 const raw = await loadAgent(path, options);\n\
             \x20 const typed = {\n\
             \x20   raw,\n\
             \x20   run: (text: string, opts?: RunOptions) => raw.run(text, opts) as Promise<TypedRunResult>,\n\
             \x20   resume: (runId: string, answers: Record<string, unknown>) => raw.resume(runId, answers) as Promise<TypedRunResult>,\n\
             \x20   tool<K extends keyof Tools>(name: K, fn: Tools[K]) {\n\
             \x20     raw.tool(name as string, fn as never);\n\
             \x20     return typed;\n\
             \x20   },\n\
             \x20 };\n\
             \x20 return typed;\n\
             }\n",
        );
        s
    }
}
