//! Loading fixture files as the facade would: the agent's text, its prompts folder read
//! from beside it, a fixed environment and a small capability table.

#![allow(dead_code)]

use std::path::{Path, PathBuf};

use agenz_loader::{LoadOptions, Loaded, PromptsFn};
use agenz_model::{Caps, Diagnostic, GatewayDecl, LoadErrors};

pub fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// Every file under `dir`, recursively, as (relative path with `/`, text).
fn read_dir(dir: &Path) -> Vec<(String, String)> {
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).expect("readable fixture folder") {
            let p = e.expect("entry").path();
            if p.is_dir() {
                stack.push(p);
            } else {
                let rel = p.strip_prefix(dir).expect("under dir").to_string_lossy().replace('\\', "/");
                out.push((rel, std::fs::read_to_string(&p).expect("text file")));
            }
        }
    }
    out.sort();
    out
}

pub fn env(name: &str) -> Option<String> {
    match name {
        "BILLING_TOKEN" => Some("secret-billing-token".into()),
        "SLACK_BOT_TOKEN" => Some("xoxb-test".into()),
        "OPENROUTER_API_KEY" => Some("or-key".into()),
        "CF_ACCOUNT_ID" => Some("acct".into()),
        _ => None,
    }
}

/// `text-only-*` models lack tools and structured output; `mystery-*` are unknown.
pub fn caps(_g: &GatewayDecl, model: &str) -> Option<Caps> {
    if model.starts_with("mystery") {
        None
    } else if model.starts_with("text-only") {
        Some(Caps::TEXT_ONLY)
    } else {
        Some(Caps::ALL)
    }
}

/// Load the agent file at `path`, reading its prompts folder from beside it.
pub fn load_file(path: &Path) -> Result<Loaded, LoadErrors> {
    let src = std::fs::read_to_string(path).expect("fixture");
    let base = path.parent().expect("parent").to_path_buf();
    let reader = move |dir: &str| -> Result<Option<Vec<(String, String)>>, String> {
        let p = base.join(dir);
        if p.is_dir() { Ok(Some(read_dir(&p))) } else { Ok(None) }
    };
    let prompts: &PromptsFn = &reader;
    let opts = LoadOptions {
        env: &env,
        caps: Some(&caps),
        strict_env: true,
        origin: Some(path.display().to_string()),
        prompts: Some(prompts),
    };
    agenz_loader::load(&src, &opts)
}

/// Load YAML text with no prompts folder.
pub fn load_str(src: &str) -> Result<Loaded, LoadErrors> {
    let opts = LoadOptions { env: &env, caps: Some(&caps), strict_env: true, origin: None, prompts: None };
    agenz_loader::load(src, &opts)
}

pub fn show(ds: &[Diagnostic]) -> String {
    ds.iter().map(|d| format!("  {} @ {}: {}", d.code.as_str(), d.path, d.message)).collect::<Vec<_>>().join("\n")
}

/// `# expect: Code @ path` and `# warn: Code @ path` lines of a fixture.
pub fn expectations(src: &str, tag: &str) -> Vec<(String, Option<String>)> {
    let prefix = format!("# {tag}:");
    src.lines()
        .filter_map(|l| l.trim().strip_prefix(&prefix))
        .map(|rest| match rest.split_once('@') {
            Some((code, path)) => (code.trim().to_string(), Some(path.trim().to_string())),
            None => (rest.trim().to_string(), None),
        })
        .collect()
}

pub fn matches(d: &Diagnostic, code: &str, path: &Option<String>) -> bool {
    d.code.as_str() == code && path.as_ref().is_none_or(|p| &d.path == p)
}
