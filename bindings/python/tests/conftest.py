from __future__ import annotations

import asyncio
import functools
import textwrap
from collections.abc import Callable
from pathlib import Path
from typing import Any

import pytest

MODES = ["sync", "async"]


def variant(mode: str, fn: Callable[..., Any]) -> Callable[..., Any]:
    """`fn` itself (`sync`) or an `async def` doing the same (`async`), with `fn`'s
    signature, so one test body covers both kinds of callback."""
    if mode == "sync":
        return fn

    @functools.wraps(fn)
    async def wrapper(*args: Any, **kwargs: Any) -> Any:
        await asyncio.sleep(0)
        return fn(*args, **kwargs)

    return wrapper


@pytest.fixture(params=MODES)
def mode(request: pytest.FixtureRequest) -> str:
    """Run the test once with sync callbacks and once with async ones."""
    return request.param


@pytest.fixture
def write(tmp_path: Path) -> Callable[[str, str], str]:
    """Write an agent file; return its path."""

    def _write(name: str, src: str) -> str:
        p = tmp_path / f"{name}.agent.yaml"
        p.write_text(textwrap.dedent(src).lstrip())
        return str(p)

    return _write
