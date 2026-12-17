// Runs: cancellation (AbortSignal, cancel, stream exits, step timeouts), event
// streams, and checkpoints read through get/wait.

import * as path from "node:path";

import { describe, expect, test, vi } from "vitest";

import type { Agent, CallContext, RunEvent, RunResult } from "../index.js";
import { files, UNKNOWN_RUN } from "./files.js";
import { abortedOrLate, deferred, sdk, sleep, tempDir } from "./helpers.js";

const { agent, Defer } = sdk;

/** The answer that lets the paused `slowAfterAsk` run go on to its slow tool. */
const GO = { "wait.input.go.ask": "yes" };

/**
 * An agent whose slow tool waits for its signal; `running` resolves when the tool is
 * called. With `paused`, the agent asks first and the returned `runId` is the paused run;
 * the tool runs once it is resumed.
 */
async function slowAgent(paused: boolean) {
  const running = deferred<CallContext>();
  const seen: { outcome?: string; reason?: unknown } = {};
  const slow = async (_input: unknown, ctx: CallContext) => {
    running.resolve(ctx);
    seen.outcome = await abortedOrLate(ctx.signal, 10_000);
    seen.reason = ctx.signal.reason;
    return "late";
  };
  if (!paused) {
    const support = await agent(files.slowRun, { tools: { slow } });
    return { support, running: running.promise, seen, runId: undefined };
  }
  const support = await agent(files.slowAfterAsk, { tools: { slow }, hooks: { gate: () => Defer } });
  const r = await support.run();
  expect(r.status).toBe("paused");
  expect(r.pending.map((p) => p.key)).toEqual(Object.keys(GO));
  return { support, running: running.promise, seen, runId: r.runId };
}

/** The checkpoint stores, each in a fresh directory. */
const stores = () => [
  { name: "memory", checkpoints: undefined },
  { name: "sqlite", checkpoints: `sqlite://${path.join(tempDir(), "runs.db")}` },
];

describe("cancellation", () => {
  type Go = (a: Agent, running: Promise<CallContext>, pausedRunId: string) => Promise<RunResult>;

  test.each<{ name: string; paused: boolean; go: Go }>([
    {
      name: "run() with an AbortSignal",
      paused: false,
      go: async (a, running) => {
        const ac = new AbortController();
        const result = a.run({}, { signal: ac.signal });
        await running;
        ac.abort();
        return result;
      },
    },
    {
      name: "cancel(runId) during run()",
      paused: false,
      go: async (a, running) => {
        const result = a.run();
        const cancelled = await a.cancel((await running).runId);
        expect(cancelled).toEqual(await result);
        return result;
      },
    },
    {
      name: "stream() with an AbortSignal",
      paused: false,
      go: async (a, running) => {
        const ac = new AbortController();
        const result = a.stream({}, { signal: ac.signal }).result();
        await running;
        ac.abort();
        return result;
      },
    },
    {
      name: "stream.cancel()",
      paused: false,
      go: async (a, running) => {
        const s = a.stream();
        const result = s.result();
        await running;
        s.cancel();
        return result;
      },
    },
    {
      name: "breaking out of the stream",
      paused: false,
      go: async (a, running) => {
        const s = a.stream();
        for await (const ev of s) {
          if (ev.type === "step_started") {
            await running;
            break;
          }
        }
        // The loop exits once the run has stopped.
        return (await a.get(s.runId))!;
      },
    },
    {
      name: "resume() with an AbortSignal",
      paused: true,
      go: async (a, running, runId) => {
        const ac = new AbortController();
        const result = a.resume(runId, GO, { signal: ac.signal });
        await running;
        ac.abort();
        return result;
      },
    },
    {
      name: "cancel(runId) during resume()",
      paused: true,
      go: async (a, running, runId) => {
        const result = a.resume(runId, GO);
        await running;
        const cancelled = await a.cancel(runId);
        expect(cancelled).toEqual(await result);
        return result;
      },
    },
    {
      name: "streamResume() with an AbortSignal",
      paused: true,
      go: async (a, running, runId) => {
        const ac = new AbortController();
        const result = a.streamResume(runId, GO, { signal: ac.signal }).result();
        await running;
        ac.abort();
        return result;
      },
    },
    {
      name: "streamResume().cancel()",
      paused: true,
      go: async (a, running, runId) => {
        const s = a.streamResume(runId, GO);
        const result = s.result();
        await running;
        s.cancel();
        return result;
      },
    },
  ])("$name stops the run and aborts ctx.signal", async ({ paused, go }) => {
    const { support, running, seen, runId } = await slowAgent(paused);
    const started = Date.now();
    const r = await go(support, running, runId!);
    expect(r).toMatchObject({ status: "stopped", partial: {}, meta: { stoppedBy: "cancelled" } });
    expect(r.runId).toBe((await running).runId);
    if (runId) expect(r.runId).toBe(runId);
    expect(Date.now() - started).toBeLessThan(5_000);
    await vi.waitFor(() => expect(seen.outcome).toBe("aborted"));
    expect((seen.reason as Error).name).toBe("AbortError");
    expect(await support.get(r.runId)).toMatchObject({ status: "stopped", meta: { stoppedBy: "cancelled" } });
  });

  test.each<{ name: string; paused: boolean; go: (a: Agent, signal: AbortSignal, runId: string) => Promise<RunResult> }>([
    { name: "run()", paused: false, go: (a, signal) => a.run({}, { signal }) },
    { name: "stream()", paused: false, go: (a, signal) => a.stream({}, { signal }).result() },
    { name: "resume()", paused: true, go: (a, signal, runId) => a.resume(runId, GO, { signal }) },
    { name: "streamResume()", paused: true, go: (a, signal, runId) => a.streamResume(runId, GO, { signal }).result() },
  ])("$name with an already aborted signal stops before the tool runs", async ({ paused, go }) => {
    const { support, seen, runId } = await slowAgent(paused);
    const r = await go(support, AbortSignal.abort(), runId!);
    expect(r).toMatchObject({ status: "stopped", meta: { stoppedBy: "cancelled" } });
    expect(seen.outcome).toBeUndefined();
  });

  test("ctx.signal aborts when the engine times out a slow tool", async () => {
    let outcome: string | undefined;
    const support = await agent(files.slow, {
      tools: {
        slow: async (_input: unknown, ctx: CallContext) => {
          outcome = await abortedOrLate(ctx.signal, 10_000);
          return "slow";
        },
        fallback: () => "fallback",
      },
    });
    const started = Date.now();
    const r = await support.run();
    expect(r.status).toBe("completed");
    expect(r.output).toEqual({ out: "fallback" });
    expect(r.meta.visits).toEqual({ wait: 1, use_fallback: 1 });
    expect(Date.now() - started).toBeLessThan(5_000);
    await vi.waitFor(() => expect(outcome).toBe("aborted"));
  });

  test("cancel(runId) stops a paused run", async () => {
    const support = await agent(files.refund, { hooks: { review_queue: () => Defer } });
    const r = await support.run({ order_id: "o6", amount: 1 });
    const c = await support.cancel(r.runId);
    expect(c).toMatchObject({ status: "stopped", meta: { stoppedBy: "cancelled" } });
    await expect(support.resume(r.runId, { "review.on.ask": "Approve" })).rejects.toMatchObject({ code: "NotPaused" });
  });

  // A run in flight is cancelled through this agent object, checkpointed yet or not.
  const paid = { amount: 1, status: "paid" };
  test.each(
    stores().flatMap((store) => [
      { ...store, step: "fetch", partial: {} },
      { ...store, step: "receipt", partial: { invoice: paid } },
    ]),
  )("cancel(runId) during the $step step on $name returns the stopped result", async ({ checkpoints, step, partial }) => {
    const running = deferred<CallContext>();
    const slow = async (_input: unknown, ctx: CallContext) => {
      running.resolve(ctx);
      await abortedOrLate(ctx.signal, 10_000);
      return "late" as never;
    };
    const support = await agent(files.tools, {
      checkpoints,
      tools: { lookup_invoice: step === "fetch" ? slow : () => paid, make_receipt: step === "receipt" ? slow : () => "r" },
    });
    const result = support.run({ invoice_id: "i" });
    const ctx = await running.promise;
    expect(ctx.step).toBe(step);
    const cancelled = await support.cancel(ctx.runId);
    expect(cancelled).toMatchObject({ runId: ctx.runId, status: "stopped", partial, meta: { stoppedBy: "cancelled" } });
    expect(await result).toEqual(cancelled);
    expect(await support.get(ctx.runId)).toEqual(cancelled);
  });
});

describe("waiting for a run in flight", () => {
  test.each(stores())("wait(runId) during the first step on $name returns the final result", async ({ checkpoints }) => {
    const running = deferred<CallContext>();
    const gate = deferred<void>();
    const support = await agent(files.tools, {
      checkpoints,
      tools: {
        lookup_invoice: async (_input: unknown, ctx: CallContext) => {
          running.resolve(ctx);
          await gate.promise;
          return { amount: 2, status: "paid" };
        },
        make_receipt: () => "r",
      },
    });
    const result = support.run({ invoice_id: "i" });
    const { runId } = await running.promise;
    let settled = false;
    const waiting = support.wait(runId).finally(() => (settled = true));
    await sleep(30);
    expect(settled).toBe(false);
    gate.resolve();
    const done = await waiting;
    expect(done).toMatchObject({ runId, status: "completed", output: { invoice: { amount: 2, status: "paid" }, receipt: "r" } });
    expect(done).toEqual(await result);
  });
});

describe("streaming", () => {
  test("events arrive in order and end with run_ended", async () => {
    const support = await agent(files.tools, {
      tools: { lookup_invoice: () => ({ amount: 40, status: "paid" }), make_receipt: () => "r" },
    });
    const stream = support.stream({ invoice_id: "inv-9" });
    const events: RunEvent[] = [];
    for await (const ev of stream) events.push(ev);
    const step = ["step_started", "tool_called", "state_updated", "step_ended"];
    expect(events.map((e) => e.type)).toEqual(["run_started", ...step, ...step, "run_ended"]);
    expect(events.map((e) => e.seq)).toEqual(events.map((_, i) => i));
    expect(new Set(events.map((e) => e.runId))).toEqual(new Set([stream.runId]));
    expect(events.every((e) => e.v === 1)).toBe(true);
    expect(events[0]).toMatchObject({ type: "run_started", agent: "invoices" });
    expect(events[2]).toMatchObject({
      type: "tool_called",
      step: "fetch",
      tool: "lookup_invoice",
      input: { invoice_id: "inv-9" },
      output: { amount: 40, status: "paid" },
    });
    expect(events[3]).toMatchObject({ type: "state_updated", field: "invoice", value: { amount: 40, status: "paid" } });
    expect(events[4]).toMatchObject({ type: "step_ended", step: "fetch", durationMs: expect.any(Number) });
    const last = events.at(-1)!;
    expect(last.type === "run_ended" && last.result.status).toBe("completed");
    expect(await stream.result()).toEqual(last.type === "run_ended" && last.result);
  });

  test("ask_pending is streamed and streamResume finishes the run", async () => {
    const support = await agent(files.refund, { hooks: { review_queue: () => Defer } });
    const events: RunEvent[] = [];
    const stream = support.stream({ order_id: "o7", amount: 5 });
    for await (const ev of stream) events.push(ev);
    const pending = events.find((e) => e.type === "ask_pending");
    expect(pending?.type === "ask_pending" && pending.request.key).toBe("review.on.ask");
    const resumed = support.streamResume(stream.runId, { "review.on.ask": "Approve" });
    const types: string[] = [];
    for await (const ev of resumed) types.push(ev.type);
    expect(types.at(-1)).toBe("run_ended");
    expect(await resumed.result()).toMatchObject({ status: "completed", output: { status: "approved", refunded: 5 } });
  });

  test("a stream that cannot start throws when iterated", async () => {
    const support = await agent(files.refund, { hooks: { review_queue: () => Defer } });
    const s = support.streamResume(UNKNOWN_RUN, { "review.on.ask": "Approve" });
    await expect(s.next()).rejects.toMatchObject({ code: "UnknownRun" });
  });
});

describe("checkpoints, get and wait", () => {
  test("a sqlite run resumes in a second agent object", async () => {
    const uri = `sqlite://${path.join(tempDir(), "runs.db")}`;
    const first = await agent(files.refund, { checkpoints: uri, hooks: { review_queue: () => Defer } });
    const r = await first.run({ order_id: "o9", amount: 12 });
    expect(r.status).toBe("paused");

    const second = await agent(files.refund, { checkpoints: uri, hooks: { review_queue: () => Defer } });
    expect((await second.get(r.runId))?.status).toBe("paused");
    const r2 = await second.resume(r.runId, { "review.on.ask": { Partial: { amount: 6 } } });
    expect(r2.status).toBe("completed");

    // A third object with nothing registered can still collect the result.
    const third = await agent(files.refund, { checkpoints: uri });
    expect(third.sealed).toBe(false);
    expect((await third.wait(r.runId, { timeoutMs: 1_000 }))?.output).toEqual({ status: "partial", refunded: 6 });
    expect((await first.get(r.runId))?.status).toBe("completed");
  });

  test("wait returns the paused result at its timeout, then the terminal one", async () => {
    const support = await agent(files.refund, { pollIntervalMs: 20, hooks: { review_queue: () => Defer } });
    const paused = await support.run({ order_id: "o10", amount: 3 });
    const started = Date.now();
    expect((await support.wait(paused.runId, { timeoutMs: 100 }))?.status).toBe("paused");
    expect(Date.now() - started).toBeGreaterThanOrEqual(90);
    const waiting = support.wait(paused.runId);
    await sleep(30);
    const done = await support.resume(paused.runId, { "review.on.ask": "Approve" });
    expect(await waiting).toEqual(done);
    expect(await support.get(done.runId)).toEqual(done);
  });

  test.each<{ name: string; call: (a: Agent, runId: string) => Promise<RunResult | null> }>([
    { name: "get", call: (a, id) => a.get(id) },
    { name: "wait", call: (a, id) => a.wait(id, { timeoutMs: 50 }) },
  ])("$name of an unknown run is null", async ({ call }) => {
    const support = await agent(files.refund);
    expect(await call(support, UNKNOWN_RUN)).toBeNull();
  });
});
