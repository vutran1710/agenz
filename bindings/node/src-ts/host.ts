// Layer 3: the host callback table of one agent, and the dispatcher the core calls it
// through (see src/bridge.rs for the protocol).
//
// Each call gets its own AbortController; the core sends `abort` for a call it cancels
// (step timeout, run cancellation, a failing sibling branch) and the controller aborts
// the call's `ctx.signal`. Callback results and throws travel back as a JSON envelope;
// the dispatcher never throws and never leaves a call unanswered.

import type * as Api from "../index.js";
import { fromChatResponse, toAskRequest, toChatRequest } from "./convert.js";
import { errorMessage } from "./errors.js";
import { native } from "./native.js";

class DeferSentinel {
  toString(): string {
    return "Defer";
  }
}

/**
 * The `Defer` sentinel: a frozen object compared by identity. (Not a symbol: TypeScript
 * widens a `unique symbol` returned from an async handler to `symbol`.) The global
 * registry keeps it identical across copies of the package.
 */
const registry = globalThis as { [key: symbol]: unknown };
const DEFER_KEY = Symbol.for("agenz.Defer");
export const Defer = (registry[DEFER_KEY] ??= Object.freeze(new DeferSentinel())) as Api.Defer;

/** `ask`: an ask to the person named by the call's `name` (`caller` for a plain `ask`). */
type Kind = "tool" | "handler" | "ask" | "llm";

interface WireContext {
  runId: string;
  step: string;
  branch: number | null;
  attempt: number;
  deadlineMs: number | null;
  traceparent: string | null;
}

interface CallMessage {
  op: "call";
  id: number;
  kind: Kind;
  name: string;
  payload: any;
  ctx: WireContext;
}

interface AbortMessage {
  op: "abort";
  id: number;
}

function makeContext(w: WireContext, signal: AbortSignal): Api.CallContext {
  const ctx: Api.CallContext = { runId: w.runId, step: w.step, attempt: w.attempt, signal };
  if (w.branch != null) ctx.branch = w.branch;
  if (w.deadlineMs != null) ctx.deadlineMs = w.deadlineMs;
  if (w.traceparent != null) ctx.traceparent = w.traceparent;
  return Object.freeze(ctx);
}

function deepFreeze<T>(v: T): T {
  if (v && typeof v === "object" && !Object.isFrozen(v)) {
    Object.freeze(v);
    for (const x of Object.values(v)) deepFreeze(x);
  }
  return v;
}

/** D-21: a read-only object of the state fields, then the run inputs of the same name. */
function stateView(payload: { state?: Record<string, Api.Json>; input?: Record<string, Api.Json> }): Api.StateView {
  return deepFreeze({ ...(payload?.input ?? {}), ...(payload?.state ?? {}) });
}

function ok(value: unknown): string {
  if (value === Defer) throw new TypeError("only ask handlers may return Defer");
  try {
    return JSON.stringify({ ok: true, value: value === undefined ? null : value });
  } catch (e) {
    throw new TypeError(`the result is not JSON-serializable: ${errorMessage(e)}`);
  }
}

const DEFERRED = JSON.stringify({ ok: true, defer: true });

function failure(e: unknown): string {
  const out: { ok: false; error: string; status?: number; retryAfterMs?: number } = { ok: false, error: errorMessage(e) };
  if (e && typeof e === "object") {
    const o = e as { status?: unknown; statusCode?: unknown; retryAfterMs?: unknown };
    const status = typeof o.status === "number" ? o.status : typeof o.statusCode === "number" ? o.statusCode : undefined;
    if (status !== undefined && Number.isInteger(status) && status > 0) out.status = status;
    if (typeof o.retryAfterMs === "number" && o.retryAfterMs >= 0) out.retryAfterMs = Math.round(o.retryAfterMs);
  }
  return JSON.stringify(out);
}

function cancelledReason(): Error {
  return new DOMException("cancelled by Agenz (step timeout, run cancellation or a failing branch)", "AbortError");
}

/** The callbacks registered on one agent. */
export class CallbackTable {
  readonly tools = new Map<string, Api.ToolFn>();
  readonly handlers = new Map<string, Api.StepFn>();
  /** Ask handlers, by the name of the person they answer for (`caller` or a `humans:` name). */
  readonly humans = new Map<string, Api.AskFn>();
  readonly llms = new Map<string, Api.LlmFn>();
  private readonly inflight = new Map<number, AbortController>();

  /** The registered names, for `NativeAgent.seal`. */
  registry(): string {
    return JSON.stringify({
      tools: [...this.tools.keys()],
      handlers: [...this.handlers.keys()],
      humans: [...this.humans.keys()],
      adapters: [...this.llms.keys()],
    });
  }

  /** Given to the addon; runs on the JavaScript thread. Never throws. */
  readonly dispatch = (message: string): void => {
    let m: CallMessage | AbortMessage;
    try {
      m = JSON.parse(message) as CallMessage | AbortMessage;
    } catch {
      return;
    }
    if (m.op === "abort") {
      this.inflight.get(m.id)?.abort(cancelledReason());
      return;
    }
    const call = m;
    const controller = new AbortController();
    this.inflight.set(call.id, controller);
    void this.invoke(call, controller.signal).then((envelope) => {
      this.inflight.delete(call.id);
      try {
        native.completeCall(call.id, envelope);
      } catch {
        // The addon is unloading; nobody waits for the answer.
      }
    });
  };

  private async invoke(m: CallMessage, signal: AbortSignal): Promise<string> {
    try {
      const ctx = makeContext(m.ctx, signal);
      switch (m.kind) {
        case "tool": {
          const fn = this.lookup(this.tools, "tool", m.name);
          return ok(await fn(m.payload, ctx));
        }
        case "handler": {
          const fn = this.lookup(this.handlers, "handler", m.name);
          return ok(await fn(stateView(m.payload), ctx));
        }
        case "ask": {
          const fn = this.lookup(this.humans, "ask handler", m.name);
          const answer = await fn(toAskRequest(m.payload), ctx);
          if (answer === Defer) return DEFERRED;
          if (answer === undefined) {
            throw new TypeError(`ask handler \`${m.name}\` returned undefined: return an answer or Defer`);
          }
          return ok(answer);
        }
        case "llm": {
          const fn = this.lookup(this.llms, "custom adapter", m.name);
          return ok(fromChatResponse(await fn(toChatRequest(m.payload), ctx)));
        }
        default:
          throw new TypeError(`unknown callback kind \`${String((m as { kind: unknown }).kind)}\``);
      }
    } catch (e) {
      return failure(e);
    }
  }

  private lookup<F>(table: Map<string, F>, what: string, name: string): F {
    const fn = table.get(name);
    if (!fn) throw new Error(`${what} \`${name}\` is not registered`);
    return fn;
  }
}
