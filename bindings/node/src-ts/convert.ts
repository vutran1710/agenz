// Layer 2: the core's JSON (snake_case wire shapes) to the public shapes (camelCase)
// and back. Only structural keys are renamed; data values pass through untouched.

import type * as Api from "../index.js";

type Obj = Record<string, any>;

function defined<T extends Obj>(o: T): T {
  for (const k of Object.keys(o)) if (o[k] === undefined) delete o[k];
  return o;
}

export function toUsage(w: Obj | null | undefined): Api.Usage {
  return defined({
    inputTokens: w?.input_tokens ?? 0,
    outputTokens: w?.output_tokens ?? 0,
    costUsd: w?.cost_usd ?? undefined,
  });
}

export function toRunResult(w: Obj): Api.RunResult {
  return defined({
    runId: w.run_id,
    agent: w.agent,
    status: w.status,
    output: w.output ?? undefined,
    partial: w.partial ?? undefined,
    pending: ((w.pending ?? []) as Obj[]).map(toAskRequest),
    error: w.error ?? undefined,
    meta: {
      steps: w.meta?.steps ?? 0,
      runs: w.meta?.runs ?? {},
      activeTimeMs: w.meta?.active_time_ms ?? 0,
      usage: toUsage(w.meta?.usage),
      stoppedBy: w.meta?.stopped_by ?? null,
    },
    outputMeta: w.output_meta ?? undefined,
  });
}

function toAskKind(w: Obj | null | undefined): Api.AskKind {
  return w?.type === "confirm" ? { type: "confirm", tool: w.tool, input: w.input ?? null } : { type: "ask" };
}

export function toAskRequest(w: Obj): Api.AskRequest {
  return defined({
    askId: w.ask_id,
    key: w.key,
    runId: w.run_id,
    step: w.step,
    to: w.to,
    kind: toAskKind(w.kind),
    question: w.question,
    choices: ((w.choices ?? []) as Obj[]).map((c) =>
      defined({ value: c.value, label: c.label, description: c.description ?? undefined, form: c.form ?? undefined }),
    ),
    pick: w.pick ?? "one",
    min: w.min ?? 0,
    max: w.max ?? undefined,
    allowOther: Boolean(w.allow_other),
    answerSchema: w.answer_schema ?? {},
    deadlineMs: w.deadline_ms ?? undefined,
  });
}

/** What a channel plugin's `say` receives. */
export function toSayRequest(w: Obj): Api.SayRequest {
  return defined({ key: w.key, runId: w.run_id, step: w.step, to: w.to, message: w.message, metadata: w.metadata ?? undefined, hook: w.hook });
}

/** A person as channel plugins see them (`PersonDecl::plugin_view`). The config is data: untouched. */
export function toPerson(w: Obj): Api.Person {
  return { name: w.name, channel: w.channel, config: w.config ?? null };
}

/** What a `run:` handler sees of the run (`StateView`). The values are data: untouched. */
export function toStateView(w: Obj | null | undefined): Api.StateView {
  return { state: w?.state ?? {}, input: w?.input ?? "", context: w?.context ?? {}, runId: w?.run_id ?? "" };
}

export function toEvent(w: Obj): Api.RunEvent {
  const base = { v: w.v, seq: w.seq, runId: w.run_id };
  const branch = w.branch ?? undefined;
  switch (w.type) {
    case "run_started":
      return { ...base, type: "run_started", agent: w.agent };
    case "step_started":
      return defined({ ...base, type: "step_started" as const, step: w.step, branch });
    case "token":
      return defined({ ...base, type: "token" as const, step: w.step, branch, text: w.text });
    case "tool_called":
      return defined({
        ...base,
        type: "tool_called" as const,
        step: w.step,
        branch,
        tool: w.tool,
        callId: w.call_id,
        input: w.input,
        output: w.output,
        error: w.error,
      });
    case "state_updated":
      return { ...base, type: "state_updated", field: w.field, value: w.value };
    case "ask_pending":
      return { ...base, type: "ask_pending", request: toAskRequest(w.request) };
    case "said":
      return defined({
        ...base,
        type: "said" as const,
        step: w.step,
        branch,
        to: w.to,
        message: w.message,
        metadata: w.metadata ?? undefined,
        hook: w.hook,
      });
    case "step_ended":
      return defined({
        ...base,
        type: "step_ended" as const,
        step: w.step,
        branch,
        durationMs: w.duration_ms,
        meta: w.meta ?? undefined,
      });
    case "run_ended":
      return { ...base, type: "run_ended", result: toRunResult(w.result) };
    default:
      // A newer core: pass unknown events through as they are.
      return { ...w, ...base } as unknown as Api.RunEvent;
  }
}

export function toDiagnostics(w: unknown): Api.Diagnostic[] {
  return Array.isArray(w) ? (w as Api.Diagnostic[]) : [];
}

export function toTestReport(w: Obj): Api.TestReport {
  return { name: w.name, file: w.file, outcome: w.outcome, failures: w.failures ?? [], durationMs: w.duration_ms ?? 0 };
}

// ------------------------------------------------------------- model calls

function toPart(w: Obj): Api.Part {
  switch (w.type) {
    case "tool_call":
      return { type: "tool_call", id: w.id, name: w.name, arguments: w.arguments };
    case "tool_result":
      return { type: "tool_result", callId: w.call_id, content: w.content, isError: Boolean(w.is_error) };
    default:
      return { type: "text", text: w.text ?? "" };
  }
}

function toMessage(w: Obj): Api.Message {
  return { role: w.role, parts: ((w.parts ?? []) as Obj[]).map(toPart) };
}

export function toChatRequest(w: Obj): Api.ChatRequest {
  return defined({
    model: w.model,
    messages: ((w.messages ?? []) as Obj[]).map(toMessage),
    tools: ((w.tools ?? []) as Obj[]).map((t) =>
      defined({ name: t.name, description: t.description ?? undefined, inputSchema: t.input_schema }),
    ),
    responseFormat: w.response_format ?? undefined,
    params: w.params ?? {},
    stream: Boolean(w.stream),
  });
}

function fromPart(p: Api.Part): Obj {
  switch (p.type) {
    case "tool_call":
      return { type: "tool_call", id: p.id, name: p.name, arguments: p.arguments ?? {} };
    case "tool_result":
      return { type: "tool_result", call_id: p.callId, content: p.content ?? null, is_error: Boolean(p.isError) };
    case "text":
      return { type: "text", text: p.text };
    default:
      throw new TypeError(`unknown message part type \`${(p as Obj).type}\``);
  }
}

/** A custom gateway's reply (a `ChatResponse` or a plain string) in the wire shape. */
export function fromChatResponse(r: Api.ChatResponse | string): Obj {
  const res: Api.ChatResponse =
    typeof r === "string" ? { message: { role: "assistant", parts: [{ type: "text", text: r }] } } : r;
  if (!res || typeof res !== "object" || !res.message || !Array.isArray(res.message.parts)) {
    throw new TypeError("a custom gateway must return a string or { message: { role, parts }, usage?, finish?, model? }");
  }
  const parts = res.message.parts.map(fromPart);
  const finish = res.finish ?? (parts.some((p) => p.type === "tool_call") ? "tool_calls" : "stop");
  return {
    message: { role: res.message.role ?? "assistant", parts },
    usage: res.usage
      ? defined({
          input_tokens: res.usage.inputTokens ?? 0,
          output_tokens: res.usage.outputTokens ?? 0,
          cost_usd: res.usage.costUsd ?? undefined,
        })
      : null,
    finish,
    model: res.model ?? null,
  };
}
