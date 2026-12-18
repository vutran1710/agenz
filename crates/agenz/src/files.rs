//! Files an agent file refers to: its prompts folder.

use std::path::{Path, PathBuf};

/// A reader for [`LoadOptions::prompts`](agenz_loader::LoadOptions::prompts): every
/// file under the folder, recursively, as `(path, text)` with `/`-separated paths
/// relative to it (`plan.md`, `partials/tone.md`), sorted. `Ok(None)` when the folder
/// does not exist. A relative folder is resolved against `base`, usually [`agent_dir`]
/// of the agent file.
pub fn prompt_reader(base: impl Into<PathBuf>) -> impl Fn(&str) -> PromptFiles {
    let base = base.into();
    move |dir: &str| read_prompts(&base.join(dir))
}

/// What a prompt reader returns: the folder's files as `(path, text)`, or `None` when the
/// folder does not exist.
pub type PromptFiles = Result<Option<Vec<(String, String)>>, String>;

/// The folder an agent file's relative paths resolve against: the file's own folder.
pub fn agent_dir(file: &Path) -> PathBuf {
    match file.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

fn read_prompts(dir: &Path) -> PromptFiles {
    if !dir.exists() {
        return Ok(None);
    }
    if !dir.is_dir() {
        return Err(format!("the prompts folder `{}` is not a folder", dir.display()));
    }
    let mut out = vec![];
    walk(dir, "", &mut out)?;
    out.sort();
    Ok(Some(out))
}

fn walk(dir: &Path, prefix: &str, out: &mut Vec<(String, String)>) -> Result<(), String> {
    let unreadable = |e: std::io::Error| format!("cannot read the prompts folder `{}`: {e}", dir.display());
    for entry in std::fs::read_dir(dir).map_err(unreadable)? {
        let path = entry.map_err(unreadable)?.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        if name.starts_with('.') {
            continue;
        }
        let rel = format!("{prefix}{name}");
        if path.is_dir() {
            walk(&path, &format!("{rel}/"), out)?;
        } else if path.is_file() {
            let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read `{}`: {e}", path.display()))?;
            out.push((rel, text));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_files_recursively_and_skips_dotfiles() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("prompts/partials")).unwrap();
        std::fs::write(d.path().join("prompts/plan.md"), "Plan").unwrap();
        std::fs::write(d.path().join("prompts/partials/tone.md"), "Calm").unwrap();
        std::fs::write(d.path().join("prompts/.gitkeep"), "").unwrap();
        let read = prompt_reader(d.path());
        assert_eq!(
            read("prompts").unwrap(),
            Some(vec![("partials/tone.md".into(), "Calm".into()), ("plan.md".into(), "Plan".into())])
        );
        assert_eq!(read("missing").unwrap(), None);
    }
}
