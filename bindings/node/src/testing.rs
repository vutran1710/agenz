//! `runTests`: the conformance runner (`agenz test`) for the TypeScript binding.

use std::path::PathBuf;

use agenz::testing::{discover, run_all};
use napi_derive::napi;
use serde_json::Map;

use crate::errors::{raise, to_json};

/// Discover test files and invalid fixtures under `paths` and run them, at most `jobs`
/// at a time (default: the number of CPUs). Resolves with the reports (JSON), in
/// discovery order.
#[napi]
pub async fn run_tests(paths: Vec<String>, jobs: Option<u32>) -> napi::Result<String> {
    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    let cases = discover(&paths).map_err(|m| raise("Config", m, Map::new()))?;
    let jobs = match jobs {
        Some(j) if j > 0 => j as usize,
        _ => std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4),
    };
    let reports = run_all(cases, jobs).await;
    to_json(&reports)
}
