"""The shared conformance suite (`conformance/` at the repository root) through the native
test runner (the facade's `agenz::testing`): one pytest case per test file and one per
invalid-agent fixture, discovered the way `agenz test` discovers them."""

from __future__ import annotations

from pathlib import Path

import pytest

from agenz import _native

ROOT = Path(__file__).resolve().parents[3] / "conformance"

_CASES = _native.discover_tests([str(ROOT)]) if ROOT.is_dir() else []
TEST_FILES = [Path(p) for kind, p in _CASES if kind == "test"]
INVALID_FIXTURES = [Path(p) for kind, p in _CASES if kind == "invalid"]


def _stem(p: Path) -> str:
    """`01-smallest-greets.test.yaml` -> `01-smallest-greets`; `parse-x.agent.yaml` ->
    `parse-x`; `unused-prompt-file-typo/agent.yaml` -> `unused-prompt-file-typo`."""
    if p.name == "agent.yaml":
        return p.parent.name
    return p.name.removesuffix(_native.TEST_SUFFIX).removesuffix(".agent.yaml")


def _run_one(path: Path) -> None:
    (report,) = _native.run_tests([str(path)], jobs=1)
    if report["outcome"] == "skipped":
        pytest.skip(f"skipped by the runner: {'; '.join(report['failures']) or 'live test'}")
    assert report["outcome"] == "passed", "\n".join(report["failures"])


def test_the_suite_was_discovered() -> None:
    assert ROOT.is_dir(), f"missing {ROOT}"
    assert _native.TEST_SUFFIX == ".test.yaml"
    assert len(TEST_FILES) > 100
    assert len(INVALID_FIXTURES) > 50
    assert all(p.name.endswith(_native.TEST_SUFFIX) for p in TEST_FILES)
    assert all("invalid" in (p.parent.name, p.parent.parent.name) for p in INVALID_FIXTURES)
    assert any(p.name == "agent.yaml" for p in INVALID_FIXTURES)  # a fixture with prompt files
    ids = [_stem(p) for p in TEST_FILES + INVALID_FIXTURES]
    assert len(set(ids)) == len(ids)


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
