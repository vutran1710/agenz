"""How facade errors map to Python exceptions: one case per `AgentError` /
`EngineError` kind, each checked for its class, the `AgentError` base and its
attributes."""

from __future__ import annotations

from collections.abc import Awaitable, Callable
from pathlib import Path
from typing import Any

import pytest

import agenz
from agenz import Defer

from .agents import MULTI, REFUND

UNKNOWN = "0190d8a4-0000-7000-8000-000000000000"


def _refund(write, checkpoints: Any = None, src: str = REFUND) -> agenz.Agent:
    return agenz.agent(
        write("refund", src),
        checkpoints=checkpoints,
        tools={"issue_refund": lambda order_id, amount: {"amount": amount, "refund_id": "r"}},
        hooks={"desk": lambda r: Defer()},
    )


async def _load(write, tmp_path: Path) -> None:
    agenz.agent(write("bad", "agenz: 1\nname: bad\nsteps:\n  a:\n    type: nope\n"))


async def _io(write, tmp_path: Path) -> None:
    agenz.agent(tmp_path / "missing.agenz.yaml")


async def _registration(write, tmp_path: Path) -> None:
    agenz.agent(write("multi", MULTI)).check()


async def _config(write, tmp_path: Path) -> None:
    agenz.agent(write("refund", REFUND), checkpoints="redis://nope")


async def _invalid_input(write, tmp_path: Path) -> None:
    await _refund(write).run(order_id=1, amount="x")


async def _invalid_answer(write, tmp_path: Path) -> None:
    a = _refund(write)
    r = await a.run(order_id="o", amount=1)
    await a.resume(r.run_id, {"review.on.ask": "Maybe"})


async def _unknown_run(write, tmp_path: Path) -> None:
    await _refund(write).resume(UNKNOWN, {"review.on.ask": "Approve"})


async def _not_paused(write, tmp_path: Path) -> None:
    a = _refund(write)
    r = await a.run(order_id="o", amount=1)
    await a.resume(r.run_id, {"review.on.ask": "Approve"})
    await a.resume(r.run_id, {"review.on.ask": "Approve"})


async def _incompatible(write, tmp_path: Path) -> None:
    uri = f"sqlite://{tmp_path / 'runs.db'}"
    r = await _refund(write, uri).run(order_id="o", amount=1)
    changed = _refund(write, uri, REFUND.replace("Refund {{", "Refund now {{"))
    await changed.resume(r.run_id, {"review.on.ask": "Approve"})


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
    ("invalid-input", _invalid_input, agenz.InvalidInputError, {}),
    ("invalid-answer", _invalid_answer, agenz.InvalidAnswerError, {"key": lambda v: v == "review.on.ask"}),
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
