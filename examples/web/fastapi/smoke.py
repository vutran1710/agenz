"""Smoke test: the refund-desk agent behind `uvicorn app:app --workers 3`, one sqlite store.

Proves the deployment modes the spec promises for the `sqlite` store: many processes on
one machine share checkpoints, a run paused in one process resumes in another, `get` and
`wait` read the store from any process, and `save` is compare-and-set so two workers
cannot resume the same run. Also runs an agent in a separate OS process (`POST /jobs`).

    python smoke.py            # exits non-zero on any failure

Starts uvicorn itself (a free port, a temp dir for the db), prints one PASS/FAIL line per
check, then stops uvicorn with SIGTERM and checks no process is left behind.
"""

from __future__ import annotations

import asyncio
import json
import os
import shutil
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import traceback
import uuid
from collections import Counter
from collections.abc import Awaitable, Callable
from pathlib import Path
from typing import Any

import httpx

HERE = Path(__file__).resolve().parent
WORKERS = 3
ASK = "decide.on.ask"
APPROVE = {ASK: "Approve"}


class CheckFailed(Exception):
    pass


def expect(cond: Any, msg: str) -> None:
    if not cond:
        raise CheckFailed(msg)


def free_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def children(pid: int) -> list[int]:
    out = subprocess.run(["pgrep", "-P", str(pid)], capture_output=True, text=True).stdout
    return [int(x) for x in out.split()]


def descendants(pid: int) -> list[int]:
    kids = children(pid)
    return kids + [d for k in kids for d in descendants(k)]


def alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    # A zombie still answers kill(0); it is gone once its parent reaps it.
    st = subprocess.run(["ps", "-o", "stat=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    return bool(st) and not st.startswith("Z")


class Smoke:
    def __init__(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="agenz-fastapi-"))
        self.db = self.tmp / "runs.db"
        self.port = free_port()
        self.base = f"http://127.0.0.1:{self.port}"
        self.log_path = self.tmp / "uvicorn.log"
        self.server: subprocess.Popen[bytes] | None = None
        # No keep-alive: every request opens a new connection, so the kernel picks a
        # worker for each one.
        self.http = httpx.AsyncClient(
            base_url=self.base,
            timeout=30,
            limits=httpx.Limits(max_keepalive_connections=0, max_connections=64),
        )
        self.results: list[bool] = []
        self.worker_pids: set[int] = set()  # pids seen serving HTTP
        self.job_pids: set[int] = set()

    # -- plumbing ----------------------------------------------------------------------------

    def start_server(self) -> None:
        env = {**os.environ, "AGENZ_RUNS_DB": str(self.db), "PYTHONUNBUFFERED": "1"}
        cmd = [
            sys.executable, "-m", "uvicorn", "app:app",
            "--app-dir", str(HERE), "--host", "127.0.0.1", "--port", str(self.port),
            "--workers", str(WORKERS), "--log-level", "warning", "--timeout-keep-alive", "60",
        ]  # fmt: skip
        self.log = open(self.log_path, "wb")  # noqa: SIM115
        # Own process group: the fallback cleanup can signal uvicorn, its workers and jobs at once.
        self.server = subprocess.Popen(
            cmd, cwd=HERE, env=env, stdout=self.log, stderr=subprocess.STDOUT, start_new_session=True
        )

    async def wait_healthy(self, timeout: float = 60) -> None:
        until = time.monotonic() + timeout
        while time.monotonic() < until:
            assert self.server is not None
            if self.server.poll() is not None:
                raise CheckFailed(f"uvicorn exited with {self.server.returncode}")
            try:
                if (await self.http.get("/health")).status_code == 200:
                    return
            except httpx.TransportError:
                pass
            await asyncio.sleep(0.2)
        raise CheckFailed(f"/health not ready after {timeout:.0f}s")

    async def call(
        self, method: str, path: str, client: httpx.AsyncClient | None = None, **kw: Any
    ) -> tuple[int, dict[str, Any]]:
        r = await (client or self.http).request(method, path, **kw)
        try:
            body = r.json()
        except ValueError as e:
            raise CheckFailed(f"{method} {path} -> {r.status_code}, not JSON: {r.text[:200]!r}") from e
        if isinstance(body.get("pid"), int):
            self.worker_pids.add(body["pid"])
        return r.status_code, body

    async def pinned(self, per_worker: int) -> dict[int, list[httpx.AsyncClient]]:
        """Clients with one keep-alive connection each, grouped by the worker that
        accepted it: a connection stays with its worker, so requests sent on a client
        are served by that worker. Covers every worker that could be reached (2+)."""
        by_pid: dict[int, list[httpx.AsyncClient]] = {}
        for _ in range(20):
            fresh = [
                httpx.AsyncClient(
                    base_url=self.base,
                    timeout=30,
                    limits=httpx.Limits(max_connections=1, max_keepalive_connections=1, keepalive_expiry=60),
                )
                for _ in range(12)
            ]
            got = await asyncio.gather(*(self.call("GET", "/health", client=c) for c in fresh))
            for c, (_, body) in zip(fresh, got, strict=True):
                group = by_pid.setdefault(body["pid"], [])
                if len(group) < per_worker:
                    group.append(c)
                else:
                    await c.aclose()
            if len(by_pid) >= WORKERS and all(len(g) >= per_worker for g in by_pid.values()):
                break
        if len(by_pid) < 2:
            await self.unpin(by_pid)
            raise CheckFailed(f"could not open connections to 2 workers (got {sorted(by_pid)})")
        return by_pid

    @staticmethod
    async def unpin(by_pid: dict[int, list[httpx.AsyncClient]]) -> None:
        for group in by_pid.values():
            for c in group:
                await c.aclose()

    async def start(
        self, order_id: str, message: str = "Please refund my order", client: httpx.AsyncClient | None = None
    ) -> dict[str, Any]:
        code, body = await self.call("POST", "/runs", client, json={"order_id": order_id, "message": message})
        expect(code == 200, f"POST /runs -> {code} {body}")
        res = body["result"]
        expect(res["status"] == "paused", f"run {res['run_id']} is {res['status']}, expected paused: {res}")
        expect([p["key"] for p in res.get("pending", [])] == [ASK], f"pending asks: {res.get('pending')}")
        return body

    async def resume(
        self, run_id: str, answers: dict[str, Any], client: httpx.AsyncClient | None = None
    ) -> tuple[int, dict[str, Any]]:
        return await self.call("POST", f"/runs/{run_id}/resume", client, json={"answers": answers})

    def log_lines(self, name: str) -> list[dict[str, Any]]:
        p = self.tmp / name
        if not p.exists():
            return []
        return [json.loads(line) for line in p.read_text().splitlines() if line.strip()]

    def refunds_for(self, run_id: str) -> list[dict[str, Any]]:
        return [r for r in self.log_lines("refunds.log") if r["run_id"] == run_id]

    async def check(self, name: str, fn: Callable[[], Awaitable[str]]) -> None:
        try:
            detail = await fn()
        except Exception as e:
            self.results.append(False)
            print(f"FAIL {name}: {e if isinstance(e, CheckFailed) else repr(e)}", flush=True)
            if not isinstance(e, CheckFailed):
                traceback.print_exc()
        else:
            self.results.append(True)
            print(f"PASS {name}: {detail}", flush=True)

    # -- checks ------------------------------------------------------------------------------

    async def a_workers(self) -> str:
        seen: set[int] = set()
        for _ in range(20):  # bursts of concurrent requests, each on a new connection
            got = await asyncio.gather(*(self.call("GET", "/health") for _ in range(12)))
            seen |= {b["pid"] for code, b in got if code == 200}
            if len(seen) >= WORKERS:
                break
            await asyncio.sleep(0.1)
        expect(len(seen) >= 2, f"only {len(seen)} worker pid(s) answered /health: {sorted(seen)}")
        return f"{len(seen)} distinct worker pids answered /health {sorted(seen)}"

    async def b_cross_worker_resume(self) -> str:
        # Run i starts on worker k, is read (`get`) by worker k+1 and resumed by worker
        # k+1 (or k+2 with 3 workers), each over a connection pinned to that worker.
        pins = await self.pinned(per_worker=1)
        try:
            ws = [group[0] for _, group in sorted(pins.items())]
            n, orders = 9, ["A-1", "A-3", "A-4"]
            on = lambda i, hop: ws[(i + hop) % len(ws)]  # noqa: E731
            starts = await asyncio.gather(*(self.start(orders[i % 3], f"message {i}", on(i, 0)) for i in range(n)))
            ids = [s["result"]["run_id"] for s in starts]
            got = await asyncio.gather(*(self.call("GET", f"/runs/{r}", on(i, 1)) for i, r in enumerate(ids)))
            for code, body in got:
                expect(code == 200 and body["result"]["status"] == "paused", f"GET paused run -> {code} {body}")
            resumed = await asyncio.gather(*(self.resume(r, APPROVE, on(i, len(ws) - 1)) for i, r in enumerate(ids)))
        finally:
            await self.unpin(pins)
        crossed = 0
        for s, (code, body) in zip(starts, resumed, strict=True):
            run_id = s["result"]["run_id"]
            expect(code == 200, f"resume {run_id} -> {code} {body}")
            res = body["result"]
            expect(res["status"] == "completed", f"resumed run {run_id} is {res['status']}: {res}")
            expect(res["output"]["refunded"] is True, f"run {run_id} not refunded: {res['output']}")
            expect("Hello, thanks for writing about order" in res["output"]["reply"], f"reply: {res['output']}")
            expect(len(self.refunds_for(run_id)) == 1, f"run {run_id} refunds: {self.refunds_for(run_id)}")
            crossed += s["pid"] != body["pid"]
        for code, body in await asyncio.gather(*(self.call("GET", f"/runs/{r}") for r in ids)):
            expect(code == 200 and body["result"]["status"] == "completed", f"GET completed run -> {code} {body}")
        expect(crossed > 0, f"none of {n} runs was resumed by a different worker than the one that started it")
        return (
            f"{n}/{n} runs completed and refunded once across workers {sorted(pins)}; "
            f"{crossed}/{n} resumed by a different worker pid than started them"
        )

    async def c_reject(self) -> str:
        s = await self.start("A-2", "Refund please")
        run_id = s["result"]["run_id"]
        code, body = await self.resume(run_id, {ASK: {"Reject": {"reason": "already shipped"}}})
        expect(code == 200, f"resume -> {code} {body}")
        res = body["result"]
        expect(res["status"] == "completed", f"status {res['status']}: {res}")
        want = {"reply": "Sorry, no refund: already shipped", "refunded": False}
        expect(res["output"] == want, f"output {res['output']} != {want}")
        expect(res["meta"]["visits"].get("refund", 0) == 0, f"visited refund: {res['meta']['visits']}")
        expect(not self.refunds_for(run_id), f"refund issued for a rejected run: {self.refunds_for(run_id)}")
        return f"completed with {res['output']}"

    async def race(self, hold_write_lock: float) -> tuple[list[tuple[int, dict[str, Any]]], str]:
        """Concurrent resumes of one paused run: two per worker, each worker reached over
        its own pinned connections, so the race spans processes."""
        pins = await self.pinned(per_worker=2)
        lock = None
        try:
            s = await self.start("A-1", "Race me")
            run_id = s["result"]["run_id"]
            if hold_write_lock:
                # Hold sqlite's write lock so every resume reads the same paused version and
                # they all reach the compare-and-set together (WAL: reads do not block).
                lock = sqlite3.connect(self.db, timeout=30, isolation_level=None)
                lock.execute("BEGIN IMMEDIATE")
            racers = [c for group in pins.values() for c in group]
            tasks = [asyncio.create_task(self.resume(run_id, APPROVE, c)) for c in racers]
            if lock is not None:
                await asyncio.sleep(hold_write_lock)
                lock.execute("ROLLBACK")
            got = await asyncio.gather(*tasks)
        finally:
            if lock is not None:
                lock.close()
            await self.unpin(pins)
        return got, run_id

    def judge_race(self, got: list[tuple[int, dict[str, Any]]], run_id: str) -> str:
        codes = Counter(code for code, _ in got)
        wins = [b for code, b in got if code == 200]
        expect(len(wins) == 1, f"{len(wins)} resumes succeeded (codes {dict(codes)}): {got}")
        expect(codes[409] == len(got) - 1, f"losers did not all get 409: {dict(codes)} {got}")
        expect(all(b["error"] == "not_paused" for code, b in got if code == 409), f"409 bodies: {got}")
        res = wins[0]["result"]
        expect(res["status"] == "completed" and res["output"]["refunded"] is True, f"winner: {res}")
        refunds = self.refunds_for(run_id)
        expect(len(refunds) == 1, f"refund side effect recorded {len(refunds)} times: {refunds}")
        statuses = Counter(b.get("status") for code, b in got if code == 409)
        pids = {b["pid"] for _, b in got}
        return f"1x200 + {codes[409]}x409 {dict(statuses)} across {len(pids)} worker pid(s), 1 refund"

    async def d_resume_race(self) -> str:
        # Plain concurrent resumes; then the same with sqlite's write lock held for a
        # second, so the first resume in each worker reads the same paused version and
        # the workers meet at the compare-and-set claim.
        out = []
        for label, hold in (("plain", 0.0), ("all at the CAS", 1.0)):
            got, run_id = await self.race(hold_write_lock=hold)
            pids = {b["pid"] for _, b in got}
            expect(len(pids) >= 2, f"{label}: the resumes reached only worker(s) {sorted(pids)}")
            out.append(f"{label}: {self.judge_race(got, run_id)}")
        return "; ".join(out)

    async def e_subprocess_job(self) -> str:
        assert self.server is not None
        uvicorn_pids = {self.server.pid, *children(self.server.pid)}
        code, job = await self.call("POST", "/jobs", json={"order_id": "A-3", "message": "Run me elsewhere"})
        expect(code == 200, f"POST /jobs -> {code} {job}")
        run_id, job_pid = job["run_id"], job["job_pid"]
        self.job_pids.add(job_pid)
        # The web workers read it from sqlite. `get` answers 404 until the child's first
        # checkpoint, then `running`, then `paused`: poll it (paused is not terminal, so
        # `wait` would only return it at its timeout).
        res: dict[str, Any] = {}
        until = time.monotonic() + 30
        while time.monotonic() < until:
            code, body = await self.call("GET", f"/runs/{run_id}")
            expect(code in (200, 404), f"GET /runs/{run_id} -> {code} {body}")
            if code == 200:
                res = body["result"]
                if res["status"] != "running":
                    break
            await asyncio.sleep(0.05)
        expect(res.get("status") == "paused", f"job run is {res.get('status')}: {res}")
        expect(job_pid != job["pid"], f"job ran in the web worker itself (pid {job_pid})")
        expect(job_pid not in uvicorn_pids, f"job pid {job_pid} is a uvicorn process {sorted(uvicorn_pids)}")
        expect(job_pid not in self.worker_pids, f"job pid {job_pid} served HTTP")
        expect(job["job_ppid"] == job["pid"], f"job parent {job['job_ppid']} is not the worker {job['pid']}")
        ran = [x["pid"] for x in self.log_lines("lookups.log") if x["run_id"] == run_id]
        expect(ran == [job_pid], f"lookup_order for the job ran in {ran}, expected [{job_pid}]")

        # Cross-process `wait`: one worker blocks in `wait` while another resumes the run;
        # the wait sees `completed` in the store long before its 30 s timeout.
        pins = await self.pinned(per_worker=1)
        try:
            waiter, resumer = (group[0] for _, group in sorted(pins.items())[:2])
            t0 = time.monotonic()
            waiting = asyncio.create_task(self.call("GET", f"/runs/{run_id}", waiter, params={"wait": 30}))
            await asyncio.sleep(0.5)
            expect(not waiting.done(), "wait returned before the run was resumed")
            code, body = await self.resume(run_id, APPROVE, resumer)
            expect(code == 200 and body["result"]["status"] == "completed", f"resume job run -> {code} {body}")
            expect(body["result"]["output"]["refunded"] is True, f"job run output: {body['result']['output']}")
            wcode, waited = await asyncio.wait_for(waiting, 40)
            took = time.monotonic() - t0
        finally:
            await self.unpin(pins)
        expect(wcode == 200 and waited["result"]["status"] == "completed", f"wait -> {wcode} {waited}")
        expect(took < 15, f"wait took {took:.1f}s: it did not see the resume")
        expect(waited["pid"] != body["pid"], f"wait and resume ran in the same worker {body['pid']}")
        refunds = self.refunds_for(run_id)
        expect(len(refunds) == 1 and refunds[0]["pid"] == body["pid"], f"refunds: {refunds}")
        return (
            f"run executed in child pid {job_pid} (spawned by worker {job['pid']}), paused; "
            f"resumed by worker {body['pid']} while worker {waited['pid']} blocked in wait, "
            f"which returned completed after {took:.1f}s"
        )

    async def f_sse(self) -> str:
        events: list[tuple[str, dict[str, Any]]] = []
        body = {"order_id": "A-1", "message": "Stream it"}
        async with self.http.stream("POST", "/runs/stream", json=body) as r:
            expect(r.status_code == 200, f"POST /runs/stream -> {r.status_code}")
            ctype = r.headers.get("content-type", "")
            expect(ctype.startswith("text/event-stream"), f"content-type {ctype}")
            name, data = None, []
            async for line in r.aiter_lines():
                if line.startswith("event:"):
                    name = line[6:].strip()
                elif line.startswith("data:"):
                    data.append(line[5:].strip())
                elif line == "" and name is not None:
                    ev = json.loads("\n".join(data))
                    expect(ev["type"] == name, f"event {name} carries type {ev['type']}")
                    events.append((name, ev))
                    name, data = None, []
        types = [t for t, _ in events]
        expect(types and types[0] == "run_started", f"first event: {types[:1]}")
        expect(types[-1] == "run_ended", f"last event: {types[-1:]}")
        started = [ev["step"] for t, ev in events if t == "step_started"]
        expect(all(s in started for s in ("lookup", "draft", "decide")), f"step_started for {started}")
        asks = [ev["request"]["key"] for t, ev in events if t == "ask_pending"]
        expect(asks == [ASK], f"ask_pending: {asks}")
        result = events[-1][1]["result"]
        expect(result["status"] == "paused", f"run_ended result: {result}")
        code, done = await self.resume(result["run_id"], APPROVE)
        expect(code == 200 and done["result"]["status"] == "completed", f"resume streamed run -> {code} {done}")
        return f"{len(types)} events: {' '.join(types)}"

    async def g_invalid_answer(self) -> str:
        s = await self.start("A-4", "Big refund")
        run_id = s["result"]["run_id"]
        for bad in ({ASK: "Maybe"}, {ASK: {"Reject": {}}}, {"nope.ask": "Approve"}):
            code, body = await self.resume(run_id, bad)
            expect(code == 400 and body["error"] == "invalid_answer", f"resume {bad} -> {code} {body}")
            code, body = await self.call("GET", f"/runs/{run_id}")
            expect(code == 200 and body["result"]["status"] == "paused", f"after {bad}: {code} {body}")
            expect([p["key"] for p in body["result"]["pending"]] == [ASK], f"pending: {body['result']}")
        code, body = await self.resume(run_id, APPROVE)
        expect(code == 200 and body["result"]["status"] == "completed", f"valid resume -> {code} {body}")
        code, body = await self.resume(run_id, APPROVE)
        expect(code == 409 and body["status"] == "completed", f"resume a completed run -> {code} {body}")
        unknown = str(uuid.uuid4())
        code, body = await self.resume(unknown, APPROVE)
        expect(code == 404, f"resume unknown run -> {code} {body}")
        code, body = await self.call("GET", f"/runs/{unknown}")
        expect(code == 404, f"GET unknown run -> {code} {body}")
        code, body = await self.call("GET", "/runs/not-a-run-id")
        expect(code == 404, f"GET malformed id -> {code} {body}")
        return "3 invalid answers -> 400, run stayed paused, then completed; completed -> 409; unknown -> 404"

    # -- teardown ----------------------------------------------------------------------------

    async def stop_server(self) -> str:
        assert self.server is not None
        tree = set(descendants(self.server.pid)) | self.job_pids
        self.server.send_signal(signal.SIGTERM)
        try:
            await asyncio.to_thread(self.server.wait, 30)
        except subprocess.TimeoutExpired as e:
            raise CheckFailed("uvicorn did not exit within 30s of SIGTERM") from e
        until = time.monotonic() + 10
        while (left := sorted(p for p in tree if alive(p))) and time.monotonic() < until:
            await asyncio.sleep(0.2)
        expect(not left, f"processes left after shutdown: {left}")
        return f"uvicorn exited with {self.server.returncode}; {len(tree)} child processes gone"

    def kill_everything(self) -> None:
        if self.server is None:
            return
        try:
            os.killpg(self.server.pid, signal.SIGKILL)
        except (ProcessLookupError, PermissionError):
            pass
        try:
            self.server.wait(10)
        except subprocess.TimeoutExpired:
            pass

    async def main(self) -> int:
        try:
            self.start_server()
            await self.wait_healthy()
            await self.check("(a) multiple workers", self.a_workers)
            await self.check("(b) resume in another worker", self.b_cross_worker_resume)
            await self.check("(c) reject", self.c_reject)
            await self.check("(d) resume race", self.d_resume_race)
            await self.check("(e) subprocess job", self.e_subprocess_job)
            await self.check("(f) SSE stream", self.f_sse)
            await self.check("(g) invalid answer / error mapping", self.g_invalid_answer)
            await self.check("shutdown", self.stop_server)
        except Exception as e:
            self.results.append(False)
            print(f"FAIL setup: {e!r}", flush=True)
        finally:
            await self.http.aclose()
            self.kill_everything()
            if hasattr(self, "log"):
                self.log.close()
            ok = bool(self.results) and all(self.results)
            if not ok and self.log_path.exists():
                print("---- uvicorn log (last 60 lines) ----")
                print("\n".join(self.log_path.read_text(errors="replace").splitlines()[-60:]))
            shutil.rmtree(self.tmp, ignore_errors=True)
        passed = sum(self.results)
        print(f"{'OK' if ok else 'FAILED'}: {passed}/{len(self.results)} checks passed")
        return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(asyncio.run(Smoke().main()))
