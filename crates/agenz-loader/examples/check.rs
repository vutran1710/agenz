//! Validate agent files: `cargo run -p agenz-loader --example check -- <files>`.
fn main() {
    let env = |_: &str| Some("x".to_string());
    let opts = agenz_loader::LoadOptions { env: &env, caps: None, strict_env: false, origin: None, prompts: None };
    let mut bad = 0;
    for f in std::env::args().skip(1) {
        let src = std::fs::read_to_string(&f).unwrap();
        let ds = agenz_loader::validate(&src, &opts);
        let errs: Vec<_> = ds.iter().filter(|d| d.is_error()).collect();
        if !errs.is_empty() {
            bad += 1;
            println!("{f}");
            for d in ds {
                println!("  {d}");
            }
        }
    }
    println!("{bad} file(s) with errors");
}
