"""Smoke-test an installed `agenz` package (a built wheel, or the sdist built from
source) outside the repo's test suite. The release workflow runs it on every platform,
from a directory where only the installed package is importable.

    python scripts/release/smoke_python.py path/to/refund-desk.agent.yaml

Two agent instances on one sqlite store stand in for two processes: one runs to the
approval ask, the other resumes; a duplicate resume is refused; the refund runs once.
"""

from __future__ import annotations

import asyncio
import sys
import tempfile
from pathlib import Path

import agenz


def build(agent_file: Path, db: Path, refunds: list[str]) -> agenz.Agent:
    a = agenz.agent(agent_file, checkpoints=f"sqlite://{db}")

    @a.tool("lookup_order")
    def lookup_order(order_id: str) -> dict:
        return {"status": "paid", "amount": 40}

    @a.tool("issue_refund")
    def issue_refund(order_id: str, amount: float, ctx: agenz.CallContext) -> dict:
        refunds.append(ctx.run_id)
        return {"refund_id": "R-1"}

    @a.llm("demo_model")
    async def demo_model(request: dict) -> dict:
        return {"text": "We are on it."}

    a.check()
    return a


async def main(agent_file: Path) -> None:
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as tmp:
        db = Path(tmp) / "runs.db"
        refunds: list[str] = []
        first, second = build(agent_file, db, refunds), build(agent_file, db, refunds)

        paused = await first.run("I was charged twice", context={"order_id": "A-1"})
        assert paused.status == "paused", paused
        key = paused.pending[0].key
        assert key == "decide", key

        done = await second.resume(paused.run_id, {key: "approve"})
        assert done.status == "completed", done
        assert done.output == {"reply": "We are on it.", "refunded": True}, done.output
        assert refunds == [paused.run_id], refunds

        try:
            await first.resume(paused.run_id, {key: "approve"})
        except agenz.NotPausedError:
            pass
        else:
            raise AssertionError("a second resume of a finished run must fail")
        assert (await first.get(paused.run_id)).status == "completed"

        events = [e["type"] async for e in second.stream("hi", context={"order_id": "A-2"})]
        assert events[0] == "run_started" and events[-1] == "run_ended", events

    print(f"agenz {getattr(agenz, '__version__', '?')} ok on {sys.platform}")


if __name__ == "__main__":
    asyncio.run(main(Path(sys.argv[1]).resolve()))
