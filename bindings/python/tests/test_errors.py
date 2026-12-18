"""How facade errors map to Python exceptions: one case per `AgentError` /
`EngineError` kind, each checked for its class, the `AgentError` base and its
attributes."""

from __future__ import annotations

from collections.abc import Awaitable, Callable
from pathlib import Path
from typing import Any

import pytest

import agenz

from .agents import MULTI, REFUND

UNKNOWN = "0190d8a4-0000-7000-8000-000000000000"


def _refund(write, checkpoints: Any = None, src: str = REFUND) -> agenz.Agent:
    return agenz.agent(
        write("refund", src),
        checkpoints=checkpoints,
        tools={"issue_refund": lambda order, amount: {"amount": amount, "refund_id": "r"}},
    )


async def _load(write, tmp_path: Path) -> None:
    agenz.agent(write("bad", "name: bad\nsteps:\n  a:\n    tool: nope\n"))


async def _io(write, tmp_path: Path) -> None:
    agenz.agent(tmp_path / "missing.agent.yaml")


async def _registration(write, tmp_path: Path) -> None:
    agenz.agent(write("multi", MULTI)).check()


async def _config(write, tmp_path: Path) -> None:
    agenz.agent(write("refund", REFUND), checkpoints="redis://nope")


CONTEXT = {"order": "o", "amount": 1}


async def _invalid_answer(write, tmp_path: Path) -> None:
    a = _refund(write)
    r = await a.run("refund", context=CONTEXT)
    await a.resume(r.run_id, {"review": "maybe"})


async def _unknown_run(write, tmp_path: Path) -> None:
    await _refund(write).resume(UNKNOWN, {"review": "approve"})


async def _not_paused(write, tmp_path: Path) -> None:
    a = _refund(write)
    r = await a.run("refund", context=CONTEXT)
    await a.resume(r.run_id, {"review": "approve"})
    await a.resume(r.run_id, {"review": "approve"})


async def _incompatible(write, tmp_path: Path) -> None:
    uri = f"sqlite://{tmp_path / 'runs.db'}"
    r = await _refund(write, uri).run("refund", context=CONTEXT)
    changed = _refund(write, uri, REFUND.replace("Refund {{", "Refund now {{"))
    await changed.resume(r.run_id, {"review": "approve"})


class _BrokenStore:
    def load(self, run_id: str) -> Any:
        raise OSError("disk on fire")

    def save(self, checkpoint: dict, expected: int | None) -> bool:
        raise OSError("disk on fire")


async def _store(write, tmp_path: Path) -> None:
    await _refund(write, _BrokenStore()).get(UNKNOWN)


CASES: list[tuple[str, Callable[..., Awaitable[None]], type[Exception], dict[str, Any]]] = [
    ("load", _load, agenz.LoadError, {"diagnostics": lambda v: v and v[0]["code"]}),
    ("io", _io, agenz.LoadError, {"diagnostics": lambda v: v == []}),
    ("registration", _registration, agenz.RegistrationError, {"missing_tools": lambda v: v == ["t1"]}),
    ("config", _config, agenz.ConfigError, {}),
    ("invalid-answer", _invalid_answer, agenz.InvalidAnswerError, {"key": lambda v: v == "review"}),
    ("unknown-run", _unknown_run, agenz.RunNotFoundError, {"run_id": lambda v: v == UNKNOWN}),
    ("not-paused", _not_paused, agenz.NotPausedError, {"status": lambda v: v == "completed"}),
    ("incompatible-checkpoint", _incompatible, agenz.IncompatibleCheckpointError, {}),
    ("store", _store, agenz.CheckpointStoreError, {}),
]


@pytest.mark.parametrize(("scenario", "exc", "attrs"), [c[1:] for c in CASES], ids=[c[0] for c in CASES])
async def test_error_mapping(write, tmp_path: Path, scenario, exc: type[Exception], attrs: dict) -> None:
    with pytest.raises(exc) as ei:
        await scenario(write, tmp_path)
    e = ei.value
    assert type(e) is exc
    assert isinstance(e, agenz.AgentError)
    assert str(e)
    for name, check in attrs.items():
        assert check(getattr(e, name)), (name, getattr(e, name))


@pytest.mark.parametrize(
    "exc",
    [c[2] for c in CASES if c[0] != "io"],
    ids=[c[2].__name__ for c in CASES if c[0] != "io"],
)
def test_exceptions_are_exported_from_the_package(exc: type[Exception]) -> None:
    assert getattr(agenz, exc.__name__) is exc
    assert exc.__module__ == "agenz"
    assert issubclass(exc, agenz.AgentError)


@pytest.mark.parametrize("bad", ["not-a-run-id", ""], ids=["garbage", "empty"])
async def test_malformed_run_ids_are_value_errors(write, bad: str) -> None:
    a = _refund(write)
    with pytest.raises(ValueError):
        await a.get(bad)


def test_invalid_input_error_is_gone() -> None:
    """A run takes text and a context map: there are no declared inputs to violate."""
    assert not hasattr(agenz, "InvalidInputError")


@pytest.mark.parametrize(
    ("args", "kwargs"),
    [((42,), {}), ((["a"],), {}), (("ok",), {"context": ["not", "a", "map"]}), (("ok",), {"context": "text"})],
    ids=["number-input", "list-input", "list-context", "text-context"],
)
async def test_run_arguments_are_type_checked(write, args: tuple, kwargs: dict) -> None:
    a = _refund(write)
    with pytest.raises(TypeError):
        await a.run(*args, **kwargs)
    with pytest.raises(TypeError):
        a.stream(*args, **kwargs)
