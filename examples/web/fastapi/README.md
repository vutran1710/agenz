# FastAPI smoke test (Python binding)

A FastAPI app that hosts the `refund-desk` agent (`../agents/refund-desk.agenz.yaml`)
under `uvicorn --workers 3`, plus `smoke.py`, a script that drives it over HTTP and checks
the deployment modes the spec promises for the `sqlite` checkpoint store:

| Spec promise | Check in `smoke.py` |
|---|---|
| sqlite: "many processes, one machine" | (a) 3 uvicorn workers serve one store; (b) runs started in one worker are resumed in others |
| a checkpoint resumes "in another process" | (b) and (e): the worker that resumes is not the process that started the run |
| `get`/`wait` read the store "from any process" | (b) `get` from a third worker; (e) a run executed by a child process is read with `get` by the workers, and one worker blocked in `wait` returns `completed` when another worker resumes the run |
| `save` is compare-and-set, "so two workers cannot resume the same run" | (d) concurrent resumes of one paused run, spread over all workers: exactly one wins, the rest get 409, the refund happens once |

It also covers subprocess mode (`POST /jobs` runs the agent in a separate OS process), the
reject path, server-sent events and the error mapping.

## Files

- `app.py`: the app. Each process (every uvicorn worker, every job child) builds its own
  agent once, on `sqlite:///$AGENZ_RUNS_DB`, and registers the host callbacks:
  `lookup_order` (fake orders; an unknown id raises), `issue_refund` (appends one line to
  `refunds.log` next to the db) and the `demo_model` custom adapter (a deterministic reply
  built from the prompt). `lookup_order` also logs the pid that ran it to `lookups.log`.
- `smoke.py`: the smoke test. Starts uvicorn on a free port with a temp db, runs the
  checks, prints one `PASS`/`FAIL` line each, stops uvicorn with SIGTERM, checks no process
  is left and deletes the temp dir. Exits non-zero on any failure.
- `requirements.txt`: fastapi, uvicorn, httpx.

## Setup and run

Needs Rust (the workspace toolchain), Python 3.10+ and [uv](https://docs.astral.sh/uv/).
From the repository root:

```bash
cd examples/web/fastapi
uv venv .venv --python 3.12
uv pip install --python .venv/bin/python -r requirements.txt ../../../bindings/python
.venv/bin/python smoke.py
```

The second command builds the binding (maturin, release) and installs it into this venv
as a regular wheel. After changing Rust code, rebuild with
`uv pip install --python .venv/bin/python --reinstall-package agenz ../../../bindings/python`.
(`maturin develop` would also work, but it writes the compiled module into
`bindings/python/python/agenz/`, which the binding's own dev venv imports too.)

Expected output (pids and counts vary):

```
PASS (a) multiple workers: 3 distinct worker pids answered /health [48474, 48475, 48476]
PASS (b) resume in another worker: 9/9 runs completed and refunded once across workers [...]; 9/9 resumed by a different worker pid than started them
PASS (c) reject: completed with {'refunded': False, 'reply': 'Sorry, no refund: already shipped'}
PASS (d) resume race: plain: 1x200 + 5x409 {'running': 5} across 3 worker pid(s), 1 refund; all at the CAS: 1x200 + 5x409 {'running': 1, 'completed': 4} across 3 worker pid(s), 1 refund
PASS (e) subprocess job: run executed in child pid 48482 (spawned by worker 48476), paused; resumed by worker 48475 while worker 48474 blocked in wait, which returned completed after 1.0s
PASS (f) SSE stream: 11 events: run_started step_started tool_called state_updated step_ended step_started state_updated step_ended step_started ask_pending run_ended
PASS (g) invalid answer / error mapping: 3 invalid answers -> 400, run stayed paused, then completed; completed -> 409; unknown -> 404
PASS shutdown: uvicorn exited with 0; 5 child processes gone
OK: 8/8 checks passed
```

To try the app by hand:

```bash
AGENZ_RUNS_DB=/tmp/refund-desk/runs.db .venv/bin/uvicorn app:app --workers 3   # the db's folder must exist
curl -s localhost:8000/runs -H 'content-type: application/json' -d '{"order_id": "A-1", "message": "Charged twice"}'
curl -s localhost:8000/runs/<run_id>/resume -H 'content-type: application/json' -d '{"answers": {"decide.on.ask": "Approve"}}'
```

## Endpoints

Every JSON response carries the serving process's `pid` (and every response an
`X-Worker-Pid` header).

| Endpoint | Does |
|---|---|
| `GET /health` | `{ok, pid, agent}` |
| `POST /runs` `{order_id, message}` | `run`; the run pauses at the `decide` ask |
| `POST /runs/{id}/resume` `{answers}` | `resume`. 400 invalid answer (the run stays paused), 404 unknown run, 409 not paused: finished, running, or claimed by another process first |
| `GET /runs/{id}` | `get`: the latest stored result, from any process |
| `GET /runs/{id}?wait=<s>` | `wait`: returns when the run is terminal, or after `s` seconds with the latest result |
| `POST /runs/stream` `{order_id, message}` | SSE (`text/event-stream`): one `event: <type>` / `data: <json>` per run event, ending with `run_ended`. A client that disconnects early cancels the run |
| `POST /jobs` `{order_id, message}` | Subprocess mode: starts the run in a new OS process (`multiprocessing`, spawn) that builds its own agent on the same store. Returns `{run_id, job_pid, job_ppid}` as soon as the child has started the run; collect it with `GET /runs/{id}?wait=...` |

## Notes

- `paused` is not terminal: `wait` on a paused run returns only when its timeout passes.
  To see that a job has paused, poll `GET /runs/{id}` (what check (e) does).
- A run executing in another process is unknown to the store until its first checkpoint
  (after its first step), so `get` answers 404 for a moment after `POST /jobs`, and the
  binding's `wait` returns None at once. `GET /runs/{id}?wait=` keeps looking until its
  deadline instead of answering 404.
- Job children are spawned, never forked: the binding's Tokio runtime is already running
  in the worker, and forking after that is not supported.
- To control which worker serves a request, `smoke.py` opens keep-alive connections and
  groups them by the pid that answers `/health` (a connection stays with the worker that
  accepted it). Checks (b), (d) and (e) send requests over these pinned connections, so
  they span processes on every run instead of depending on how the kernel spreads
  connections. Check (a) uses fresh connections only.
- The race in (d) runs twice, each time with two resumes per worker: once plain, and once
  with the smoke test holding sqlite's write lock for a second. In WAL mode reads still go
  through, so the first resume in each worker reads the same paused checkpoint and every
  worker then tries the compare-and-set claim at the same moment. Exactly one claim
  succeeds; the others get `NotPausedError` (409) and execute nothing, so the refund is
  issued once.
