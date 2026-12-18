//! One test per fixture file.
//!
//! - `fixtures/invalid/*.agent.yaml` must fail to load with every diagnostic its
//!   `# expect: Code @ path` lines name (cascades are allowed).
//! - `fixtures/valid/**` must load, with exactly the warnings its `# warn:` lines name.
//! - The repository's example agents must load.

mod common;

use std::path::PathBuf;

use common::{expectations, load_file, matches, show};
use rstest::rstest;

#[rstest]
fn invalid(
    #[base_dir = "tests/fixtures/invalid"]
    #[files("*.agent.yaml")]
    path: PathBuf,
) {
    let src = std::fs::read_to_string(&path).unwrap();
    let want = expectations(&src, "expect");
    assert!(!want.is_empty(), "{} has no `# expect:` line", path.display());
    let ds = match load_file(&path) {
        Ok(l) => panic!("{} loaded, but should fail; warnings:\n{}", path.display(), show(&l.warnings)),
        Err(e) => e.diagnostics,
    };
    for (code, at) in &want {
        assert!(
            ds.iter().any(|d| matches(d, code, at)),
            "{}: no {code} @ {}; got:\n{}",
            path.display(),
            at.as_deref().unwrap_or("*"),
            show(&ds)
        );
    }
    for d in &ds {
        assert!(d.span.is_some(), "{}: {} has no span", path.display(), d.code.as_str());
    }
}

#[rstest]
fn valid(
    #[base_dir = "tests/fixtures/valid"]
    #[files("*.agent.yaml")]
    #[files("*/agent.yaml")]
    path: PathBuf,
) {
    let src = std::fs::read_to_string(&path).unwrap();
    let want = expectations(&src, "warn");
    let loaded = match load_file(&path) {
        Ok(l) => l,
        Err(e) => panic!("{} failed to load:\n{}", path.display(), show(&e.diagnostics)),
    };
    let got = &loaded.warnings;
    for (code, at) in &want {
        assert!(
            got.iter().any(|d| matches(d, code, at)),
            "{}: no {code} @ {}; got:\n{}",
            path.display(),
            at.as_deref().unwrap_or("*"),
            show(got)
        );
    }
    for d in got {
        assert!(d.span.is_some(), "{}: {} has no span", path.display(), d.code.as_str());
        assert!(
            want.iter().any(|(c, at)| matches(d, c, at)),
            "{}: unexpected warning:\n{}",
            path.display(),
            show(std::slice::from_ref(d))
        );
    }
    // Every program renders as a graph, and its digest is stable.
    assert!(agenz_loader::mermaid::graph(&loaded.program).starts_with("flowchart TD"));
    assert_eq!(loaded.program.digest, loaded.program.compute_digest());
}

#[rstest]
#[case::support("examples/support/support.agent.yaml", &[])]
#[case::refund_desk("examples/web/agents/refund-desk.agent.yaml", &["FallthroughAfterBranch"])]
fn repository_examples(#[case] file: &str, #[case] warnings: &[&str]) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join(file);
    let loaded = load_file(&path).unwrap_or_else(|e| panic!("{file}:\n{}", show(&e.diagnostics)));
    let got: Vec<&str> = loaded.warnings.iter().map(|d| d.code.as_str()).collect();
    assert_eq!(got, warnings, "{file}:\n{}", show(&loaded.warnings));
}
