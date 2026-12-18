//! `agenz._native`: the Python binding of Agenz (PyO3).
//!
//! The `agenz` Python package wraps this module; see `python/agenz/_native.pyi` for
//! the exact surface and `README.md` for the threading model.

use std::path::PathBuf;

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use tokio::runtime::Runtime;

mod agent;
mod channel;
mod context;
mod errors;
mod host;
mod invoke;
mod store;
mod stream;

/// The Tokio runtime the binding owns (one multi-threaded runtime per process).
pub(crate) fn runtime() -> &'static Runtime {
    pyo3_async_runtimes::tokio::get_runtime()
}

/// Returned by a person handler or channel plugin to pause the run; the answer arrives
/// through `resume`.
#[pyclass(frozen, module = "agenz", name = "Defer")]
pub(crate) struct Defer;

#[pymethods]
impl Defer {
    #[new]
    fn new() -> Self {
        Defer
    }

    fn __repr__(&self) -> &'static str {
        "Defer()"
    }

    fn __eq__(&self, other: &Bound<'_, PyAny>) -> bool {
        other.is_instance_of::<Defer>()
    }

    fn __hash__(&self) -> u64 {
        0x0064_6566_6572
    }
}

/// Run Agenz test files (`*.test.yaml`) and invalid-agent fixtures (agent files that
/// start with `# expect:` lines) found under `paths`, at most `jobs` at a time. Returns one report dict per case:
/// `{name, file, outcome: "passed"|"failed"|"skipped", failures: [str], duration_ms}`.
#[pyfunction]
#[pyo3(signature = (paths, jobs = 8))]
fn run_tests<'py>(py: Python<'py>, paths: Vec<PathBuf>, jobs: usize) -> PyResult<Bound<'py, PyAny>> {
    let reports = py
        .detach(|| {
            let cases = agenz::testing::discover(&paths)?;
            Ok::<_, String>(runtime().block_on(agenz::testing::run_all(cases, jobs)))
        })
        .map_err(PyValueError::new_err)?;
    Ok(pythonize::pythonize(py, &reports)?)
}

/// The cases `run_tests` would run under `paths`, without running them:
/// `[(kind, path)]` with kind `"test"` (a test file) or `"invalid"` (an agent file with
/// `# expect:` lines that must fail to load).
#[pyfunction]
fn discover_tests(paths: Vec<PathBuf>) -> PyResult<Vec<(String, String)>> {
    let cases = agenz::testing::discover(&paths).map_err(PyValueError::new_err)?;
    Ok(cases
        .iter()
        .map(|c| {
            let kind = match c {
                agenz::testing::TestCase::Run(_) => "test",
                agenz::testing::TestCase::Invalid(_) => "invalid",
            };
            (kind.to_string(), c.path().display().to_string())
        })
        .collect())
}

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.enable_all().thread_name("agenz-worker");
    pyo3_async_runtimes::tokio::init(builder);

    m.add_class::<agent::NativeAgent>()?;
    m.add_class::<stream::EventStream>()?;
    m.add_class::<Defer>()?;
    m.add_class::<context::CallContext>()?;
    m.add_function(wrap_pyfunction!(context::current_call, m)?)?;
    m.add_function(wrap_pyfunction!(run_tests, m)?)?;
    m.add_function(wrap_pyfunction!(discover_tests, m)?)?;
    errors::add_to_module(m)?;
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add("TEST_SUFFIX", agenz::testing::TEST_SUFFIX)?;
    Ok(())
}
