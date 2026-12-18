"""`RunStream`: async iteration over a run's events."""

from __future__ import annotations

import asyncio
from collections.abc import Callable
from types import TracebackType
from typing import Any

from . import _native
from ._types import RunResult

__all__ = ["RunStream"]


class RunStream:
    """The events of one run, as dicts (`type`, `seq`, `run_id`, `v`, ...).

    The run starts on the first iteration (inside the running event loop); errors that
    prevent it from starting (registration, a bad answer to `stream_resume`) are raised
    there. The last event is `run_ended`, whose result is also kept in `result`.

    Cancelling the task that iterates cancels the run, as does `aclose()`/`cancel()` or
    leaving `async with` before the end. Merely dropping the stream does not.
    """

    def __init__(self, start: Callable[[], _native.EventStream]) -> None:
        self._start = start
        self._native: _native.EventStream | None = None
        self.result: RunResult | None = None
        """The run's result, once `run_ended` was seen."""
        self._done = False

    @property
    def run_id(self) -> str | None:
        """The run id, once the stream has started."""
        return self._native.run_id if self._native is not None else None

    def __aiter__(self) -> RunStream:
        return self

    async def __anext__(self) -> dict[str, Any]:
        if self._done:
            raise StopAsyncIteration
        if self._native is None:
            try:
                self._native = self._start()
            except BaseException:
                self._done = True
                raise
        try:
            ev = await self._native.next()
        except asyncio.CancelledError:
            self._native.cancel()
            raise
        except BaseException:
            self._done = True
            raise
        if ev is None:
            self._done = True
            raise StopAsyncIteration
        if ev.get("type") == "run_ended":
            self.result = RunResult._from_dict(ev["result"])
        return ev

    def cancel(self) -> None:
        """Cancel the run (if it started and has not ended)."""
        if self._native is not None and self.result is None:
            self._native.cancel()

    async def aclose(self) -> None:
        """Stop iterating; cancels the run if it has not ended."""
        self.cancel()
        self._done = True

    async def collect(self) -> list[dict[str, Any]]:
        """Read every remaining event."""
        return [ev async for ev in self]

    async def __aenter__(self) -> RunStream:
        return self

    async def __aexit__(
        self, exc_type: type[BaseException] | None, exc: BaseException | None, tb: TracebackType | None
    ) -> None:
        await self.aclose()

    def __repr__(self) -> str:
        return f"RunStream(run_id={self.run_id!r}, done={self._done})"
