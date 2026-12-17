//! `agenz codegen`: host types from an agent's inputs, outputs, declared types and
//! tool contracts, plus a typed wrapper around the binding's `agent(...)`.

use agenz::model::{IndexMap, Program, RecordTy, SumTy, Ty, TypeDef};

/// `snake_case` / `kebab-case` → `PascalCase`.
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

/// Inline records found while mapping types get named classes/interfaces.
struct Pending {
    name: String,
    record: RecordTy,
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
        pending: Vec<Pending>,
        emitted: Vec<String>,
        needs_custom: bool,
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
                        Ty::Named(n) if self.p.types.sum(n).is_some() => n.clone(),
                        _ => "str".into(),
                    };
                    format!("dict[{key}, {}]", self.ty(v, &format!("{hint}Value")))
                }
                Ty::Record(r) => {
                    self.pending.push(Pending { name: hint.to_string(), record: (**r).clone() });
                    hint.to_string()
                }
                Ty::Named(n) => n.clone(),
                Ty::OrCustom(i) => {
                    self.needs_custom = true;
                    format!("Union[{}, CustomAnswer]", self.ty(i, hint))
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
            for (v, payload) in &s.variants {
                if let Some(r) = payload {
                    let pname = format!("{name}{}", pascal(v));
                    self.record(&pname, r, None);
                    let case = format!("{pname}Case");
                    self.out.push_str(&format!(
                        "\nclass {case}(BaseModel):\n    \"\"\"`{{\"{v}\": {{...}}}}`\"\"\"\n\n    model_config = ConfigDict(extra=\"forbid\")\n\n    {v}: {pname}\n\n"
                    ));
                    alts.push(case);
                }
            }
            let rhs = if alts.len() == 1 { alts.remove(0) } else { format!("Union[{}]", alts.join(", ")) };
            self.out.push_str(&format!("\n{name} = {rhs}\n"));
            self.emitted.push(name.to_string());
        }

        fn flush_pending(&mut self) {
            while let Some(pd) = self.pending.pop() {
                if !self.emitted.contains(&pd.name) {
                    self.record(&pd.name, &pd.record, None);
                }
            }
        }
    }

    /// Generate a Python module (Pydantic v2 models + a typed wrapper).
    pub fn generate(p: &Program, file_name: &str) -> String {
        let mut g = Gen { p, out: String::new(), pending: vec![], emitted: vec![], needs_custom: false };
        for (name, def) in &p.types.defs {
            match def {
                TypeDef::Record(r) => g.record(name, r, None),
                TypeDef::Sum(s) => g.sum(name, s),
            }
            g.flush_pending();
        }
        g.record("Input", &RecordTy::new(p.inputs.clone()), Some("Run input."));
        g.flush_pending();
        let outputs = p.output_types();
        g.record("Output", &RecordTy::new(outputs), Some("Run output (`result.output` when completed)."));
        g.flush_pending();
        let mut tools = vec![];
        for (name, c) in &p.tools {
            let base = pascal(name);
            let input = match &c.input {
                Ty::Record(r) => {
                    g.record(&format!("{base}Input"), r, c.description.as_deref());
                    format!("{base}Input")
                }
                other => g.ty(other, &format!("{base}Input")),
            };
            g.flush_pending();
            let output = match &c.output {
                Ty::Record(r) => {
                    g.record(&format!("{base}Output"), r, None);
                    format!("{base}Output")
                }
                other => g.ty(other, &format!("{base}Output")),
            };
            g.flush_pending();
            tools.push((
                name.clone(),
                input,
                output,
                matches!(c.input, Ty::Record(_)),
                matches!(c.output, Ty::Record(_)),
            ));
        }

        let mut s = format!(
            "# Generated by `agenz codegen` from {file_name} (agent `{}`{}). Do not edit.\n\
             from __future__ import annotations\n\n\
             import inspect\n\
             from typing import Any, Awaitable, Callable, Literal, Optional, Union\n\n\
             from pydantic import BaseModel, ConfigDict, Field\n\n\
             AGENT_NAME = \"{}\"\n\
             AGENT_FILE = \"{file_name}\"\n",
            p.name,
            p.version.as_ref().map(|v| format!(" v{v}")).unwrap_or_default(),
            p.name
        );
        if g.needs_custom {
            s.push_str("\n\nclass CustomAnswer(BaseModel):\n    \"\"\"A free-text answer to an `ask(..., custom: true)`.\"\"\"\n\n    custom: str\n");
        }
        s.push_str(&g.out);

        // Typed wrapper.
        s.push_str(
            "\n\nclass TypedResult:\n    \"\"\"A run result whose `output` is parsed into `Output` when the run completed.\"\"\"\n\n    def __init__(self, raw: Any) -> None:\n        self.raw = raw\n        self.status: str = raw.status\n        self.run_id: str = raw.run_id\n        self.pending = raw.pending\n        self.error = raw.error\n        self.meta = raw.meta\n        self.output: Optional[Output] = Output.model_validate(raw.output) if raw.status == \"completed\" and raw.output is not None else None\n\n",
        );
        s.push_str(&format!(
            "\nclass {}Agent:\n    \"\"\"Typed wrapper around `agenz.agent(...)` for `{}`.\"\"\"\n\n    def __init__(self, path: str = AGENT_FILE, **kwargs: Any) -> None:\n        import agenz\n\n        self.raw = agenz.agent(path, **kwargs)\n\n    async def run(self, input: Input) -> TypedResult:\n        return TypedResult(await self.raw.run(input.model_dump(mode=\"json\", by_alias=True, exclude_none=True)))\n\n    def run_sync(self, input: Input) -> TypedResult:\n        return TypedResult(self.raw.run_sync(input.model_dump(mode=\"json\", by_alias=True, exclude_none=True)))\n\n    async def resume(self, run_id: str, answers: dict[str, Any]) -> TypedResult:\n        return TypedResult(await self.raw.resume(run_id, answers))\n",
            pascal(&p.name),
            p.name
        ));
        for (name, input, output, in_rec, out_rec) in &tools {
            let conv_in = if *in_rec {
                format!("{input}.model_validate(kwargs)")
            } else {
                "next(iter(kwargs.values()), None)".into()
            };
            let conv_out = if *out_rec {
                "out.model_dump(mode=\"json\", by_alias=True, exclude_none=True) if isinstance(out, BaseModel) else out"
            } else {
                "out"
            };
            s.push_str(&format!(
                "\n    def tool_{fname}(self, fn: Callable[[{input}], Union[{output}, Awaitable[{output}]]]) -> Callable[[{input}], Union[{output}, Awaitable[{output}]]]:\n        \"\"\"Register the `{name}` tool with typed input and output.\"\"\"\n\n        async def _call(**kwargs: Any) -> Any:\n            out = fn({conv_in})\n            if inspect.isawaitable(out):\n                out = await out\n            return {conv_out}\n\n        self.raw.tool(\"{name}\")(_call)\n        return fn\n",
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
                    Ty::Named(n) if self.p.types.sum(n).is_some() => format!("Partial<Record<{n}, {}>>", self.ty(v)),
                    _ => format!("Record<string, {}>", self.ty(v)),
                },
                Ty::Record(r) => self.inline(r),
                Ty::Named(n) => n.clone(),
                Ty::OrCustom(i) => format!("{} | {{ custom: string }}", self.ty(i)),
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

        fn interface(&self, name: &str, r: &RecordTy, doc: Option<&str>) -> String {
            let doc = doc.map(|d| format!("/** {} */\n", d.replace("*/", "* /"))).unwrap_or_default();
            format!("{doc}export interface {name} {{\n{}}}\n", self.fields(r, "  "))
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
            s.push_str(&match def {
                TypeDef::Record(r) => g.interface(name, r, None),
                TypeDef::Sum(sm) => g.sum(name, sm),
            });
            s.push('\n');
        }
        s.push_str(&g.interface("Input", &RecordTy::new(p.inputs.clone()), Some("Run input.")));
        s.push('\n');
        s.push_str(&g.interface(
            "Output",
            &RecordTy::new(p.output_types()),
            Some("Run output (`result.output` when completed)."),
        ));
        s.push('\n');
        let mut tools: IndexMap<String, (String, String)> = IndexMap::new();
        for (name, c) in &p.tools {
            let base = pascal(name);
            let (i, o) = (format!("{base}Input"), format!("{base}Output"));
            s.push_str(&format!("export type {i} = {};\n", g.ty(&c.input)));
            s.push_str(&format!("export type {o} = {};\n", g.ty(&c.output)));
            tools.insert(name.clone(), (i, o));
        }
        s.push_str("\n/** Tool implementations, by tool name. */\nexport interface Tools {\n");
        for (name, (i, o)) in &tools {
            s.push_str(&format!("  {}: (input: {i}, ctx?: unknown) => {o} | Promise<{o}>;\n", key(name)));
        }
        s.push_str("}\n\n");
        s.push_str(
            "export type TypedRunResult = Omit<RunResult, \"output\"> & { output?: Output | null };\n\n\
             type LoadOptions = Parameters<typeof loadAgent>[1];\n\n\
             /** Load the agent with typed `run`, `resume` and tool registration. */\n\
             export async function agent(path: string = AGENT_FILE, options?: LoadOptions) {\n\
             \x20 const raw = await loadAgent(path, options);\n\
             \x20 const typed = {\n\
             \x20   raw,\n\
             \x20   run: (input: Input, opts?: { signal?: AbortSignal }) => raw.run(input as unknown as Record<string, unknown>, opts) as Promise<TypedRunResult>,\n\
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
