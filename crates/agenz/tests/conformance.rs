//! The conformance suite and the examples, one test per file: every `*.test.yaml`
//! runs through the test runner, and every fixture in `conformance/invalid/` (a
//! `*.agent.yaml` file, or a folder's `agent.yaml`) must fail to load with the
//! diagnostics its `# expect:` lines name. Adding a file adds a test (rerun
//! `cargo test` to pick it up).

use std::path::PathBuf;

use agenz::testing::{Outcome, TestReport, run_invalid, run_test_file};
use rstest::rstest;

fn check(r: TestReport) {
    match r.outcome {
        Outcome::Passed => {}
        Outcome::Skipped => eprintln!("skipped {}: {}", r.file, r.failures.join("; ")),
        Outcome::Failed => panic!("{} failed:\n  {}", r.file, r.failures.join("\n  ").replace('\n', "\n  ")),
    }
}

#[rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn conformance(
    #[base_dir = "../../conformance/tests"]
    #[files("*.test.yaml")]
    path: PathBuf,
) {
    check(run_test_file(&path).await);
}

#[rstest]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn example(
    #[base_dir = "../../examples"]
    #[files("*/tests/*.test.yaml")]
    path: PathBuf,
) {
    check(run_test_file(&path).await);
}

#[rstest]
fn invalid_fixture(
    #[base_dir = "../../conformance/invalid"]
    #[files("*.agent.yaml")]
    #[files("*/agent.yaml")]
    path: PathBuf,
) {
    check(run_invalid(&path));
}
