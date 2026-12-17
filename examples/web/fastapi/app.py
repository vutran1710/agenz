"""FastAPI host for the refund-desk agent, run by several processes on one sqlite store.

Every process (each uvicorn worker, and each job child started by `POST /jobs`) builds
its own `Agent` on the same `sqlite:///<abs path>` store, from `AGENZ_RUNS_DB`. A run
started in one process can be read (`get`/`wait`) and resumed in any other; the store's
compare-and-set lets exactly one process resume a paused run.

    AGENZ_RUNS_DB=/tmp/agenz/runs.db uvicorn app:app --workers 3

Side-effect logs sit next to the database so a test can inspect them:
`lookups.log` (one JSON line per `lookup_order` call, with the pid that ran it) and
`refunds.log` (one JSON line per `issue_refund` call).
"""

from __future__ import annotations

import asyncio
import json
import multiprocessing
import os
import re
import uuid
from collections.abc import AsyncIterator, Mapping
from contextlib import asynccontextmanager
from pathlib import Path
from typing import Any

from fastapi import FastAPI, Request
from fastapi.responses import JSONResponse, StreamingResponse
from pydantic import BaseModel

import agenz
from agenz import CallContext, InvalidAnswerError, InvalidInputError, NotPausedError, RunNotFoundError

AGENT_FILE = Path(__file__).resolve().parent.parent / "agents" / "refund-desk.agenz.yaml"

ORDERS: dict[str, dict[str, Any]] = {
    "A-1": {"status": "paid", "amount": 40},
    "A-2": {"status": "shipped", "amount": 99},
    "A-3": {"status": "paid", "amount": 12.5},
    "A-4": {"status": "delivered", "amount": 250},
}


def db_path() -> Path:
    raw = os.environ.get("AGENZ_RUNS_DB")
    if not raw:
        raise RuntimeError("set AGENZ_RUNS_DB to the sqlite file every process shares")
    return Path(raw).resolve()


def _append(name: str, record: Mapping[str, Any]) -> None:
    """Append one JSON line next to the db. O_APPEND + one small write: whole lines,
    even with several processes appending at once."""
    line = (json.dumps(dict(record), sort_keys=True) + "\n").encode()
    fd = os.open(db_path().parent / name, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o644)
    try:
        os.write(fd, line)
    finally:
        os.close(fd)


_PROMPT = re.compile(
    r"Order (?P<id>\S+) is (?P<status>\w+) \((?P<amount>[\d.]+) USD\)\.\s*The customer writes: (?P<msg>.*)"
)


def build_agent() -> agenz.Agent:
    """Load the agent on the shared sqlite store and register the host callbacks."""
    # `sqlite://` + an absolute path = `sqlite:///abs/path/runs.db`.
    a = agenz.agent(AGENT_FILE, checkpoints=f"sqlite://{db_path()}")

    @a.tool("lookup_order")
    async def lookup_order(order_id: str, ctx: CallContext) -> dict[str, Any]:
        order = ORDERS.get(order_id)
        if order is None:
            raise LookupError(f"no order {order_id}")  # fails the `lookup` step
        _append("lookups.log", {"run_id": ctx.run_id, "order_id": order_id, "pid": os.getpid()})
        return dict(order)

    @a.tool("issue_refund")
    def issue_refund(order_id: str, amount: float, ctx: CallContext) -> dict[str, Any]:
        refund_id = f"R-{ctx.run_id[-12:]}"
        _append(
            "refunds.log",
            {"run_id": ctx.run_id, "order_id": order_id, "amount": amount, "refund_id": refund_id, "pid": os.getpid()},
        )
        return {"refund_id": refund_id}

    @a.llm("demo_model")
    async def demo_model(request: dict[str, Any]) -> dict[str, Any]:
        # Deterministic stand-in for a model: the reply is built from the prompt.
        prompt = " ".join(
            p.get("text", "") for m in request["messages"] if m["role"] == "user" for p in m["parts"]
        ).strip()
        m = _PROMPT.search(prompt)
        if m is None:
            reply = "Thanks for your message. We will get back to you shortly."
        else:
            reply = (
                f"Hello, thanks for writing about order {m['id']} ({m['status']}, {m['amount']} USD). "
                f'We read "{m["msg"].strip()}" and a teammate is reviewing a refund now.'
            )
        return {"text": reply, "usage": {"input_tokens": len(prompt.split()), "output_tokens": len(reply.split())}}

    a.check()  # fail at startup, not on the first request, if a callback is missing
    return a


# -- subprocess mode -----------------------------------------------------------------------


def _job_main(order_id: str, message: str, conn: Any) -> None:
    """Entry point of a job child (spawned, never forked: the parent's Tokio runtime is
    already running). Builds its own agent on the same store and runs to the pause."""
    asyncio.run(_job(order_id, message, conn))


async def _job(order_id: str, message: str, conn: Any) -> None:
    sent = False
    try:
        stream = build_agent().stream(order_id=order_id, message=message)
        async for _ev in stream:
            if not sent:  # the run id is known once the stream has started
                conn.send({"run_id": stream.run_id, "pid": os.getpid(), "ppid": os.getppid()})
                sent = True
    except BaseException as e:
        if not sent:
            conn.send({"error": f"{type(e).__name__}: {e}"})
        raise
    finally:
        conn.close()


# -- the app -------------------------------------------------------------------------------


@asynccontextmanager
async def lifespan(app: FastAPI) -> AsyncIterator[None]:
    app.state.agent = build_agent()  # once per worker process
    app.state.jobs = set()  # live job children and their reaper tasks
    yield
    for proc, _ in list(app.state.jobs):
        if proc.is_alive():
            proc.terminate()
    for proc, reaper in list(app.state.jobs):
        reaper.cancel()
        proc.join(5)


app = FastAPI(title="agenz refund-desk", lifespan=lifespan)


@app.middleware("http")
async def pid_header(request: Request, call_next: Any) -> Any:
    response = await call_next(request)
    response.headers["X-Worker-Pid"] = str(os.getpid())
    return response


def _agent(request: Request) -> agenz.Agent:
    return request.app.state.agent


def _error(code: int, error: str, detail: str, **extra: Any) -> JSONResponse:
    return JSONResponse({"pid": os.getpid(), "error": error, "detail": detail, **extra}, status_code=code)


def _ok(result: agenz.RunResult, **extra: Any) -> dict[str, Any]:
    return {"pid": os.getpid(), "result": result.to_dict(), **extra}


class RunIn(BaseModel):
    order_id: str
    message: str


class ResumeIn(BaseModel):
    answers: dict[str, Any]


@app.get("/health")
async def health(request: Request) -> dict[str, Any]:
    return {"ok": True, "pid": os.getpid(), "agent": _agent(request).name}


@app.post("/runs")
async def start_run(body: RunIn, request: Request) -> Any:
    try:
        r = await _agent(request).run(order_id=body.order_id, message=body.message)
    except InvalidInputError as e:
        return _error(400, "invalid_input", str(e))
    return _ok(r)


def _is_run_id(run_id: str) -> bool:
    try:
        uuid.UUID(run_id)
    except ValueError:
        return False
    return True


@app.post("/runs/{run_id}/resume")
async def resume_run(run_id: str, body: ResumeIn, request: Request) -> Any:
    if not _is_run_id(run_id):
        return _error(404, "run_not_found", f"not a run id: {run_id}")
    try:
        r = await _agent(request).resume(run_id, body.answers)
    except InvalidAnswerError as e:  # nothing was applied: the run stays paused
        return _error(400, "invalid_answer", str(e), key=e.key)
    except RunNotFoundError as e:
        return _error(404, "run_not_found", str(e))
    except NotPausedError as e:  # finished, running, or another process claimed it first
        return _error(409, "not_paused", str(e), status=e.status)
    return _ok(r)


@app.get("/runs/{run_id}")
async def get_run(run_id: str, request: Request, wait: float | None = None) -> Any:
    """`get` reads the latest stored result. With `?wait=<seconds>`, `wait` blocks until
    the run is terminal or the time is up, then returns the latest result (a paused run
    is not terminal: it comes back after the timeout, still `paused`)."""
    if not _is_run_id(run_id):
        return _error(404, "run_not_found", f"not a run id: {run_id}")
    a = _agent(request)
    if wait is None:
        r = await a.get(run_id)
    else:
        loop = asyncio.get_running_loop()
        until = loop.time() + max(wait, 0.0)
        while True:
            r = await a.wait(run_id, timeout=max(until - loop.time(), 0.0))
            # A run in flight in another process is unknown to the store until its first
            # checkpoint (after its first step): keep looking until the deadline.
            if r is not None or loop.time() >= until:
                break
            await asyncio.sleep(0.05)
    if r is None:
        return _error(404, "run_not_found", f"unknown run {run_id}")
    return _ok(r)


@app.post("/runs/stream")
async def stream_run(body: RunIn, request: Request) -> Any:
    """Server-sent events: one `event: <type>` per run event; the last is `run_ended`."""
    stream = _agent(request).stream(order_id=body.order_id, message=body.message)
    try:
        first = await stream.__anext__()  # errors that prevent the start surface here
    except InvalidInputError as e:
        return _error(400, "invalid_input", str(e))

    def sse(ev: dict[str, Any]) -> str:
        return f"event: {ev['type']}\ndata: {json.dumps(ev)}\n\n"

    async def events() -> AsyncIterator[str]:
        try:
            yield sse(first)
            async for ev in stream:
                yield sse(ev)
        finally:
            await stream.aclose()  # the client left early: cancel the run

    return StreamingResponse(events(), media_type="text/event-stream", headers={"Cache-Control": "no-cache"})


@app.post("/jobs")
async def start_job(body: RunIn, request: Request) -> Any:
    """Subprocess mode: run the agent in a new OS process, not in this worker. Returns
    as soon as the child reports the run id; collect with `GET /runs/{id}?wait=...`."""
    ctx = multiprocessing.get_context("spawn")
    recv, send = ctx.Pipe(duplex=False)
    proc = ctx.Process(target=_job_main, args=(body.order_id, body.message, send), daemon=True)
    proc.start()
    send.close()  # the child holds the only write end: EOF if it dies before sending
    try:
        if not await asyncio.to_thread(recv.poll, 60):
            proc.kill()
            return _error(504, "job_timeout", "the job did not report a run id within 60 s")
        msg = await asyncio.to_thread(recv.recv)
    except EOFError:
        msg = {"error": f"the job exited with code {proc.exitcode} before reporting a run id"}
    finally:
        recv.close()
    jobs: set[Any] = request.app.state.jobs
    entry = (proc, asyncio.create_task(asyncio.to_thread(proc.join)))
    jobs.add(entry)
    entry[1].add_done_callback(lambda _t: jobs.discard(entry))
    if "error" in msg:
        return _error(400 if "InvalidInput" in msg["error"] else 500, "job_failed", msg["error"])
    return {"pid": os.getpid(), "run_id": msg["run_id"], "job_pid": msg["pid"], "job_ppid": msg["ppid"]}
