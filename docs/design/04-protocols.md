# 04 — Protocols

What Agenz speaks on the wire, which version each part follows, and where the code is.
The raw research, with sources and examples, is in
[protocol-research.md](protocol-research.md). This document records what was decided.

| Direction | Protocol | Version pinned | Crate / module |
|---|---|---|---|
| out | OpenAI Chat Completions (and any compatible endpoint) | current `/v1/chat/completions` | `agenz-gateways::openai_compatible` |
| out | Anthropic Messages | `anthropic-version: 2026-10-21` (configurable) | `agenz-gateways::anthropic` |
| out | OpenRouter | `/api/v1`, OpenAI-compatible plus extras | `agenz-gateways::openrouter` |
| out | Cloudflare AI Gateway | provider-native endpoints | `agenz-gateways::cloudflare` |
| out | MCP Streamable HTTP | 2026-07-28, with fallback to 2025-11-25 / 06-18 / 03-26 | `agenz-tools::mcp` |
| out | HTTP tools, handlers and people's `http` channels | Agenz-defined (below) | `agenz-tools::http`, `::host`, `::human` |
| in | Native REST + SSE | Agenz v1 | `agenz-server::rest` |
| in | AG-UI over HTTP + SSE | AG-UI 1.0 (`@ag-ui/core` 1.0.x) | `agenz-server::agui` |
| in | A2A JSON-RPC + SSE | A2A v1.0 (v1.0.1) | `agenz-server::a2a` |
| out | OTLP/HTTP traces | OpenTelemetry 1.x | `agenz-cli::telemetry` |

Why these three server protocols:

| Protocol | For | Why |
|---|---|---|
| Native REST + SSE | Backends calling Agenz directly | Full fidelity: typed results, `get`, `wait`, resume by ask id |
| AG-UI | Chat and app frontends | Open, event-based agent-to-UI protocol over SSE (typed run, text, tool-call and state events); supported by Microsoft Agent Framework and Amazon Bedrock AgentCore |
| A2A v1.0 | Other agents and agent platforms | Linux Foundation standard for agent-to-agent tasks; JSON-RPC with SSE; v1.0 frozen March 2026; `input-required` maps to a paused ask |

A2A method and field names follow the v1.0 specification exactly, tested against the
official A2A SDK suite where available. AG-UI event and interrupt payloads are pinned to
the AG-UI release in the table above. MCP server mode (each agent as an MCP tool) is
deferred to v2.

## 1. Model gateways

Every adapter implements `LlmAdapter::chat(ChatRequest, &Cx, Option<TokenSink>)`, which
returns a `ChatResponse` or a `GatewayError`. The engine owns retries, fallbacks, timeouts
and the tool loop (D-44, D-45), so adapters make exactly one HTTP request per call.

**Request mapping.**
- The `ChatRequest` carries `system`, `messages`, `tools`, optional `response_format`
  (a JSON Schema), `params` and `stream`.
- OpenAI-compatible endpoints get `response_format: {type: json_schema, json_schema:
  {name, schema, strict: true}}`.
- Anthropic gets `output_config.format: {type: json_schema, schema}`, and its `tool_use` /
  `tool_result` blocks. A tool result with `is_error` maps to Anthropic's `is_error`; on
  OpenAI-compatible endpoints it becomes a `tool` message whose text starts with `Error: `.
- Unknown `params` pass through to the body, so newer provider parameters work without an
  adapter release.

**Errors.** HTTP status → `GatewayError` (`GatewayError::from_status`):
- 429 → `RateLimited` and 5xx → `Server`, both carrying `Retry-After` (seconds or HTTP
  date) and both retryable.
- 408 → `Timeout` (retryable). Other 4xx → `Client` (not retryable).
- Errors reported inside a 200 body or a stream chunk (OpenRouter) → `Server`.
- Connection failures are retryable; cancellation through `Cx.cancel` → `Cancelled`.

**Streaming.** SSE is parsed into token deltas, tool-call deltas and usage. Comment lines,
such as OpenRouter's `: OPENROUTER PROCESSING`, are skipped. Usage comes from the final
chunk. OpenAI-compatible endpoints get `stream_options.include_usage` when streaming, unless
the gateway sets `stream_usage: false`. OpenRouter always reports usage, so it is not sent
there.

**Gateway presets.** Each adapter's module documentation lists its config keys.
- `openrouter`:
  - `Authorization: Bearer`, plus `HTTP-Referer` / `X-OpenRouter-Title` attribution.
  - With tools or a response format it sends `provider.require_parameters: true`, because
    OpenRouter silently drops unsupported parameters otherwise.
  - `usage.cost` becomes `Usage.cost_usd`.
- `cloudflare_ai_gateway`:
  - URL `{base_url}/{account_id}/{gateway_id}/{provider}/{path}`. The provider's own auth
    header, or none for BYOK / Unified Billing.
  - `cf-aig-authorization` for authenticated gateways. Cache, metadata, timeout and log
    headers come from config.
  - Gateway-side retries are not exposed, because the engine retries.

**Capabilities.** `known_caps(adapter, model)` answers from static tables per model family
(D-27). The loader uses it to check `MissingCapability`.

## 2. MCP client (server mode tools)

A tool configured as `mcp: { server, tool }` calls `tools/call` on a remote server over
Streamable HTTP.
- **Era detection.** The first request is a 2026-07-28 request: no handshake, version in
  `params._meta` and headers. A 400/404 whose body is not a recognized modern error means
  a legacy server. The client then runs `initialize` + `notifications/initialized`, keeps
  `Mcp-Session-Id`, and caches the era per server.
- **Responses.** Plain JSON or a request-scoped SSE stream. `structuredContent` is
  preferred. Otherwise text content is parsed as JSON, then used as a string.
  `isError: true` becomes a host error, which the engine feeds back to the model (D-45).
- **Cancellation.** A cancelled call sends `notifications/cancelled` (legacy) or drops the
  request stream (modern).

## 3. HTTP tools, handlers (server mode) and people with an `http` channel

- **Tools.** `POST {url}` (or the configured method) with the tool input as the JSON body.
  `GET` sends scalar inputs as the query string.
  - The response body must be JSON matching the tool's output contract; the engine
    conforms it.
  - Non-2xx responses are host errors carrying the status and a body excerpt.
- **Handlers** (`run:` steps, server mode: `provide.handlers.<name>.http`). `POST` with
  the body `{ "input": <the step's with:>, "state": {...}, "context": {...}, "run_id": "…" }`.
  The response body (any JSON) is the step's result.
- **People** (`ask: { <name>: { http: {...} } }` in the agent file, embedded and served
  alike; or `provide.people.<name>.http` in the server config). The
  config is `url` plus optional extras named like Python `requests` kwargs (`method`,
  default POST; `params`, `headers`, `cookies`, `auth`, `timeout`, `allow_redirects`,
  `verify`, `cert`, `proxies`; and Agenz's `retry`). The request carries the body
  `AskRequest` (`to` names the person) and the `Idempotency-Key: <run_id>/<ask key>`
  header, the same on every attempt. The step waits for the response:
  - 2xx with `{"answer": <value>}`: the answer, validated like a `resume` answer.
  - A timed-out attempt (`http.timeout`, default 5m), 408, 429, 5xx or a connection error:
    retried per `http.retry` (default 3 retries, exponential backoff from 500 ms), never
    past the ask's own `timeout`. When attempts run out on timeouts, the ask has timed out
    (`default`, else `on_timeout`); on other errors the step fails (`host`).
  - Any other status, or a 2xx without `answer`: the step fails (`host`).
- **Headers on every call.**
  - `x-agenz-run-id`, `x-agenz-step` and W3C `traceparent`.
  - Configured headers; values may use `$env.X`.
  - The step deadline caps the request timeout, and `Cx.cancel` aborts the request.

## 4. Native REST + SSE (server)

Routes as in the spec (Server mode).
- **Startup.** Each agent file is built with its own folder, the config's `provide:` as
  a host, and the registration check on. The server refuses to start, naming what is
  missing, when an agent has a `{}` tool or handler that `provide:` does not supply, a
  `type: custom` gateway, a person on a channel plugin (any kind but `pause`, `http`,
  `cli`, `{}`), or a `command:` tool / `mcp: {command}` while `allow_commands` is false.
  People declared `{}` that `provide.people` does not name pause.
- **Bodies.** Starting a run takes `{"input": "<text>", "context": {...}}`; both are
  optional (`""` and `{}`). An `input` that is not a string, or a `context` that is not
  an object, is `invalid-input` (400); any other field is `bad-request`. Resuming takes
  `{"answers": {<ask key>: <value>}}`.
- **Context from the token.** For a JWT caller, every claim named in
  `context_from_token` replaces that key of the run's `$context` (a claim the token
  lacks removes the key, so a caller cannot set it). API-key callers are trusted
  backends; their context is used as sent. The same applies to AG-UI and A2A runs.
- **Agent description.** `GET /v1/agents/{agent}` gives name, version, digest,
  description, `input_schema` (always `{"type": "string"}`), `can_pause`, `asks` (by ask
  id: site, people, need, pick, allow_other, timeout, `answer_schema`), `people` (name
  and channel kind, never the channel config) and `requires` (tools, handlers, people).
  There is no output schema: the output is the last step's result, any JSON.
- **Queries.** `?async=true` returns `202` with the `run_id`. `?stream=true` streams SSE.
  `?wait=30s` on `GET /v1/runs/{id}` long-polls, capped by `limits.max_wait`. `?detach=true`
  keeps a synchronous run going after the client disconnects; without it, a disconnect
  cancels the run.
- **Results.** A run result is the facade's `RunResult` JSON.
- **Errors.** Every error is RFC 9457 `application/problem+json` with
  `type: urn:agenz:problem:<name>`, for example `invalid-input`, `invalid-answer` (with
  `ask_key`), `not-paused`, `unknown-run`, `overloaded` (429 + `Retry-After`), and a store
  conflict (409).
- **SSE.**
  - Each message has `id` = per-run sequence number, `event` = event type, `data` = the
    event JSON.
  - The engine numbers events from 0 in each invocation, so the server renumbers them from
    1, continuing across resumes. `Last-Event-ID: n` replays exactly the events after `n`.
  - Events are kept until the run ends plus `events.retention` (10m), or
    `events.paused_retention` (24h) while paused.
  - When the buffer is gone (expired, or the server restarted), `/events` sends one
    `run_ended` built from the checkpoint.
- **Ops.** `/healthz` and `/readyz` need no auth. `/metrics` is Prometheus text format
  0.0.4. `/openapi.json` is OpenAPI 3.1.
- **Auth.** `X-API-Key: <key>`, or `Authorization: Bearer <key | JWT>`.
  - Keys may be scoped to agents.
  - JWTs are verified against the issuer's JWKS, found through OIDC discovery or set with
    `jwks_url`. An optional `agents_claim` limits which agents a token may use.
  - Agent Cards need auth unless `public_agent_cards: true`.

## 5. AG-UI (server)

Pinned: AG-UI **1.0** (`@ag-ui/core` 1.0.5). `POST /agui/{agent}` takes a `RunAgentInput`
and answers with an AG-UI event stream over SSE.

| Agenz | AG-UI |
|---|---|
| `run_started` | `RUN_STARTED` (Agenz run id in `metadata`) |
| `step_started` / `step_ended` | `STEP_STARTED` / `STEP_FINISHED` (`stepName` = step id, `#branch` inside forks) |
| `token` | `TEXT_MESSAGE_START` (first token of a step), `TEXT_MESSAGE_CONTENT`, `TEXT_MESSAGE_END` (step end) |
| `tool_called` | `TOOL_CALL_START`, `TOOL_CALL_ARGS`, `TOOL_CALL_END`, `TOOL_CALL_RESULT` |
| `state_updated` | `STATE_DELTA`: one JSON Patch `add` of the field |
| `ask_pending` | collected into the `RUN_FINISHED` interrupts |
| completed | `RUN_FINISHED`, `outcome: success`, `result` = the output (any JSON) |
| paused | `RUN_FINISHED`, `outcome: {type: interrupt, interrupts}` |
| stopped by cancel / by a limit | `RUN_FINISHED`, `outcome: cancelled` / `success` with the partial result and `metadata.agenz.stopped_by` |
| failed | `RUN_ERROR`, `code` = error kind |

**Interrupts.** An interrupt has:
- `id` = `<run id>/<ask key>` and `reason` = `agenz.ask`;
- `message` = the question and `responseSchema` = the answer schema;
- `expiresAt` = the ask deadline, and `metadata.agenz` = the full `AskRequest`.

**Resuming.** The client sends a new `RunAgentInput` whose `resume` lists every interrupt.
- `resolved` carries `payload` = the answer.
- `cancelled` cancels the Agenz run.

**Input.** A new run's `$input` is the text of the latest `user` message: its `content`
string, or its text parts joined by newlines; empty when there is none. `$context` is
`forwardedProps.context` when present (it must be an object), merged with the token
claims. AG-UI's own `context` entries (descriptions meant for a model), `state` and
`tools` are not used.

**Errors.** Errors before the stream starts are problem responses with no stream.

## 6. A2A v1.0 (server)

Pinned: A2A **v1.0.1** (`specification/a2a.proto`, package `lf.a2a.v1`), with protocol
version `1.0` in the `A2A-Version` header and in the card. JSON uses ProtoJSON names:
PascalCase methods, camelCase fields, and `TASK_STATE_*` / `ROLE_*` enum values.

- **Methods.**
  - Supported: `SendMessage`, `SendStreamingMessage`, `GetTask`, `CancelTask`.
  - `ListTasks` and `SubscribeToTask` return -32004; push notifications -32003; the
    extended card -32007.
  - A missing `A2A-Version` header returns -32009.
  - Overload returns HTTP 429 and -32000.
- **Mapping.** A run is a task, and the run id is the task id.

  | Run | Task state |
  |---|---|
  | queued / running | `SUBMITTED` / `WORKING` |
  | paused | `INPUT_REQUIRED`; the status message has, per ask, a text part (the question) and a data part (the `AskRequest`) |
  | completed | `COMPLETED`, the output as artifact `output` |
  | failed | `FAILED` |
  | stopped by cancel | `CANCELED` |
  | stopped by a limit | `COMPLETED`, artifact `partial` |

  An artifact holds one part: a text part when the result is a string, else a data part.
- **Input and answers.**
  - A new task's `$input` is its message's text parts joined by newlines (empty when
    there are none); its first data part that is an object is `$context`, merged with
    the token claims.
  - A message with `taskId` answers asks: a data part keyed by ask key (optionally
    wrapped in `{"answers": …}`). A non-keyed data part or plain text answers the only
    pending ask.
- **Detached tasks.** A client that disconnects does not cancel the task; use
  `CancelTask`.
- **Agent Card.** Served at `/a2a/{agent}/.well-known/agent-card.json`, built from the
  agent's name, version and description: text in (`text/plain`, plus `application/json`
  for the context), JSON or text out. It lists one JSON-RPC interface, the security
  schemes in use, and the `urn:agenz:a2a:v1` extension (how parts map; `digest`,
  `canPause`). There is no input schema.

## 7. Implementation notes

- Each protocol module (`agenz-server::protocols::{rest, agui, a2a}`) is a pure
  mapping: no I/O, axum or supervisor code, and no imports between protocols. The
  mappings are tested as rstest tables.
- Every run invocation is one Tokio task, admitted through a server-wide and a per-agent
  semaphore plus a bounded queue (`runs::admission`).
- Load test (`crates/agenz-server/loadtest/run.sh`), on one machine against a mock
  gateway:
  - 256 concurrent runs (`prompt` step + HTTP tool): 0 errors, about 3,500 runs/s with a 50 ms
    gateway, p99 117 ms.
  - 512 concurrent, half of them queued: 0 errors, p99 175 ms.
