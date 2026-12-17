# Wire-protocol research notes (for a Rust implementation)

Researched 2026-12-17. Every statement below comes from a fetched primary source, listed per section.
"UNCONFIRMED" marks a detail I could not verify in an official source. Where an official source
contradicts itself, both readings are given.

Pinned versions at a glance:

| Topic | Pinned version | Released |
|---|---|---|
| A2A | spec **v1.0.1** (git tag `v1.0.1`; v1.0.0 was 2026-03-12) | 2026-05-28 |
| AG-UI | spec **1.0** (`docs/spec/1.0`, `PROTOCOL_VERSION = "1.0"`); npm `@ag-ui/core` **1.0.5** | core 1.0.0 2026-09-17; 1.0.5 2026-11-17 |
| Cloudflare AI Gateway | docs as of 2026-12-17 (authentication page modified 2026-11-04) | n/a (SaaS) |
| OpenRouter | docs as of 2026-12-17, plus live `GET /api/v1/models` | n/a (SaaS) |
| Anthropic Messages | `anthropic-version: 2026-10-21` (current); `2023-06-01` still accepted | n/a |
| OpenAI Chat Completions | `openai/openai-openapi` default branch, `info.version` 2.3.0, last commit 2026-12-16 | n/a |
| MCP | revision **2026-07-28** (latest; tag `2026-07-28`); legacy **2025-11-25** for back-compat | 2026-07-28 |

---------------------------------------------------------------------------------------------------

## 1. A2A protocol v1.0 (pinned v1.0.1)

### 1.1 Sources
- Normative proto: https://github.com/a2aproject/A2A/blob/v1.0.1/specification/a2a.proto (`package lf.a2a.v1`)
- Spec prose: https://github.com/a2aproject/A2A/blob/v1.0.1/docs/specification.md
- Release notes: https://github.com/a2aproject/A2A/releases/tag/v1.0.1. The v1.0.1 fixes are: "prefer application/a2a+json in HTTP binding", "recent transcoding-related error changes", "TaskStatus values in the specification".
- ADR on JSON serialization: https://github.com/a2aproject/A2A/blob/v1.0.1/adrs/adr-001-protojson-serialization.md
- TCK: https://github.com/a2aproject/a2a-tck (scenarios in `scenarios/*.feature`)

### 1.2 Key answers
- **JSON-RPC method names in v1.0 are PascalCase:** `SendMessage`, `SendStreamingMessage`, `GetTask`,
  `ListTasks`, `CancelTask`, `SubscribeToTask`, `CreateTaskPushNotificationConfig`,
  `GetTaskPushNotificationConfig`, `ListTaskPushNotificationConfigs`,
  `DeleteTaskPushNotificationConfig`, `GetExtendedAgentCard`. Spec §9.1 says: "PascalCase method names matching gRPC
  conventions". The slash names (`message/send`, `tasks/get`, …) are v0.3. Spec §9.3 still shows a
  stale placeholder `"method": "category/action"`. Ignore it.
- **Part is oneof-style. There is no `kind` field.** A part has exactly one of `text` | `raw` (base64 bytes) | `url` | `data`
  (any JSON value), plus the optional `metadata`, `filename` and `mediaType`. Appendix A.2.1 says: "Kind Discriminator
  Removed". The streaming wrappers changed the same way: `{"statusUpdate":{…}}` replaced `{"kind":"status-update",…}`.
- **Enum values use the ProtoJSON SCREAMING_SNAKE names** (§5.5): `"TASK_STATE_INPUT_REQUIRED"`, `"ROLE_USER"`.
  The kebab-case `input-required` is v0.3. The prose in §3.4.3 and life-of-a-task.md still says "input-required"
  informally, but the JSON uses `TASK_STATE_*`.
- **JSON field names are camelCase** (§5.5): `contextId`, `messageId`, `taskId`, `artifactId`, `mediaType`, `lastChunk`.
- **Well-known Agent Card path:** `https://{server_domain}/.well-known/agent-card.json` (§8.2; IANA registration §14.3).
- **`A2A-Version` header:** clients MUST send it on every request (§3.6.1). The value is `Major.Minor`, for example
  `1.0`. The patch number MUST NOT be used. It may also go in a query parameter (`?A2A-Version=1.0`).
  A server MUST treat an empty or absent header as `0.3`. An unsupported version gets
  `VersionNotSupportedError` (-32009). Optional header: `A2A-Extensions` (a comma-separated list of extension URIs).
  §9.2's example shows `A2A-Version: 0.3`, which is just an example value.
- **Content types:** JSON-RPC binding uses `Content-Type: application/json` (§9.1). The HTTP+JSON (REST) binding
  SHOULD use `application/a2a+json` (§11.1; this changed in v1.0.1, and v1.0.0 used application/json). Streaming
  responses are `text/event-stream`.
- **Continuing an input-required task:** send a new `SendMessage` (or `SendStreamingMessage`) whose `message.taskId`
  is the task id. Including the matching `contextId` is allowed. A mismatched contextId is rejected. If only taskId is
  given, the server infers the contextId. Client-generated taskIds for NEW tasks are not supported. A message to a
  task in a terminal state gets `UnsupportedOperationError`.
- **TCK exists:** https://github.com/a2aproject/a2a-tck (Python, `./run_tck.py --sut-host URL [--transport jsonrpc|grpc|http_json] [--level must|should|may]`).
  - It tests SERVERS (agents), not clients.
  - It fetches `{sut}/.well-known/agent-card.json` and tests each `supportedInterfaces` entry.
  - The agent under test must implement behaviors keyed on the **messageId prefix**. Examples:
    `tck-complete-task` → complete the task with "Hello from TCK"; `tck-input-required` → move to input_required;
    `tck-message-response` → return a Message; `tck-artifact-text|file|file-url|data`;
    `tck-stream-001/002/003`; `tck-stream-artifact-chunked`; `tck-reject-task`; `test-resubscribe-message-id`.
  - It defaults to the vendored 1.0.1 media-type rule. `--media-type-spec-version 1.0.0` checks for `application/json` instead.

### 1.3 Transport endpoints
- JSON-RPC: a single POST URL, which is `supportedInterfaces[i].url` where `protocolBinding == "JSONRPC"`.
- HTTP+JSON/REST routes (proto `google.api.http`). All have an optional `/{tenant}` prefix:
  - `POST /message:send`
  - `POST /message:stream` (SSE)
  - `GET /tasks/{id}`
  - `GET /tasks`
  - `POST /tasks/{id}:cancel`
  - `GET|POST /tasks/{id}:subscribe` (SSE). **Inconsistency:** the proto says `get`, but spec §5.3 and §11.3.2 say `POST`. UNCONFIRMED which one servers accept, so supporting both is safest.
  - `POST /tasks/{task_id}/pushNotificationConfigs`
  - `GET /tasks/{task_id}/pushNotificationConfigs[/{id}]`
  - `DELETE /tasks/{task_id}/pushNotificationConfigs/{id}`
  - `GET /extendedAgentCard`
- Bindings named in the AgentCard: `"JSONRPC"`, `"GRPC"`, `"HTTP+JSON"` (open string; custom bindings SHOULD be URIs).
- Multi-tenancy: if an `AgentInterface.tenant` is set, the client MUST put the same value in the `tenant` field of
  every request message (for example `params.tenant`).

### 1.4 Data model (JSON, camelCase). The proto is normative.
```
Message  { messageId!, contextId?, taskId?, role!: "ROLE_USER"|"ROLE_AGENT", parts!: Part[],
           metadata?: object, extensions?: string[], referenceTaskIds?: string[] }
Part     { (text: string | raw: base64 | url: string | data: any-JSON)  // exactly one
           metadata?: object, filename?: string, mediaType?: string }
Task     { id!, contextId?, status!: TaskStatus, artifacts?: Artifact[], history?: Message[], metadata?: object }
TaskStatus { state!: TaskState, message?: Message, timestamp?: "2025-10-28T10:30:00.000Z" }
TaskState  "TASK_STATE_UNSPECIFIED"|"TASK_STATE_SUBMITTED"|"TASK_STATE_WORKING"|"TASK_STATE_COMPLETED"|
           "TASK_STATE_FAILED"|"TASK_STATE_CANCELED"|"TASK_STATE_INPUT_REQUIRED"|"TASK_STATE_REJECTED"|
           "TASK_STATE_AUTH_REQUIRED"
   terminal: COMPLETED, FAILED, CANCELED, REJECTED; interrupted: INPUT_REQUIRED, AUTH_REQUIRED
Artifact { artifactId!, name?, description?, parts!: Part[] (>=1), metadata?, extensions? }
TaskStatusUpdateEvent   { taskId!, contextId!, status!: TaskStatus, metadata? }
TaskArtifactUpdateEvent { taskId!, contextId!, artifact!: Artifact, append?: bool, lastChunk?: bool, metadata? }
SendMessageRequest { tenant?, message!: Message, configuration?: SendMessageConfiguration, metadata? }
SendMessageConfiguration { acceptedOutputModes?: string[], taskPushNotificationConfig?: {...},
                           historyLength?: int, returnImmediately?: bool (default false = blocking) }
SendMessageResponse = { "task": Task } | { "message": Message }                        // oneof wrapper
StreamResponse      = { "task": Task } | { "message": Message } | { "statusUpdate": … } | { "artifactUpdate": … }
GetTaskRequest  { tenant?, id!, historyLength? }
CancelTaskRequest { tenant?, id!, metadata? }
SubscribeToTaskRequest { tenant?, id! }
ListTasksRequest { tenant?, contextId?, status?: TaskState, pageSize? (1..100, default 50), pageToken?,
                   historyLength?, statusTimestampAfter?, includeArtifacts? (default false) }
ListTasksResponse { tasks!, nextPageToken! ("" on last page), pageSize!, totalSize! }
```
Field-presence rules (§5.7):
- Fields marked `!` are REQUIRED.
- A required array must have at least one element.
- Unknown fields SHOULD be ignored.
- Timestamps are ISO 8601 UTC with a `Z` suffix, and millisecond precision SHOULD be used.

### 1.5 Agent Card (`GET /.well-known/agent-card.json`)
```
AgentCard { name!, description!, supportedInterfaces!: AgentInterface[] (first = preferred), provider?: {url!, organization!},
  version!, documentationUrl?, capabilities!: AgentCapabilities, securitySchemes?: map<string, SecurityScheme>,
  securityRequirements?: [{ schemes: map<string, {list: string[]}> }], defaultInputModes!: string[],
  defaultOutputModes!: string[], skills!: AgentSkill[], signatures?: [{protected!, signature!, header?}], iconUrl? }
AgentInterface { url!, protocolBinding!: "JSONRPC"|"GRPC"|"HTTP+JSON"|<uri>, tenant?, protocolVersion!: "1.0" }
AgentCapabilities { streaming?, pushNotifications?, extensions?: [{uri, description, required, params}], extendedAgentCard? }
AgentSkill { id!, name!, description!, tags!: string[], examples?, inputModes?, outputModes?, securityRequirements? }
SecurityScheme oneof: apiKeySecurityScheme{location,name} | httpAuthSecurityScheme{scheme,bearerFormat} |
  oauth2SecurityScheme{flows,oauth2MetadataUrl} | openIdConnectSecurityScheme{openIdConnectUrl} | mtlsSecurityScheme{}
```
- v1.0 moved the top-level `supportsExtendedAgentCard` to `capabilities.extendedAgentCard`.
- The spec's own sample card (§8.5) uses `"security": [{ "google": [...] }]`, but the proto field is
  `security_requirements`, whose JSON form is `securityRequirements: [{schemes:{google:{list:[...]}}}]`. This is a doc inconsistency. Follow the proto, and tolerate `security` on input.
- Caching: servers SHOULD send `Cache-Control: max-age` and `ETag`. Clients SHOULD do conditional GETs.

Minimal card:
```json
{"name":"Echo","description":"Echo agent","version":"1.0.0",
 "supportedInterfaces":[{"url":"https://a.example.com/a2a","protocolBinding":"JSONRPC","protocolVersion":"1.0"}],
 "capabilities":{"streaming":true},"defaultInputModes":["text/plain"],"defaultOutputModes":["text/plain"],
 "skills":[{"id":"echo","name":"Echo","description":"Echoes input","tags":["echo"]}]}
```

### 1.6 JSON-RPC request/response examples
```http
POST /a2a HTTP/1.1
Content-Type: application/json
Accept: application/json, text/event-stream      (Accept value: UNCONFIRMED, not specified)
A2A-Version: 1.0
```
```json
{"jsonrpc":"2.0","id":1,"method":"SendMessage","params":{
  "message":{"messageId":"m-1","role":"ROLE_USER","parts":[{"text":"Book me a flight"}]},
  "configuration":{"acceptedOutputModes":["text/plain"],"returnImmediately":false}}}
```
```json
{"jsonrpc":"2.0","id":1,"result":{"task":{"id":"t-1","contextId":"c-1",
  "status":{"state":"TASK_STATE_INPUT_REQUIRED","message":{"messageId":"m-2","role":"ROLE_AGENT",
  "parts":[{"text":"From where to where?"}]}}}}}
```
Continue the task:
```json
{"jsonrpc":"2.0","id":2,"method":"SendMessage","params":{"message":{"messageId":"m-3","taskId":"t-1",
  "contextId":"c-1","role":"ROLE_USER","parts":[{"text":"SFO to JFK"}]}}}
```
Data and file parts:
```json
[{"data":{"key":"value","count":42},"mediaType":"application/json"},
 {"raw":"iVBORw0KGgo...","filename":"in.png","mediaType":"image/png"},
 {"url":"https://storage.example.com/out.png","filename":"out.png","mediaType":"image/png"}]
```
`GetTask`: `{"jsonrpc":"2.0","id":2,"method":"GetTask","params":{"id":"t-1","historyLength":10}}`.
`CancelTask` and `SubscribeToTask`: `params:{"id":"t-1"}`. `GetExtendedAgentCard`: no params.

### 1.7 Streaming (SSE)
- JSON-RPC (`SendStreamingMessage`, `SubscribeToTask`): HTTP 200 with `Content-Type: text/event-stream`.
  Each event looks like:
  `data: {"jsonrpc":"2.0","id":1,"result":{ <StreamResponse> }}`
- REST: `data: { <StreamResponse> }` (no JSON-RPC envelope).
- Ordering rules (§3.1.2, §11.7):
  - The stream is either exactly one `{"message":…}` followed by close, or `{"task":…}` first, then any
    `statusUpdate`/`artifactUpdate` events.
  - The stream closes when the task reaches a terminal OR interrupted state (§11.7: "until the task reaches a
    terminal or interrupted state, at which point the stream closes"). Note that §3.1.2 mentions only terminal states.
  - A server MAY resend a final Task snapshot before closing.
  - `SubscribeToTask` MUST start with a Task snapshot. It returns `UnsupportedOperationError` if the task is already terminal.
- Example (JSON-RPC):
```
data: {"jsonrpc":"2.0","id":1,"result":{"task":{"id":"t-1","contextId":"c-1","status":{"state":"TASK_STATE_WORKING"}}}}

data: {"jsonrpc":"2.0","id":1,"result":{"artifactUpdate":{"taskId":"t-1","contextId":"c-1","append":false,"lastChunk":false,"artifact":{"artifactId":"a-1","parts":[{"text":"chunk-1 "}]}}}}

data: {"jsonrpc":"2.0","id":1,"result":{"artifactUpdate":{"taskId":"t-1","contextId":"c-1","append":true,"lastChunk":true,"artifact":{"artifactId":"a-1","parts":[{"text":"chunk-2"}]}}}}

data: {"jsonrpc":"2.0","id":1,"result":{"statusUpdate":{"taskId":"t-1","contextId":"c-1","status":{"state":"TASK_STATE_COMPLETED"}}}}
```
- How an error after the SSE stream has started is framed (a JSON-RPC `error` object in a `data:` line): UNCONFIRMED, the spec gives no example.
- Push notifications: `POST {webhook}` with `Content-Type: application/a2a+json`. The body is one StreamResponse object.

### 1.8 Errors
JSON-RPC errors use `error.code`, `error.message`, and `error.data`. `data` is an ARRAY of ProtoJSON `Any` objects, each with `@type`.

| A2A error | JSON-RPC | gRPC | HTTP |
|---|---|---|---|
| TaskNotFoundError | -32001 | NOT_FOUND | 404 |
| TaskNotCancelableError | -32002 | FAILED_PRECONDITION | 400 |
| PushNotificationNotSupportedError | -32003 | FAILED_PRECONDITION | 400 |
| UnsupportedOperationError | -32004 | FAILED_PRECONDITION | 400 |
| ContentTypeNotSupportedError | -32005 | INVALID_ARGUMENT | 400 |
| InvalidAgentResponseError | -32006 | INTERNAL | 500 |
| ExtendedAgentCardNotConfiguredError | -32007 | FAILED_PRECONDITION | 400 |
| ExtensionSupportRequiredError | -32008 | FAILED_PRECONDITION | 400 |
| VersionNotSupportedError | -32009 | FAILED_PRECONDITION | 400 |

Standard JSON-RPC codes also apply: -32700, -32600, -32601, -32602, -32603. A2A reserves -32001..-32099.
```json
{"jsonrpc":"2.0","id":2,"error":{"code":-32001,"message":"Task not found","data":[
  {"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"TASK_NOT_FOUND","domain":"a2a-protocol.org",
   "metadata":{"taskId":"nonexistent-task-id"}}]}}
```
REST errors use `application/problem+json`. Example from §6.4: `{"type":"https://a2a-protocol.org/errors/version-not-supported","title":"Protocol Version Not Supported",...}`.

Spec self-contradiction:
- §3.1.1 says SendMessage "MUST return immediately".
- §3.2.2 says blocking is the default (`returnImmediately=false` waits until a terminal or interrupted state).
- The proto comment agrees with §3.2.2. Treat blocking as the default.

---------------------------------------------------------------------------------------------------

## 2. AG-UI protocol (pinned spec 1.0; `@ag-ui/core` 1.0.5)

### 2.1 Sources
- Spec 1.0 (normative), repo commit `2e9bd5d40296de0e76c87836ca5b3bd004aee290` (2026-12-16):
  https://github.com/ag-ui-protocol/ag-ui/tree/2e9bd5d40296de0e76c87836ca5b3bd004aee290/docs/spec/1.0
  - `schema.json`: authoritative for STRUCTURE (JSON Schema 2020-12, 98 `$defs`)
  - `basic/run-input.mdx`, `basic/patterns/interrupt-resume.mdx`, `basic/transports/http-sse.mdx`,
    `basic/versioning.mdx`, `events/lifecycle.mdx`, `events/tool-calls.mdx`, `changelog.mdx`
  - Rendered site: https://docs.ag-ui.com/spec/1.0 (path inferred from the doc links; not fetched directly)
- npm: https://www.npmjs.com/package/@ag-ui/core. `latest` = 1.0.5 (2026-11-17). The package CHANGELOG says 1.0.0
  (2026-09-17) "Ships the AG-UI 1.0 specification, JSON Schema"; `PROTOCOL_VERSION = "1.0"`. Repo GitHub releases are
  date tags (`release/2026-12-15`, …).

### 2.2 Key answers
- **Latest release:** spec 1.0; `@ag-ui/core` 1.0.5. The 0.x line ended at 0.0.59 (2026-08-27).
- **Interrupts are official and normative in 1.0, not a draft.** A run that needs outside input ENDS with
  `RUN_FINISHED` carrying `outcome: {"type":"interrupt","interrupts":[Interrupt, ...]}` (at least one).
  The next run sends `RunAgentInput.resume: [ResumeEntry, ...]`. There is no separate interrupt event type.
- `RUN_FINISHED.outcome` is a oneOf of three shapes:
  - `{"type":"success","pendingToolCallIds"?:[...]}`
  - `{"type":"interrupt","interrupts":[...]}`
  - `{"type":"cancelled"}`
  An absent outcome means success.
- A run that stops on a **frontend tool call** is a SUCCESS, never an interrupt. It MAY list unanswered call ids in
  `pendingToolCallIds`. The tool result comes back as a `role:"tool"` message in the next input's `messages`.
- Protocol version travels in-band: the consumer sets `RunAgentInput.protocolVersion: "1.0"`, and the producer answers
  with `RUN_STARTED.protocolVersion` (its own version, not an echo). Format is `MAJOR.MINOR`, compared numerically.

### 2.3 RunAgentInput (POST body; `unevaluatedProperties: false`)
```
RunAgentInput { threadId!: string, runId!: string, protocolVersion?: string, parentRunId?: string,
  state?: any (not null; absent == {}), messages!: Message[], tools?: Tool[], context?: Context[],
  forwardedProps?: any (not null), resume?: ResumeEntry[] }
Tool    { name!, description!, parameters?: any(JSON Schema), metadata?: object }
Context { description!, value!: string }
ResumeEntry { interruptId!: string, status!: "resolved"|"cancelled", payload?: any(not null), metadata?: object }
```
- Absent and empty `tools` or `context` mean the same thing.
- Optional fields are OMITTED, never sent as `null` ("absent means absent").
- A consumer MUST strip `activity` messages before sending.
- Resume coverage: the `resume` list MUST cover EVERY interrupt of the most recent interrupted run. Each one is either `resolved` or
  `cancelled` (the prose calls this "abandoned"). The consumer enforces this before sending. An expired interrupt can only be cancelled.

Messages (`role` discriminated):
```
user      { id!, role:"user", content!: string | ContentPart[], name?, encryptedValue?, metadata?, subagentRunId? }
assistant { id!, role:"assistant", content?: string, toolCalls?: ToolCall[], name?, encryptedValue?, metadata? }
system    { id!, role:"system", content!: string, ... }       developer { id!, role:"developer", content!: string, ... }
tool      { id!, role:"tool", toolCallId!, content!: string | ContentPart[], error?: string, encryptedValue?, metadata? }
activity  / reasoning  (also exist; Role enum: developer|system|assistant|user|tool|activity|reasoning)
ToolCall  { id!, type:"function", function!: { name!, arguments!: string }, encryptedValue?, metadata? }
ContentPart = TextPart{type:"text",text!,id?,metadata?} | ImagePart{type:"image",source!,id?,metadata?} | AudioPart | VideoPart | DocumentPart
PartSource  = {type:"data",value!(base64),mimeType!} | {type:"url",value!,mimeType?} | {type:"file",value!,provider?,mimeType?}
```

Example:
```json
{"threadId":"thr-1","runId":"run-2","protocolVersion":"1.0",
 "messages":[{"id":"u1","role":"user","content":"Transfer $50 to Bob"}],
 "tools":[{"name":"confirm","description":"Ask user","parameters":{"type":"object","properties":{}}}],
 "state":{},"resume":[{"interruptId":"int-1","status":"resolved","payload":{"approved":true}}]}
```

### 2.4 Events (all JSON camelCase; every event has `type`, optional `timestamp` (int), `rawEvent`, `metadata`)
Many events also accept the optional `subagentRunId` ("Attributable"). `unevaluatedProperties: false` everywhere.

| type | required fields | optional fields |
|---|---|---|
| RUN_STARTED | threadId, runId | protocolVersion, parentRunId, input (RunAgentInput echo) |
| RUN_FINISHED | threadId, runId | result (any, not null), outcome, usage: TokenUsage[] |
| RUN_ERROR | message | code (open string), usage |
| STEP_STARTED / STEP_FINISHED | stepName | subagentRunId |
| TEXT_MESSAGE_START | messageId | role (developer\|system\|assistant\|user; default "assistant"), name |
| TEXT_MESSAGE_CONTENT | messageId, delta | |
| TEXT_MESSAGE_END | messageId | |
| TEXT_MESSAGE_CHUNK | (none) | messageId, role, delta, name (first chunk MUST carry messageId) |
| TOOL_CALL_START | toolCallId, toolCallName | parentMessageId |
| TOOL_CALL_ARGS | toolCallId, delta | |
| TOOL_CALL_END | toolCallId | |
| TOOL_CALL_CHUNK | (none) | toolCallId, toolCallName, parentMessageId, delta (first chunk MUST carry id+name) |
| TOOL_CALL_RESULT | messageId, toolCallId, content (string \| ContentPart[]) | role: "tool" (const) |
| STATE_SNAPSHOT | snapshot (any) | |
| STATE_DELTA | delta (JSON Patch RFC 6902 op array) | |
| MESSAGES_SNAPSHOT | messages: Message[] | |
| CUSTOM | name, value | |
| RAW | event | source |
| ACTIVITY_SNAPSHOT / ACTIVITY_DELTA, REASONING_START / _MESSAGE_START / _MESSAGE_CONTENT / _MESSAGE_END / _MESSAGE_CHUNK / _END / _ENCRYPTED_VALUE, SUBAGENT_STARTED / _FINISHED / _ERROR | also in the 1.0 EventType enum | `THINKING_*` (0.x) are retired |

```
Interrupt { id!: string (unique in run), reason!: string (open), message?: string, toolCallId?: string,
            responseSchema?: object, expiresAt?: string (conventionally ISO 8601), metadata?: object, subagentRunId? }
TokenUsage { provider?, model?, inputTokens?, outputTokens?, totalTokens?, reasoningTokens?,
             cachedInputTokens?, cacheWriteInputTokens? }   // input/output are totals; cached/reasoning are parts of them
```

Lifecycle rules (`events/lifecycle.mdx`):
- A stream MUST begin with `RUN_STARTED` or `RUN_ERROR`.
- Everything a run opened (messages, tool calls, steps) MUST be closed before `RUN_FINISHED`.
- After a close, the only events allowed are `RUN_STARTED` (a new run) or a late `RUN_ERROR` after `RUN_FINISHED`, which means the run failed.
- Several runs may share one stream; each must close before the next opens.
- A consumer MUST NOT act on tool args before `TOOL_CALL_END`. Args are an unvalidated text concatenation.
- A producer MUST NOT emit `TOOL_CALL_RESULT` for frontend tools.

Interrupt end-of-run example:
```json
{"type":"RUN_FINISHED","threadId":"thr-1","runId":"run-1",
 "outcome":{"type":"interrupt","interrupts":[{"id":"int-1","reason":"tool_approval","toolCallId":"call-1",
   "message":"Approve transfer of $50?","responseSchema":{"type":"object","properties":{"approved":{"type":"boolean"}}}}]}}
```

### 2.5 HTTP + SSE binding (`basic/transports/http-sse.mdx`)
- Request:
  - `POST <agent endpoint>` with `Content-Type: application/json` and `Accept: text/event-stream`.
  - The body is one RunAgentInput JSON object (UTF-8).
- Response:
  - `200` with `Content-Type: text/event-stream`.
  - Each SSE event's `data` is EXACTLY ONE protocol event JSON object. Multi-line `data:` joins per the SSE spec.
  - The producer MUST use LF line endings.
  - Consumers MUST ignore `event:`, `id:` and `retry:` fields, and MUST tolerate comment lines (`: keep-alive`).
- Errors:
  - Input rejected before the run starts gets an HTTP error status and no stream.
  - Failures after the stream opens arrive in-stream as `RUN_ERROR`. Do not infer success from the 200 status.
- Truncation: a connection drop with no terminal event is a truncated run. Do NOT synthesize `RUN_FINISHED`.
- There is no resumption (`Last-Event-ID` is unused). Re-running means a new `runId`.
- An optional HTTP+Protobuf binding exists: negotiated by media type, 4-byte length-prefixed frames. An HTTP
  implementation MUST support SSE.
```
data: {"type":"RUN_STARTED","threadId":"thr-1","runId":"run-1","protocolVersion":"1.0"}

data: {"type":"TEXT_MESSAGE_START","messageId":"msg-1","role":"assistant"}

data: {"type":"TEXT_MESSAGE_CONTENT","messageId":"msg-1","delta":"Hello."}

data: {"type":"TEXT_MESSAGE_END","messageId":"msg-1"}

data: {"type":"TOOL_CALL_START","toolCallId":"call-1","toolCallName":"search","parentMessageId":"msg-1"}

data: {"type":"TOOL_CALL_ARGS","toolCallId":"call-1","delta":"{\"q\":\"x\"}"}

data: {"type":"TOOL_CALL_END","toolCallId":"call-1"}

data: {"type":"TOOL_CALL_RESULT","messageId":"tool-msg-1","toolCallId":"call-1","content":"result text","role":"tool"}

data: {"type":"STATE_DELTA","delta":[{"op":"replace","path":"/count","value":2}]}

data: {"type":"RUN_FINISHED","threadId":"thr-1","runId":"run-1","outcome":{"type":"success"}}
```

---------------------------------------------------------------------------------------------------

## 3. Cloudflare AI Gateway

### 3.1 Sources
- https://developers.cloudflare.com/ai-gateway/usage/chat-completion/ (Unified API / compat)
- https://developers.cloudflare.com/ai-gateway/usage/providers/anthropic/
- https://developers.cloudflare.com/ai-gateway/usage/providers/openai/
- https://developers.cloudflare.com/ai-gateway/usage/providers/openrouter/
- https://developers.cloudflare.com/ai-gateway/usage/rest-api/
- https://developers.cloudflare.com/ai-gateway/configuration/authentication/
- https://developers.cloudflare.com/ai-gateway/configuration/bring-your-own-keys/
- https://developers.cloudflare.com/ai-gateway/features/unified-billing/ (credential precedence)
- https://developers.cloudflare.com/ai-gateway/features/caching/
- https://developers.cloudflare.com/ai-gateway/observability/custom-metadata/
- https://developers.cloudflare.com/ai-gateway/configuration/request-handling/
- https://developers.cloudflare.com/ai-gateway/reference/troubleshooting/
- Any page can be fetched as Markdown by appending `index.md`.

### 3.2 URL formats
Provider-native (pass-through) endpoints use the base `https://gateway.ai.cloudflare.com/v1/{account_id}/{gateway_id}/{provider}`:
- Anthropic Messages: `…/{gateway_id}/anthropic/v1/messages`
- Anthropic, OpenAI-compatible form: `…/anthropic/v1/chat/completions` (listed in the credential table)
- OpenAI: `…/{gateway_id}/openai/chat/completions` and `…/openai/responses`. The gateway path replaces `https://api.openai.com/v1`.
- OpenRouter: the page text says `…/openrouter/chat/completions`, but its cURL example uses `…/openrouter/v1/chat/completions`.
  UNCONFIRMED which is canonical (the docs contradict each other). The SDK example uses `baseURL …/openrouter`.

Unified / OpenAI-compatible endpoint:
- `https://gateway.ai.cloudflare.com/v1/{account_id}/{gateway_id}/compat/chat/completions`.
  `{gateway_id}` may be `default` (auto-created on first request).
- The model is `{provider}/{model}`, for example `openai/gpt-5-mini`, `anthropic/claude-sonnet-4-5`,
  `google-ai-studio/gemini-2.5-flash`, `workers-ai/@cf/...`, `dynamic/{route}`.
- **Deprecated for single-model calls** ("will continue to work for existing integrations"). The recommended replacement
  is the REST API below.

REST API (newer, recommended by the docs):
- Base: `https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/...`, authenticated with
  `Authorization: Bearer <Cloudflare API token>`. The token needs the **Workers AI Read** permission. An AI-Gateway-only token gets `401`, code `10000`.
- Endpoints:
  - `POST /ai/v1/chat/completions` (OpenAI format)
  - `POST /ai/v1/responses`
  - `POST /ai/v1/messages` (Anthropic format)
  - `POST /ai/run` (envelope `{model, input, options}`)
- Models are named `author/model` (`openai/gpt-4.1`, `anthropic/claude-sonnet-4`). Third-party models are billed via
  Unified Billing (Cloudflare credits).
- Gateway selection: header `cf-aig-gateway-id: <id>`. The default gateway is used if it is omitted. The header is required for `@cf/` models.

### 3.3 Authentication and provider keys
- Authenticated gateway, on `gateway.ai.cloudflare.com` endpoints: send `cf-aig-authorization: Bearer <CF_AIG_TOKEN>`.
  - New gateways require authentication, and it cannot be turned off once on.
  - Tokens are account-scoped (`AI Gateway Run`). They cannot be scoped to one gateway.
- Upstream provider key goes in the provider's own header, passed through:
  - OpenAI, Groq, xAI: `Authorization: Bearer <PROVIDER_KEY>`
  - **Anthropic `/anthropic/v1/messages`: `x-api-key: <KEY>` ONLY.** The gateway "does not recognize `Authorization: Bearer`
    as provider credentials on this endpoint". The CF docs tell Anthropic SDK users to set `Authorization: null`. This matters
    because Anthropic SDKs on API version 2026-10-21 send the key as Bearer by default (see §5).
  - Anthropic `/anthropic/v1/chat/completions`: `Authorization: Bearer <KEY>`
  - Google AI Studio: `key` query parameter (native), `x-goog-api-key`, or Bearer (chat completions)
- Compat endpoint: `Authorization: Bearer <provider key>` (or the CF token when a BYOK key is stored), plus
  `cf-aig-authorization` if the gateway is authenticated.
- Credential precedence:
  1. A provider key on the request.
  2. A BYOK stored key with alias `default`. `cf-aig-byok-alias: <alias>` selects another stored key on provider-native requests.
  3. Unified Billing.
  The header `cf-aig-no-wholesale: true` blocks the Unified Billing fallback.
- Errors (from the troubleshooting page; the JSON body shape is UNCONFIRMED):
  - `400` code `2044`: "Customer-provided provider credentials are required for this request"
  - `401` code `2009`: the provider rejected the credentials
  - `402` code `2052`: insufficient Unified Billing balance

### 3.4 Per-request headers worth supporting
| Header | Value | Notes |
|---|---|---|
| `cf-aig-authorization` | `Bearer <token>` | gateway auth (gateway.ai.cloudflare.com) |
| `cf-aig-gateway-id` | gateway id | REST API only |
| `cf-aig-cache-ttl` | seconds | min 60, max 1 month; a positive value opts in even if gateway caching is off (old name `cf-cache-ttl`) |
| `cf-aig-skip-cache` | `true` | bypass cache (old name `cf-skip-cache`) |
| `cf-aig-cache-key` | string | custom cache key |
| `cf-aig-cache-status` | response: `HIT` / `MISS` | |
| `cf-aig-metadata` | JSON object string | at most 10 entries, 12,288 bytes; values string/number/bool only; keys `cf.*` reserved. Example: `cf-aig-metadata: {"team":"AI","user":12345,"test":true}` |
| `cf-aig-request-timeout` | ms | timer runs until the FIRST byte of the response (works with streaming) |
| `cf-aig-max-attempts` | number (≤5) | retries |
| `cf-aig-retry-delay` | ms (≤60000) | |
| `cf-aig-backoff` | `constant` \| `linear` \| `exponential` | |
| `cf-aig-collect-log` / `cf-aig-collect-log-payload` | bool | logging control (listed on the REST API page) |
| `cf-aig-byok-alias` | alias | provider-native requests only |

The default cache key is SHA-256 over: provider + endpoint path + model + provider auth header + full body (exact match).

---------------------------------------------------------------------------------------------------

## 4. OpenRouter

### 4.1 Sources
- https://openrouter.ai/docs/api_reference/overview.md
- https://openrouter.ai/docs/api_reference/streaming.md
- https://openrouter.ai/docs/api_reference/errors-and-debugging.md
- https://openrouter.ai/docs/api_reference/authentication.md
- https://openrouter.ai/docs/api_reference/models.md
- https://openrouter.ai/docs/app-attribution.md
- https://openrouter.ai/docs/cookbook/administration/usage-accounting.md
- https://openrouter.ai/docs/guides/features/structured-outputs.md
- https://openrouter.ai/docs/guides/features/tool-calling.md
- Live: `GET https://openrouter.ai/api/v1/models` (fetched 2026-12-17: 472 models; `{data, total_count, links:{next}}`)

### 4.2 Endpoint and headers
- `POST https://openrouter.ai/api/v1/chat/completions`. OpenRouter also serves `POST /api/v1/responses` (OpenAI Responses shape)
  and `/api/v1/messages` (Anthropic shape, listed in model `endpoints`).
- Auth: `Authorization: Bearer <OPENROUTER_API_KEY>` (keys start `sk-or-v1-`). `x-api-key` is also accepted for
  Anthropic-SDK clients (API keys only).
- Attribution headers (all optional):
  - `HTTP-Referer: <app URL>` is required to create an app page.
  - `X-OpenRouter-Title: <name>`. **`X-Title` is still accepted** for backward compatibility.
  - `X-OpenRouter-Categories: cli-agent,cloud-agent` (at most 2 per request, lowercase-hyphen).
  - `X-OpenRouter-App-Visibility: hidden` (new apps only).

### 4.3 Request (OpenAI-compatible plus extras)
```
{ model?, messages, stream?, max_tokens?, temperature?, top_p?, top_k?, stop?, seed?, frequency_penalty?,
  presence_penalty?, repetition_penalty?, min_p?, top_a?, logit_bias?, top_logprobs?, prediction?,
  response_format?: {type:"json_object"} | {type:"json_schema", json_schema:{name, strict?, schema}},
  tools?: [{type:"function", function:{name, description?, parameters}}],
  tool_choice?: "none"|"auto"|{type:"function",function:{name}},   // "required" accepted? UNCONFIRMED in OR docs
  plugins?: [{id:"web"|"file-parser"|"response-healing"|"context-compression", ...}],
  models?: string[], route?: "fallback", provider?: {require_parameters?: bool, ...}, user?, reasoning?, ... }
```
- Unsupported parameters for the chosen model are silently ignored.
- To force routing only to endpoints that support a parameter (for example structured outputs or tools), set
  `"provider": {"require_parameters": true}`.
- Structured outputs: `response_format: {"type":"json_schema","json_schema":{"name":"weather","strict":true,"schema":{…}}}`.
  Support is decided per provider endpoint. Strict enforcement varies by provider ("not guaranteed on every endpoint").
- Tool messages: `{"role":"tool","tool_call_id":"call_abc123","content":"..."}`. Assistant tool calls use the OpenAI shape.

### 4.4 Response, usage, and cost
- The response is OpenAI-normalized, plus these fields:
  - top-level `provider` (for example "OpenAI")
  - `choices[].native_finish_reason`
  - `message.reasoning` and `message.reasoning_details[]`
- `finish_reason` is normalized to `tool_calls|stop|length|content_filter|error`.
- **Usage, including `usage.cost`, is now ALWAYS returned.** On Chat Completions, `usage: {include: true}` and
  `stream_options: {include_usage: true}` are **deprecated and have no effect** (usage-accounting page).
```
usage { prompt_tokens, completion_tokens, total_tokens,
  prompt_tokens_details?: {cached_tokens, cache_write_tokens?, audio_tokens?, video_tokens?},
  completion_tokens_details?: {reasoning_tokens?, audio_tokens?, image_tokens?},
  cost?: number (credits, ~USD), is_byok?: bool,
  cost_details?: {upstream_inference_cost?, upstream_inference_prompt_cost, upstream_inference_completions_cost, server_tool_cost?},
  server_tool_use_details?: {...}, deferred_tools_details?: {...} }
```
- The type marks `cost` as optional, but the docs say cost "is included" in every response.
- Usage can also be fetched later with `GET /api/v1/generation?id=<gen-id>`.

### 4.5 Streaming
- SSE with `data: {chat.completion.chunk}` lines, terminated by `data: [DONE]`.
- **Comment keep-alives `: OPENROUTER PROCESSING` arrive at any time.** Skip any line starting with `:`.
- **Deviation from OpenAI:** the final usage chunk (before `[DONE]`) has a NON-EMPTY `choices` array. It holds one choice with
  an empty delta that repeats `finish_reason`/`native_finish_reason`. As a result, `finish_reason` appears twice.
  Treat that chunk as accounting, not as a second terminal event.
```
: OPENROUTER PROCESSING

data: {"id":"gen-abc","object":"chat.completion.chunk","created":1,"model":"openai/gpt-4o","provider":"OpenAI","choices":[{"index":0,"delta":{"role":"assistant","content":"Hi"},"finish_reason":null}]}

data: {"id":"gen-abc",...,"choices":[{"index":0,"delta":{"content":"","role":"assistant"},"finish_reason":"stop","native_finish_reason":"stop"}]}

data: {"id":"gen-abc",...,"choices":[{"index":0,"delta":{"content":"","role":"assistant"},"finish_reason":"stop","native_finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":4,"total_tokens":14,"cost":0.00014}}

data: [DONE]
```
- Tool-call deltas use the OpenAI chunk shape (`delta.tool_calls[{index,id?,type?,function:{name?,arguments}}]`). OpenRouter's TS
  type shows the full `ToolCall` and does not document index semantics separately, so assume OpenAI semantics (UNCONFIRMED in detail).
- Cancellation: abort the connection. For supported providers this stops processing and billing.

### 4.6 Errors
- Before the stream starts: an HTTP status equal to `error.code`, with body
  `{"error":{"code":400,"message":"Invalid model specified","metadata":{…}}}`. **`code` is a NUMBER** (OpenAI's `code` is a string or null).
- Status codes:
  - 400 bad params
  - 401 bad key
  - 402 insufficient credits
  - 403 guardrail or moderation
  - 408 timeout
  - 429 rate limit
  - 502 provider down or bad response
  - 503 no provider matches routing
- Provider errors include `error.metadata.error_type`. Values include `rate_limit_exceeded`, `context_length_exceeded`,
  `provider_unavailable`, `provider_overloaded`, `timeout` and `server`. Also present: `metadata.provider_code`.
- Mid-stream (HTTP is already 200): a chunk with a top-level `error` plus a choice with `finish_reason:"error"`, after which the stream terminates:
  `data: {"id":"cmpl-abc","object":"chat.completion.chunk",...,"error":{"code":502,"message":"Provider disconnected unexpectedly"},"choices":[{"index":0,"delta":{"content":""},"finish_reason":"error"}]}`
- Non-streaming 200 with a provider error: `choices[0].error = {code, message, metadata}` and `finish_reason:"error"`.
  Check both `response.error` and `choices[0].error`.
- `Retry-After` (seconds) MAY be sent on 429, 503, and on 402 when `metadata.limit_source == "openrouter_in_flight_budget"`.

### 4.7 Models endpoint (capability discovery)
- `GET /api/v1/models`. Auth is optional.
- Query parameters:
  - `supported_parameters=tools,structured_outputs` filters the list.
  - `output_modalities=all` includes non-text models (the default is text-output models only).
  - `endpoints=/api/v1/chat/completions`
  - `offset`, `limit` (up to 1000), `sort`
- `GET /api/v1/models/user` (authenticated) returns only the models your key can reach.
- `GET /api/v1/models/{author}/{slug}/endpoints` gives per-provider detail.
- Model object fields seen live:
```
{ id, canonical_slug, name, created, description, context_length,
  architecture:{modality, input_modalities[], output_modalities[], tokenizer, instruct_type},
  pricing:{prompt, completion, web_search?, input_cache_read?, input_cache_write?, ...}  // strings, USD per token
  top_provider:{context_length, max_completion_tokens, is_moderated}, per_request_limits,
  supported_parameters:[...], default_parameters:{}, endpoints:["/api/v1/chat/completions", ...], links:{details}, ... }
```
- `supported_parameters` values seen across all models: frequency_penalty, include_reasoning, logit_bias, logprobs,
  max_completion_tokens, max_tokens, min_p, parallel_tool_calls, prediction, presence_penalty, reasoning,
  reasoning_effort, repetition_penalty, response_format, seed, stop, strict_tool_schemas, **structured_outputs**,
  temperature, **tool_choice**, **tools**, top_a, top_k, top_logprobs, top_p, verbosity, web_search_options.
- Derive capabilities as follows:
  - tools = `"tools" ∈ supported_parameters`
  - structured outputs = `"structured_outputs" ∈ supported_parameters` (`response_format` alone may mean only json_object)
- Live example: `anthropic/claude-fable-5.2` does NOT list `temperature`, which is consistent with Anthropic removing it (§5).
- Router models may have price `-1`. Do not sort naively.

---------------------------------------------------------------------------------------------------

## 5. Anthropic Messages API

### 5.1 Sources
- https://platform.claude.com/docs/en/build-with-claude/structured-outputs (status: stable)
- https://platform.claude.com/docs/en/build-with-claude/streaming
- https://platform.claude.com/docs/en/agents-and-tools/tool-use/handle-tool-calls
- https://platform.claude.com/docs/en/api/errors
- https://platform.claude.com/docs/en/api/versioning
- https://platform.claude.com/docs/en/api/migration-2026-10-21

### 5.2 Endpoint and headers
- Endpoint: `POST https://api.anthropic.com/v1/messages`
- Required headers:
  - `content-type: application/json`
  - `anthropic-version: <version>`
  - the API key
- **API versions:**
  - `2026-10-21` is current. It is the default in new SDK majors and in the docs examples.
  - `2023-06-01` is still accepted. The migration guide says to "keep that request on 2023-06-01" if it relies on removed params.
  - Breaking changes in 2026-10-21 for Messages:
    - `temperature`, `top_p` and `top_k` are REMOVED. Sending any of them returns 400 on every model.
    - A `document` block directly in an assistant message returns 400.
    - Non-empty `citations` on user text blocks returns 400.
  - On Bedrock, 2026-10-21 is only available for Claude 4.7 and later.
- **Auth:** `x-api-key: <key>` or `Authorization: Bearer <key>`. The API accepts either. New SDKs send Bearer.
  Proxies that read `x-api-key` (for example Cloudflare's `/anthropic/v1/messages`, see §3) need `x-api-key` set explicitly.
- Beta features: `anthropic-beta: <name>[,<name>]`.
- Response header `request-id` (`req_…`). Retry hints: `retry-after` (seconds) and `x-should-retry: true|false`.

### 5.3 Structured outputs (GA)
- The request field is **`output_config.format`** with `type: "json_schema"`. **No beta header is needed.**
  The old top-level `output_format` is deprecated and returns 400 unless you send the beta header `structured-outputs-2025-11-13`.
- The output is JSON in the response's `text` content block.
- Schema rules:
  - `additionalProperties: false` is required on objects.
  - Not supported: `oneOf`, `not`, recursion, numeric or length constraints, `minItems` other than 0 or 1.
  - Limits: at most 20 strict tools, 24 optional params, 16 union-typed params.
- Incompatible with citations and with assistant prefill.
- `stop_reason: "refusal"` or `"max_tokens"` may yield output that does not match the schema.
- Strict tool inputs: add `"strict": true` on a tool definition.
```json
{"model":"claude-opus-5-5","max_tokens":1024,
 "messages":[{"role":"user","content":"Extract: John (john@x.com)"}],
 "output_config":{"format":{"type":"json_schema","schema":{"type":"object",
   "properties":{"name":{"type":"string"},"email":{"type":"string"}},
   "required":["name","email"],"additionalProperties":false}}}}
```

### 5.4 Tool use shapes
- Tool definition: `{"name":"get_weather","description":"...","input_schema":{JSON Schema},"strict"?:true,"eager_input_streaming"?:true}`
- `tool_choice`: `{"type":"auto"}` (default), `{"type":"none"}`, `{"type":"any"}`, `{"type":"tool","name":"x"}`.
  **The newest models reject `any` and `tool`** with 400 `tool_choice: type "tool" and "any" are not supported for this model`.
  Affected models: Opus 5.5, Sonnet 5.5, Fable 5.1/5.2, Mythos 5.1/5.2. Use `auto` plus strict tools, or `output_config.format`.
- Assistant `tool_use` block: `{"type":"tool_use","id":"toolu_01…","name":"get_weather","input":{...}}`.
  The response has `stop_reason: "tool_use"`.
- Result goes in the next `user` message:
  `{"type":"tool_result","tool_use_id":"toolu_01…","content":"15 degrees" | [text|image|document|search_result blocks],"is_error"?:true}`.
  - `content` is optional.
  - `tool_result` blocks MUST come first in the user content array. Text may only follow them.
  - Results must immediately follow the assistant tool_use turn.
  - Every tool_use needs a result.
- Server tools (`server_tool_use`, `web_search_tool_result`, …) are run by the API. Do not send `is_error` for them.
- Other gotchas:
  - Prefill (a last assistant message) returns 400 on Claude 4.6 and later.
  - `thinking:{"type":"enabled"}` returns 400 on 4.7 and later (use `"adaptive"`).
  - Thinking cannot be disabled on Opus 5.5.

### 5.5 Streaming (SSE; set `"stream": true`)
- Named events (`event: <type>` plus `data: {"type":"<type>",...}`). There is no `[DONE]`. Order:
  1. `message_start` (`message` with empty `content`, `usage`)
  2. per block: `content_block_start` → N × `content_block_delta` → `content_block_stop`
  3. one or more `message_delta` (`delta.stop_reason`, `delta.stop_sequence`, `usage`)
  4. `message_stop`
- `ping` events may appear anywhere.
- `error` events may appear mid-stream. Unknown event types MUST be tolerated.
- **Usage in `message_delta` is CUMULATIVE.**
- Delta types:
  - `text_delta{text}`
  - `input_json_delta{partial_json}`: concatenate, then parse at `content_block_stop`. The first delta may be `""`.
  - `thinking_delta{thinking}`
  - `signature_delta{signature}`
  - Some blocks arrive whole with no deltas: `redacted_thinking`, server tool results, `fallback`.
```
event: message_start
data: {"type":"message_start","message":{"id":"msg_014p","type":"message","role":"assistant","model":"claude-opus-5","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":472,"output_tokens":2}}}

event: content_block_start
data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_01T1","name":"get_weather","input":{}}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"location\": \"San Fra"}}

event: content_block_stop
data: {"type":"content_block_stop","index":1}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"output_tokens":89}}

event: message_stop
data: {"type":"message_stop"}

event: error
data: {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}
```

### 5.6 Errors
- Body:
  `{"type":"error","error":{"type":"<error_type>","message":"…","details"?:{"error_code":"enforced_spend_limit_reached"}},"request_id":"req_…"}`
- Error types:
  - 400 `invalid_request_error` (also returned for spend limits)
  - 401 `authentication_error`
  - 402 `billing_error`
  - 403 `permission_error`
  - 404 `not_found_error`
  - 409 `conflict_error`
  - 413 `request_too_large`
  - 429 `rate_limit_error`
  - 500 `api_error`
  - 504 `timeout_error` (can also arrive on a 500)
  - 529 `overloaded_error` (a 503 may also carry `overloaded_error`)
- Retry rules:
  - If `x-should-retry` is present, follow it.
  - Otherwise SDKs retry 408, 409, 429 and ≥500, waiting `retry-after` seconds if present, else exponential backoff from 0.5 to 8 s.
  - A tier spend-cap 429 has NO `retry-after` and keeps failing. Check `error.details.error_code`.
- Whether 529 responses carry `retry-after`: not stated explicitly (UNCONFIRMED). The SDK rule "if the response has a
  retry-after header" applies generically.

---------------------------------------------------------------------------------------------------

## 6. OpenAI Chat Completions (generic "OpenAI-compatible")

### 6.1 Sources
- https://github.com/openai/openai-openapi (`openapi.json`, `info.version` 2.3.0, default branch commit 2026-12-16)
- Schemas used: `CreateChatCompletionRequest`, `ResponseFormatJsonSchema`, `ChatCompletionStreamOptions`,
  `ChatCompletionMessageToolCall`, `ChatCompletionMessageToolCallChunk`, `CreateChatCompletionStreamResponse`,
  `ChatCompletionStreamResponseDelta`, `ChatCompletionRequestToolMessage`, `CompletionUsage`, `Error`, `ErrorResponse`.

### 6.2 Request
- `POST https://api.openai.com/v1/chat/completions` with `Authorization: Bearer <key>` and `Content-Type: application/json`.
- Request properties include: model, messages, stream, stream_options, tools, tool_choice, parallel_tool_calls,
  response_format, max_completion_tokens, max_tokens (legacy), reasoning_effort, verbosity, seed, stop, n,
  temperature/top_p (at the top level, UNCONFIRMED via my property walk, but standard), logprobs, top_logprobs, user,
  store, service_tier, prediction, web_search_options, modalities, audio.
- `response_format`, one of:
  - `{"type":"text"}`
  - `{"type":"json_object"}`
  - `{"type":"json_schema","json_schema":{"name"!:string,"description"?:string,"schema"?:{…},"strict"?:bool|null}}`
- `tools[]`: `{"type":"function","function":{"name"!,"description"?,"parameters"?:{JSON Schema},"strict"?:bool}}`,
  or a custom tool (`CustomToolChatCompletions`).
- `tool_choice`: `"none"|"auto"|"required"` | `{"type":"function","function":{"name":"x"}}` | allowed_tools | custom.
- Assistant message: `{"role":"assistant","content":null|string|parts,"tool_calls":[{"id","type":"function","function":{"name","arguments":"<json string>"}}]}`
- Tool message: `{"role":"tool","tool_call_id"!:"call_…","content"!: string | [text parts]}`
- Roles: developer | system | user | assistant | tool.

### 6.3 Streaming
- SSE: `data: {chat.completion.chunk}` lines, ending with `data: [DONE]`.
- `stream_options: {"include_usage": true}`:
  - Adds one extra chunk before `[DONE]` with `"choices": []` (EMPTY) and the full `usage`.
  - All other chunks carry `"usage": null`.
  - If the stream is interrupted, this chunk may never arrive.
  - `stream_options.include_obfuscation` (default true) adds a random-padding `obfuscation` string field to chunks.
- Delta: `{role?, content?: string|null, refusal?: string|null, tool_calls?: [ToolCallChunk]}`
- ToolCallChunk: `{index!: int, id?: string, type?: "function", function?: {name?: string, arguments?: string}}`.
  The first chunk for an index carries `id` and `function.name`. Later chunks append `function.arguments` fragments.
  Accumulate by `index`.
- `finish_reason` values: `stop|length|tool_calls|content_filter|function_call|null`.
```
data: {"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"gpt-x","choices":[{"index":0,"delta":{"role":"assistant","content":null,"tool_calls":[{"index":0,"id":"call_abc","type":"function","function":{"name":"get_weather","arguments":""}}]},"finish_reason":null}]}

data: {"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"gpt-x","choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"location\":\"SF\"}"}}]},"finish_reason":null}]}

data: {"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"gpt-x","choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

data: {"id":"chatcmpl-1","object":"chat.completion.chunk","created":1,"model":"gpt-x","choices":[],"usage":{"prompt_tokens":20,"completion_tokens":10,"total_tokens":30}}

data: [DONE]
```
- `CompletionUsage`:
  `{prompt_tokens, completion_tokens, total_tokens, prompt_tokens_details?:{cached_tokens, audio_tokens, cache_write_tokens?, text_tokens?, image_tokens?}, completion_tokens_details?:{reasoning_tokens, audio_tokens, accepted_prediction_tokens, rejected_prediction_tokens, text_tokens?}}`

### 6.4 Errors
- `{"error":{"message":string,"type":string,"param":string|null,"code":string|null}}`. All four keys are required in the schema.
  The current schema also lists an optional `misalignment` object.
- The OpenAPI file does not specify how an error that occurs mid-stream is framed. UNCONFIRMED.

---------------------------------------------------------------------------------------------------

## 7. MCP Streamable HTTP (pinned latest revision 2026-07-28, plus legacy 2025-11-25)

### 7.1 Sources
- https://github.com/modelcontextprotocol/modelcontextprotocol/tree/2026-07-28/docs/specification/2026-07-28 :
  - `changelog.mdx`
  - `basic/transports/streamable-http.mdx`
  - `basic/versioning.mdx`
  - `server/discover.mdx`
  - `server/tools.mdx`
  - `basic/patterns/mrtr.mdx`
- Schema: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/2026-07-28/schema/2026-07-28/schema.ts
- Legacy: https://github.com/modelcontextprotocol/modelcontextprotocol/blob/main/docs/specification/2025-11-25/basic/transports.mdx
  and `…/2025-11-25/basic/lifecycle.mdx`
- Rendered: https://modelcontextprotocol.io/specification/2026-07-28/ (not fetched; same content)

### 7.2 Headline: 2026-07-28 removed the handshake and sessions
- **There is no `initialize` and no `notifications/initialized`** (SEP-2575). Every request carries its version and capabilities in
  `params._meta`. The keys are:
  - `"io.modelcontextprotocol/protocolVersion"` (required)
  - `"io.modelcontextprotocol/clientCapabilities"` (required; `{}` is allowed)
  - `"io.modelcontextprotocol/clientInfo"` (SHOULD; `{name, version}`)
  Servers SHOULD put `"io.modelcontextprotocol/serverInfo"` in each result's `_meta`.
- **There is no `Mcp-Session-Id`** (SEP-2567). There is no GET stream, no DELETE, and no `Last-Event-ID` resumability.
  Server-to-client requests (sampling, elicitation, roots) are replaced by MRTR: an `InputRequiredResult` followed by a client retry.
- New mandatory server RPC `server/discover`. Clients MAY call it first.
- All results carry `resultType: "complete" | "input_required"`. If it is absent (legacy server), treat it as `"complete"`.
- The `ping`, `logging/setLevel`, `resources/subscribe` and `resources/unsubscribe` methods are removed. `subscriptions/listen` replaces the GET stream.
- Error code renumbering: HeaderMismatch `-32020`, MissingRequiredClientCapability `-32021`, UnsupportedProtocolVersion `-32022`.

### 7.3 Modern (2026-07-28) client flow: call one tool
- Every message is a POST to the single MCP endpoint (for example `https://example.com/mcp`). Headers:
  - `Content-Type: application/json`
  - `Accept: application/json, text/event-stream` (MUST list both)
  - `MCP-Protocol-Version: 2026-07-28` (MUST match the `_meta` value, else 400 + `-32020`)
  - `Mcp-Method: tools/call` (REQUIRED on all requests)
  - `Mcp-Name: <tool name>` (REQUIRED for tools/call, resources/read and prompts/get)
  - `Authorization: Bearer …` (if the server uses OAuth)
  - Header values that are not plain ASCII use the form `=?base64?<b64 of UTF-8>?=`. The same encoding applies to `Mcp-Param-*`.
  - `Mcp-Param-{Name}`: clients MUST mirror the arguments whose inputSchema property has `"x-mcp-header":"Name"`.
    These must be primitive values (string, integer, bool) that are statically reachable through `properties` only.
    Invalid annotations mean the client excludes that tool.
- Request:
```json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_weather","arguments":{"location":"Seattle, WA"},
 "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28",
          "io.modelcontextprotocol/clientInfo":{"name":"ExampleClient","version":"1.0.0"},
          "io.modelcontextprotocol/clientCapabilities":{}}}}
```
- Response is EITHER `Content-Type: application/json` (one JSON-RPC response) OR `text/event-stream`. The client MUST support both.
  The SSE stream is scoped to this request:
  - zero or more `notifications/progress` / `notifications/message` events relating to this request
  - then the final JSON-RPC response, which SHOULD terminate the stream
  - The server MUST NOT send JSON-RPC requests on it.
  - Comment lines (`:`) may appear and must be ignored.
  - The SSE `event:` name is not specified in the text I read (UNCONFIRMED). Parse `data:` and ignore the event name.
- Result:
```json
{"jsonrpc":"2.0","id":1,"result":{"resultType":"complete",
  "content":[{"type":"text","text":"72°F, partly cloudy"}],
  "structuredContent":{"temperature":72,"conditions":"Partly cloudy"},
  "isError":false,
  "_meta":{"io.modelcontextprotocol/serverInfo":{"name":"ExampleServer","version":"1.0.0"}}}}
```
  - `CallToolResult { resultType, content: ContentBlock[] (required), structuredContent?: any JSON value, isError?: bool (default false), _meta? }`
  - ContentBlock types: `text{text}`, `image{data(base64), mimeType}`, `audio{data, mimeType}`, `resource_link{uri, name, …}`,
    and `resource{resource:{uri, mimeType?, text|blob}}`. All accept optional `annotations` and `_meta`.
  - A tool execution failure is a result with `isError: true`, which is visible to the LLM.
  - An unknown tool or malformed request is a JSON-RPC error, for example `{"code":-32602,"message":"Unknown tool: x"}`.
  - When an `outputSchema` exists, structuredContent MUST conform to it. A tool returning structured content SHOULD also return it serialized as a text block.
- MRTR (input required):
  - The result is `{"resultType":"input_required","inputRequests":{"<key>":{"method":"elicitation/create","params":{…}}},"requestState":"<opaque>"}`.
  - The client retries the SAME method with a NEW JSON-RPC id. It adds `params.inputResponses: {"<key>": {"action":"accept","content":{…}}}` and echoes `params.requestState`.
- Cancellation: close the SSE response stream. The server MUST treat that as cancellation. There is no `notifications/cancelled` over HTTP.
- Notifications POST gets `202 Accepted` with no body. Core 2026-07-28 defines no client→server notifications over HTTP.
- Errors:
  - Unknown method: `404` + JSON-RPC `-32601`.
  - Unsupported version: `400` plus
    `{"jsonrpc":"2.0","id":1,"error":{"code":-32022,"message":"Unsupported protocol version","data":{"supported":["2026-07-28","2025-11-25"],"requested":"1900-01-01"}}}`.
    Retry with a version from `supported`.
  - Invalid `Origin`: `403`.
- Optional `server/discover`:
  - Request: `{"jsonrpc":"2.0","id":"d1","method":"server/discover","params":{"_meta":{…same 3 keys…}}}`
  - Result: `{resultType:"complete", supportedVersions:[...], capabilities:{tools:{},…}, instructions?, ttlMs, cacheScope:"public"|"private", _meta:{serverInfo}}`
- `tools/list` results now REQUIRE `ttlMs` and `cacheScope` (CacheableResult). Tool order SHOULD be deterministic.

### 7.4 Legacy (2025-03-26 … 2025-11-25) flow, needed for most deployed servers
1. POST `initialize` with `Accept: application/json, text/event-stream`:
   `{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"c","version":"1.0.0"}}}`
   The response is JSON or SSE. The result is `{protocolVersion, capabilities:{tools:{listChanged?}…}, serverInfo:{name,version,…}, instructions?}`.
   The server may answer with a different protocolVersion. Disconnect if you do not support it.
   The response MAY carry the header `MCP-Session-Id: <id>`.
2. POST `{"jsonrpc":"2.0","method":"notifications/initialized"}`, which gets `202`.
   Send `MCP-Session-Id` (if one was issued) and `MCP-Protocol-Version: <negotiated>` on this request and every later one.
3. POST `tools/call` with `params: {name, arguments}`, no `_meta` keys required. The result is `{content:[…], structuredContent?, isError?}`
   with no `resultType`. On SSE the server MAY interleave server→client JSON-RPC requests (sampling or elicitation), which the client
   answers by POSTing JSON-RPC responses.
4. Session rules:
   - A `404` on a request with a session id means the session expired. Re-initialize.
   - A missing session id after one was issued gets `400`.
   - Optionally send `DELETE` with the session id to end the session.
   - Missing `MCP-Protocol-Version` is assumed to be `2025-03-26`.
   - SSE events may have ids and support `Last-Event-ID` resume.

### 7.5 Dual-era client strategy (spec-defined, `basic/versioning.mdx`)
- Send a modern request first.
- On `400`, inspect the body. If it holds a recognized modern JSON-RPC error (`-32022` with `data.supported`, `-32021`,
  `-32020`), the server is modern: fix the request or retry with a supported version.
- If the body is empty or not a modern error, fall back to `initialize` (legacy).
- Cache the era per origin.
- A modern-only server answers legacy GET or DELETE with `405`, ignores `Mcp-Session-Id`, and ignores `Last-Event-ID`.
