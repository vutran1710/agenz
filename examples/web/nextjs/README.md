# Agenz in Next.js, from a worker process

A smoke test for Agenz's Node binding (`bindings/node`) inside a Next.js app (App
Router, Next 16, Node.js runtime). It runs [`refund-desk`](../agents/refund-desk.agenz.yaml):
look up an order, draft a reply with a `custom` model, then ask a person whether to
refund. The ask defers, so every run pauses until someone answers it.

It shows that:

- **Runs execute in a worker process.** The Next server forks `worker/agent-worker.mjs`,
  which owns the agent and its host callbacks (`lookup_order`, `issue_refund`, the
  `demo_model` adapter) and serves `ping`, `run`, `resume`, `get`, `wait`, `stream` and
  `cancel` over IPC. Errors keep their `AgentError` code, so routes map them to HTTP
  statuses.
- **Processes share runs through the sqlite checkpoint store.** `GET /api/runs/[id]` reads
  runs in the Next process itself, through a read-only agent on the same db (no worker).
  A separate short-lived Node process (`scripts/resume-run.mjs`) resumes a run the worker
  started.
- **A run is resumed once.** Concurrent resumes of one paused run, from the worker or
  from another process, have one winner; the rest get `409` (`NotPaused`), and the refund
  happens once. `issue_refund` appends a line to `<db>-refunds.jsonl` so the test can
  count refunds.
- **The worker can die.** The next request starts a new one, and paused runs are still
  resumable because their state is in sqlite. When the server exits, the worker exits too.

## Run the smoke test

You need Node 22 (Next 16 needs Node 20.9 or newer) and a Rust toolchain for the binding.
From the repository root:

```sh
# 1. Build the Node binding (the release addon and the TypeScript wrapper)
cd bindings/node
npm ci
npm run build

# 2. Install the app; this copies the built binding into node_modules
cd ../../examples/web/nextjs
npm ci

# 3. next build, next start on a free port, run every check, stop everything
node smoke.mjs
```

`node smoke.mjs --skip-build` reuses an existing `.next` build. The script prints one
`PASS`/`FAIL` line per check and exits non-zero if any fails. It uses a temporary db and
removes it at the end. On failure it also prints the `next start` output.

| Check | What it proves |
| --- | --- |
| a | `/api/health`: the worker pid differs from the Next pid, both are alive, and the worker's parent is the Next server |
| b | `POST /api/runs` pauses at `decide.on.ask`, executed by the worker; resuming with `Approve` completes with `refunded: true` and one refund |
| c | `GET /api/runs/[id]`, read in the Next process, returns the same final result as the resume (and the same via `?via=worker`); `?wait=1` on a paused run returns `paused` after 1 s |
| d | `{ Reject: { reason } }` completes with `Sorry, no refund: <reason>` and no refund |
| e | 4 concurrent resumes of one paused run: exactly one `200`, three `409 NotPaused`, one refund |
| e2 | a resume through Next races one from a separate Node process: exactly one wins, and that process issued the only refund |
| f | a separate Node process resumes a run the worker started; a `?wait=20` blocked in the Next process returns `completed` as soon as it does |
| g | `POST /api/runs/stream` (SSE) starts with `run_started`, has `step_started` for `lookup`, `draft` and `decide`, has `ask_pending`, and ends with `run_ended` |
| h | an invalid answer is `400` and the run stays paused; an unknown run is `404`; resuming a finished run is `409` |
| i | `SIGKILL` the worker: the next request starts a new one, and the runs paused earlier resume |
| stop | `SIGTERM` stops `next start`, and no worker process is left |

## Try it by hand

```sh
npm run build
AGENZ_RUNS_DB=$PWD/runs.db npm start      # http://localhost:3000
```

Run `next start` (and `next dev`) from this directory: the server finds
`worker/agent-worker.mjs` and `../agents/` from its working directory. The page starts a
run and approves or rejects it. Or use curl:

```sh
curl -s localhost:3000/api/health
curl -s -XPOST localhost:3000/api/runs -H 'content-type: application/json' \
  -d '{"order_id":"A-1","message":"I was charged twice"}'
curl -s -XPOST localhost:3000/api/runs/<runId>/resume -H 'content-type: application/json' \
  -d '{"answers":{"decide.on.ask":"Approve"}}'
curl -s "localhost:3000/api/runs/<runId>?wait=5"
curl -sN -XPOST localhost:3000/api/runs/stream -H 'content-type: application/json' \
  -d '{"order_id":"A-2","message":"Refund please"}'
AGENZ_RUNS_DB=$PWD/runs.db node scripts/resume-run.mjs <runId> '{"decide.on.ask":{"Reject":{"reason":"no"}}}'
```

The fake orders are `A-1`, `A-2` and `A-3`; any other id fails the run at `lookup`.

| Route | Does |
| --- | --- |
| `GET /api/health` | `{ nextPid, workerPid, agent, workersStarted }` |
| `POST /api/runs` | `{ order_id, message }`: start a run in the worker |
| `POST /api/runs/[id]/resume` | `{ answers }`: 400 invalid answer, 404 unknown run, 409 not paused or resumed elsewhere first |
| `GET /api/runs/[id]?wait=<s>` | read the run in the Next process (`?via=worker` to ask the worker) |
| `POST /api/runs/stream` | SSE: one `event: <type>` per run event; pids in `x-next-pid` and `x-worker-pid` |

Environment: `AGENZ_RUNS_DB` (the sqlite file, default `./runs.db`),
`AGENZ_AGENT_FILE` (default `../agents/refund-desk.agenz.yaml`),
`AGENZ_WORKER_SCRIPT` (default `./worker/agent-worker.mjs`).

## How it fits together

```
next start ── route handlers ── lib/agent-worker.ts ══ IPC ══ worker/agent-worker.mjs
     │                                                         agent + callbacks (worker/host.mjs)
     └─ GET /api/runs/[id] ── lib/agent-reader.ts (read-only agent)
                                        │                                  │
scripts/resume-run.mjs (another process)┴──────── sqlite runs.db ──────────┘
```

- `agenz` is `"file:../../../bindings/node"`, and `.npmrc` sets
  `install-links=true`, so npm installs a copy of the built package, as it would one from
  the registry. `serverExternalPackages: ["agenz"]` keeps Next from bundling the
  native addon, but Turbopack applies it only to packages inside `node_modules`: a
  symlink out of the project gets bundled and fails on the `.node` file. After
  rebuilding the binding, run `npm ci` (or `npm install`) here again to pick it up. In
  your own app, `npm install agenz` and keep the same `serverExternalPackages`
  line.
- `lib/agent-worker.ts` keeps the worker handle on `globalThis`: Next evaluates a module
  again on hot reload, and once per route bundle. The worker starts on first use and
  starts again on the next request after it dies. A request the dead worker never
  acknowledged is sent to the new one; nothing ran, so that is safe. A request it had
  acknowledged fails with `503 WorkerDied`. The worker exits when its IPC channel closes,
  and the server kills it on exit.
- Route handlers use `export const runtime = "nodejs"`.
