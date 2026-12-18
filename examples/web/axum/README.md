# Agenz in an axum app

`src/main.rs` embeds the shared [`refund-desk`](../agents/refund-desk.agent.yaml) agent
in an axum server, using only the `agenz` facade crate:

- **One agent per process.** It's built at startup from the YAML file with its host
  callbacks (two tools and a `custom` model gateway, all deterministic), then cloned into
  every handler. `Agent` is cheap to clone and `Send + Sync`.
- **Checkpoints in sqlite.** Any number of processes can share one runs database. A run
  started by one is read, waited on, resumed or cancelled by another. A pause is resumed
  by exactly one process: concurrent resumes race on a compare-and-set, the losers get
  `409`, and the refund runs once.
- **Background runs.** `POST /jobs` starts a run on the Tokio runtime and returns its id;
  any process collects it.
- **Server-sent events.** `POST /runs/stream` relays the run's events.

| Route | Does |
| --- | --- |
| `GET /health` | `{ pid }` |
| `POST /runs` `{order_id, message}` | Runs `message` as the text, with `order_id` as context, until the approval ask; returns the `RunResult` (paused) |
| `POST /runs/stream` | The same as `text/event-stream` |
| `POST /jobs` | Starts the run in the background; `202 { run_id }` |
| `GET /runs/{id}[?wait=s]` | `get`, or `wait` until the run ends (terminal status) |
| `POST /runs/{id}/resume` `{answers}` | `{"decide": "approve"}` or `{"decide": {"reject": {"reason": "…"}}}`; `400` invalid answer, `404` unknown run, `409` not paused or already taken |

## Run it

```sh
# Two processes on one database (from the repo root):
RUNS_DB=/tmp/agenz-runs.db ADDR=127.0.0.1:3001 cargo run -p refund-desk-axum &
RUNS_DB=/tmp/agenz-runs.db ADDR=127.0.0.1:3002 cargo run -p refund-desk-axum &

RUN=$(curl -s localhost:3001/runs -H 'content-type: application/json' \
  -d '{"order_id":"A-1","message":"I was charged twice"}' | jq -r .result.run_id)
curl -s localhost:3002/runs/$RUN/resume -H 'content-type: application/json' \
  -d '{"answers":{"decide":"approve"}}' | jq .result.output
```

Order ids starting `A-` are paid orders, ids starting `B-` are shipped, and any other id
fails the lookup.

## Smoke tests

```sh
cargo test -p refund-desk-axum
```

Each test starts two real processes of the app on a temp database and drives them over
HTTP:

- resume on the same or the other instance;
- reject;
- 2 and 8 concurrent resumes of one pause, across both instances (one wins, the rest get
  `409`, one refund);
- a background run collected by the other instance, with a cross-process `wait`;
- 40 concurrent runs resumed across instances;
- the SSE event order;
- invalid answers (`400`, the run stays paused);
- missing runs;
- bad input;
- clean shutdown on `SIGTERM`.
