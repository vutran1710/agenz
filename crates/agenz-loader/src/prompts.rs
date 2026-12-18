//! `prompts:`: a folder of Markdown files (`_system.md`, `<step>.md`,
//! `<step>.system.md`, `partials/*.md`), or a map of texts by step name.

use std::collections::HashSet;

use agenz_model::{DiagCode, Span};
use indexmap::IndexMap;

use crate::LoadOptions;
use crate::diags::{Diags, join};
use crate::yaml::{Node, NodeKind};

/// The folder used when `prompts:` is not set, if it exists beside the agent file.
pub const DEFAULT_PROMPTS: &str = "./prompts";

/// The system prompt of every prompt step.
pub(crate) const SYSTEM: &str = "_system";

enum Source {
    None,
    /// Files by path relative to the folder (`plan.md`, `partials/x.md`).
    Folder {
        shown: String,
        files: IndexMap<String, String>,
    },
    /// Texts by key (`draft`, `draft.system`, `_system`).
    Map {
        entries: IndexMap<String, (String, Span)>,
    },
}

/// One text found in `prompts:`.
#[derive(Clone, Debug)]
pub(crate) struct PromptText {
    pub text: String,
    /// `prompts/draft.md` for a file; `None` for a map entry.
    pub file: Option<String>,
}

pub(crate) struct Prompts {
    source: Source,
    span: Option<Span>,
    used: HashSet<String>,
}

impl Prompts {
    pub fn load(root: &Node, opts: &LoadOptions, d: &mut Diags) -> Prompts {
        let none = Prompts { source: Source::None, span: None, used: HashSet::new() };
        let Some(node) = root.get("prompts") else {
            // The default folder, when the agent was read from a file and it exists.
            // Diagnostics about it point at the top of the file.
            let Some(read) = opts.prompts else { return none };
            return match read(DEFAULT_PROMPTS) {
                Ok(Some(files)) => Prompts {
                    source: Source::Folder { shown: shown(DEFAULT_PROMPTS), files: files.into_iter().collect() },
                    span: Some(root.span),
                    used: HashSet::new(),
                },
                Ok(None) => none,
                Err(e) => {
                    d.at(DiagCode::Parse, "prompts", root, format!("{DEFAULT_PROMPTS}: {e}"));
                    none
                }
            };
        };
        match &node.kind {
            NodeKind::Str(dir) => {
                if dir.trim().is_empty() {
                    d.at(
                        DiagCode::Parse,
                        "prompts",
                        node,
                        "`prompts` is empty: name a folder, or give texts by step name",
                    );
                    return none;
                }
                let Some(read) = opts.prompts else {
                    d.at(
                        DiagCode::Parse,
                        "prompts",
                        node,
                        "a `prompts:` folder needs the agent's files: load the agent from a file",
                    );
                    return none;
                };
                match read(dir) {
                    Ok(Some(files)) => Prompts {
                        source: Source::Folder { shown: shown(dir), files: files.into_iter().collect() },
                        span: Some(node.span),
                        used: HashSet::new(),
                    },
                    Ok(None) => {
                        d.at(DiagCode::Parse, "prompts", node, format!("no folder `{dir}` beside the agent file"));
                        none
                    }
                    Err(e) => {
                        d.at(DiagCode::Parse, "prompts", node, format!("{dir}: {e}"));
                        none
                    }
                }
            }
            NodeKind::Map(entries) => {
                let mut out = IndexMap::new();
                for (k, span, v) in entries {
                    match v.as_str() {
                        Some(t) => {
                            out.insert(k.clone(), (t.to_string(), *span));
                        }
                        None => d.at(
                            DiagCode::Parse,
                            &join("prompts", k),
                            v,
                            format!("expected the prompt text, found {}", v.kind_name()),
                        ),
                    }
                }
                Prompts { source: Source::Map { entries: out }, span: Some(node.span), used: HashSet::new() }
            }
            _ => {
                d.at(DiagCode::Parse, "prompts", node, "`prompts` is a folder, or a map of texts by step name");
                none
            }
        }
    }

    /// Whether `prompts:` has text for `key` (`draft`, `draft.system`, `_system`).
    pub fn has(&self, key: &str) -> bool {
        match &self.source {
            Source::None => false,
            Source::Folder { files, .. } => files.contains_key(&format!("{key}.md")),
            Source::Map { entries } => entries.contains_key(key),
        }
    }

    /// Where `key` comes from, for messages.
    pub fn place(&self, key: &str) -> String {
        match &self.source {
            Source::Folder { shown, .. } => format!("{shown}/{key}.md"),
            _ => join("prompts", key),
        }
    }

    /// The text for `key`, with `{% include %}`s expanded. Marks it used.
    pub fn text(&mut self, key: &str, path: &str, d: &mut Diags) -> Option<PromptText> {
        let (raw, file) = match &self.source {
            Source::None => return None,
            Source::Folder { shown, files } => {
                let name = format!("{key}.md");
                let t = files.get(&name)?.clone();
                (t, Some(format!("{shown}/{name}")))
            }
            Source::Map { entries } => (entries.get(key)?.0.clone(), None),
        };
        self.used.insert(match &self.source {
            Source::Folder { .. } => format!("{key}.md"),
            _ => key.to_string(),
        });
        let origin = file.clone().unwrap_or_else(|| join("prompts", key));
        let text = self.expand(&raw, &origin, path, d, 0)?;
        Some(PromptText { text, file })
    }

    /// Expand `{% include "x.md" %}` from the prompts folder.
    pub fn expand(&mut self, text: &str, origin: &str, path: &str, d: &mut Diags, depth: usize) -> Option<String> {
        if !text.contains("include") {
            return Some(text.to_string());
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(start) = rest.find("{%") {
            let Some(len) = rest[start..].find("%}") else { break };
            let tag = &rest[start + 2..start + len];
            let inner = tag.trim_matches(|c: char| c == '-' || c.is_whitespace());
            let Some(arg) = inner.strip_prefix("include") else {
                out.push_str(&rest[..start + len + 2]);
                rest = &rest[start + len + 2..];
                continue;
            };
            let name = arg.trim().trim_matches(|c| c == '"' || c == '\'');
            out.push_str(&rest[..start]);
            rest = &rest[start + len + 2..];
            let name = name.trim_start_matches("./");
            let (shown, found) = match &self.source {
                Source::Folder { shown, files } => (shown.clone(), files.get(name).cloned()),
                _ => {
                    let at = self.span;
                    d.push(
                        DiagCode::Parse,
                        path,
                        at,
                        format!("{origin}: `{{% include \"{name}\" %}}` needs a prompts folder to read `{name}` from"),
                    );
                    return None;
                }
            };
            let Some(body) = found else {
                d.push(
                    DiagCode::Parse,
                    path,
                    self.span,
                    format!("{origin}: includes `{name}`, but `{shown}/{name}` does not exist"),
                );
                return None;
            };
            if depth >= 8 {
                d.push(DiagCode::Parse, path, self.span, format!("{origin}: includes nest too deeply (at `{name}`)"));
                return None;
            }
            self.used.insert(name.to_string());
            let expanded = self.expand(&body, &format!("{shown}/{name}"), path, d, depth + 1)?;
            out.push_str(&expanded);
        }
        out.push_str(rest);
        Some(out)
    }

    /// `UnusedPromptFile` for every file (or map entry) no step used.
    pub fn report_unused(&self, d: &mut Diags) {
        match &self.source {
            Source::None => {}
            Source::Folder { shown, files } => {
                for name in files.keys() {
                    let lower = name.to_ascii_lowercase();
                    if self.used.contains(name)
                        || !lower.ends_with(".md")
                        || lower == "readme.md"
                        || name.starts_with("partials/")
                    {
                        continue;
                    }
                    d.push(
                        DiagCode::UnusedPromptFile,
                        "prompts",
                        self.span,
                        format!("`{shown}/{name}` matches no prompt step; rename it to `<step>.md` or remove it"),
                    );
                }
            }
            Source::Map { entries } => {
                for (k, (_, span)) in entries {
                    if !self.used.contains(k) {
                        d.push(
                            DiagCode::UnusedPromptFile,
                            &join("prompts", k),
                            Some(*span),
                            format!("`prompts.{k}` matches no prompt step"),
                        );
                    }
                }
            }
        }
    }
}

/// `./prompts` shown as `prompts`.
fn shown(dir: &str) -> String {
    dir.trim().trim_start_matches("./").trim_end_matches('/').to_string()
}
