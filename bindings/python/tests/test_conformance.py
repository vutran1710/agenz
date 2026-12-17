"""The shared conformance suite (`conformance/` at the repository root) through the native
test runner: one pytest case per test file and one per invalid-agent fixture, discovered
the way `agenz test` discovers them."""

from __future__ import annotations

from pathlib import Path

import pytest

from agenz import _native

ROOT = Path(__file__).resolve().parents[3] / "conformance"

_CASES = _native.discover_tests([str(ROOT)]) if ROOT.is_dir() else []
TEST_FILES = [Path(p) for kind, p in _CASES if kind == "test"]
INVALID_FIXTURES = [Path(p) for kind, p in _CASES if kind == "invalid"]


def _stem(p: Path) -> str:
    """`01-minimal-greets.agenz-test.yaml` -> `01-minimal-greets`."""
    return p.name.removesuffix(".yaml").removesuffix(".agenz-test").removesuffix(".agenz")


def _run_one(path: Path) -> None:
    (report,) = _native.run_tests([str(path)], jobs=1)
    if report["outcome"] == "skipped":
        pytest.skip(f"skipped by the runner: {'; '.join(report['failures']) or 'live test'}")
    assert report["outcome"] == "passed", "\n".join(report["failures"])


def test_the_suite_was_discovered() -> None:
    assert ROOT.is_dir(), f"missing {ROOT}"
    assert len(TEST_FILES) > 50
    assert len(INVALID_FIXTURES) > 20
    assert all(p.parent.name == "invalid" for p in INVALID_FIXTURES)


@pytest.mark.parametrize("path", TEST_FILES, ids=[_stem(p) for p in TEST_FILES])
def test_conformance(path: Path) -> None:
    _run_one(path)


@pytest.mark.parametrize("path", INVALID_FIXTURES, ids=[_stem(p) for p in INVALID_FIXTURES])
def test_invalid_fixture(path: Path) -> None:
    _run_one(path)


def test_run_tests_runs_a_directory_concurrently() -> None:
    reports = _native.run_tests([str(ROOT / "tests")], jobs=8)
    assert len(reports) == len(TEST_FILES)
    assert {"name", "file", "outcome", "failures", "duration_ms"} <= set(reports[0])
    assert [r for r in reports if r["outcome"] == "failed"] == []


def test_run_tests_missing_path(tmp_path: Path) -> None:
    with pytest.raises(ValueError, match="does not exist"):
        _native.run_tests([str(tmp_path / "nope")])
