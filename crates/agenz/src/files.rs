//! Files an agent file refers to: its `prompts:` directory.

use std::path::{Path, PathBuf};

/// A reader for [`LoadOptions::prompts`](agenz_loader::LoadOptions::prompts): every
/// `.md` file directly in the directory, sorted by name. A relative directory is resolved
/// against `base`, usually [`agent_dir`] of the agent file.
pub fn prompt_reader(base: impl Into<PathBuf>) -> impl Fn(&str) -> Result<Vec<(String, String)>, String> {
    let base = base.into();
    move |dir: &str| read_prompts(&base.join(dir))
}

/// The directory an agent file's relative paths resolve against: the file's own
/// directory.
pub fn agent_dir(file: &Path) -> PathBuf {
    match file.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

fn read_prompts(dir: &Path) -> Result<Vec<(String, String)>, String> {
    let unreadable = |e: std::io::Error| format!("cannot read the prompts directory `{}`: {e}", dir.display());
    let mut out = vec![];
    for entry in std::fs::read_dir(dir).map_err(unreadable)? {
        let path = entry.map_err(unreadable)?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if !name.ends_with(".md") || !path.is_file() {
            continue;
        }
        let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read `{}`: {e}", path.display()))?;
        out.push((name.to_string(), text));
    }
    out.sort();
    Ok(out)
}
