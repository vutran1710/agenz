//! Validate agent files: `cargo run -p agenz-loader --example check -- <files>`.
//! Environment variables read as `x`; prompts folders are read from beside each file.

use std::path::{Path, PathBuf};

fn read_dir(dir: &Path) -> Result<Vec<(String, String)>, String> {
    let mut out = vec![];
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).map_err(|e| e.to_string())? {
            let p = e.map_err(|e| e.to_string())?.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(text) = std::fs::read_to_string(&p) {
                let rel = p.strip_prefix(dir).map_err(|e| e.to_string())?;
                out.push((rel.to_string_lossy().replace('\\', "/"), text));
            }
        }
    }
    Ok(out)
}

fn main() {
    let env = |_: &str| Some("x".to_string());
    let mut bad = 0;
    for f in std::env::args().skip(1) {
        let src = std::fs::read_to_string(&f).unwrap();
        let base: PathBuf = Path::new(&f).parent().map(Path::to_path_buf).unwrap_or_default();
        let prompts = move |dir: &str| {
            let p = base.join(dir);
            if p.is_dir() { read_dir(&p).map(Some) } else { Ok(None) }
        };
        let opts = agenz_loader::LoadOptions {
            env: &env,
            caps: None,
            strict_env: false,
            origin: Some(f.clone()),
            prompts: Some(&prompts),
        };
        let ds = agenz_loader::validate(&src, &opts);
        if ds.iter().any(|d| d.is_error()) {
            bad += 1;
        }
        if !ds.is_empty() {
            println!("{f}");
            for d in ds {
                println!("  {d}");
            }
        }
    }
    println!("{bad} file(s) with errors");
}
