// Host callbacks with real JavaScript functions: tools, custom steps, ask handlers
// (answer shapes, Defer), parallel branches and custom model adapters.

import { describe, expect, test } from "vitest";

import type { Answer, AskRequest, CallContext, ChatRequest, ChatResponse, RunResult, StateView } from "../index.js";
import { files } from "./files.js";
import { sdk, sleep } from "./helpers.js";

const { agent, Defer } = sdk;

describe("tools", () => {
  type Lookup = (input: { invoice_id: string }) => unknown;
  type Receipt = (input: { amount: number }) => unknown;

  test.each<{ name: string; lookup: Lookup; receipt: Receipt }>([
    {
      name: "sync",
      lookup: ({ invoice_id }) => ({ amount: 40, status: `paid:${invoice_id}` }),
      receipt: ({ amount }) => `receipt for ${amount}`,
    },
    {
      name: "async",
      lookup: async ({ invoice_id }) => {
        await sleep(5);
        return { amount: 40, status: `paid:${invoice_id}` };
      },
      receipt: async ({ amount }) => `receipt for ${amount}`,
    },
    {
      name: "promise-returning",
      lookup: ({ invoice_id }) => Promise.resolve({ amount: 40, status: `paid:${invoice_id}` }),
      receipt: ({ amount }) => new Promise((r) => setTimeout(() => r(`receipt for ${amount}`), 5)),
    },
  ])("$name tools run and receive their context", async ({ lookup, receipt }) => {
    const seen: CallContext[] = [];
    const support = await agent(files.tools);
    support.tool("lookup_invoice", (input: { invoice_id: string }, ctx) => {
      seen.push(ctx);
      return lookup(input);
    });
    support.tool("make_receipt", (input: { amount: number }, ctx) => {
      seen.push(ctx);
      return receipt(input);
    });
    const before = Date.now();
    const r = await support.run({ invoice_id: "inv-1" });
    expect(r.status).toBe("completed");
    expect(r.output).toEqual({ invoice: { amount: 40, status: "paid:inv-1" }, receipt: "receipt for 40" });
    expect(r.pending).toEqual([]);
    expect(r.meta).toMatchObject({ steps: 2, visits: { fetch: 1, receipt: 1 }, stoppedBy: null });
    expect(seen.map((c) => c.step)).toEqual(["fetch", "receipt"]);
    for (const ctx of seen) {
      expect(ctx).toMatchObject({ runId: r.runId, attempt: 1 });
      expect(ctx.branch).toBeUndefined();
      expect(ctx.deadlineMs).toBeGreaterThan(before);
      expect(ctx.signal).toBeInstanceOf(AbortSignal);
      expect(ctx.signal.aborted).toBe(false);
      expect(Object.isFrozen(ctx)).toBe(true);
    }
  });

  test.each<{ name: string; lookup: () => unknown; kind: string; message: string }>([
    {
      name: "a throwing tool",
      lookup: () => {
        throw new Error("db down");
      },
      kind: "host",
      message: "db down",
    },
    { name: "a rejecting tool", lookup: () => Promise.reject(new Error("upstream timeout")), kind: "host", message: "upstream timeout" },
    {
      name: "a thrown string",
      lookup: () => {
        throw "plain string";
      },
      kind: "host",
      message: "plain string",
    },
    { name: "a result breaking the output contract", lookup: () => ({ amount: "lots" }), kind: "invalid_output", message: "lookup_invoice" },
    { name: "a result that is not JSON", lookup: () => ({ amount: 10n }), kind: "host", message: "not JSON-serializable" },
    { name: "Defer from a tool", lookup: () => Defer, kind: "host", message: "only ask handlers and channels may return Defer" },
  ])("$name fails the step ($kind)", async ({ lookup, kind, message }) => {
    const support = await agent(files.tools, { tools: { lookup_invoice: lookup, make_receipt: () => "x" } });
    const r = await support.run({ invoice_id: "inv-1" });
    expect(r.status).toBe("failed");
    expect(r.error).toMatchObject({ kind, step: "fetch" });
    expect(r.error?.message).toContain(message);
    expect(r.output).toBeUndefined();
  });
});

describe("custom steps", () => {
  const C = { id: "c1", tier: "gold" };

  test("handlers read a frozen view of state, then inputs (D-21)", async () => {
    const views: StateView[] = [];
    const support = await agent(files.handlers);
    support.step("load_customer", async (state) => {
      views.push(state);
      return { customer: { id: state.customer_id as string, tier: "gold" }, loads: 1 };
    });
    support.step("flag_customer", (state) => {
      views.push(state);
      return { flags: ["vip", (state.customer as { tier: string }).tier], loads: 2 };
    });
    const r = await support.run({ customer_id: "c1" });
    expect(r.output).toEqual({ customer: C, flags: ["gold", "vip"], loads: 3 });
    // Sets and sums start at their identity.
    expect(views[0]).toEqual({ customer_id: "c1", flags: [], loads: 0 });
    expect(views[1]).toEqual({ customer_id: "c1", customer: C, flags: [], loads: 1 });
    expect(Object.isFrozen(views[1])).toBe(true);
    expect(Object.isFrozen(views[1]!.customer)).toBe(true);
  });

  test.each<{ name: string; load: unknown; flag: unknown; output: Record<string, unknown> }>([
    {
      name: "an object of fields",
      load: { customer: C, loads: 1 },
      flag: { flags: ["vip", "gold"], loads: 2 },
      output: { customer: C, flags: ["gold", "vip"], loads: 3 },
    },
    {
      name: "a list of { field, value }",
      load: [{ field: "customer", value: C }],
      flag: [
        { field: "flags", value: "vip" },
        { field: "flags", value: "gold" },
      ],
      output: { customer: C, flags: ["gold", "vip"], loads: 0 },
    },
    {
      name: "{ writes: [...] }",
      load: { writes: [{ field: "customer", value: C }, { field: "loads", value: 5 }] },
      flag: null,
      output: { customer: C, flags: [], loads: 5 },
    },
    { name: "nothing (undefined)", load: { customer: C }, flag: undefined, output: { customer: C, flags: [], loads: 0 } },
  ])("writes as $name", async ({ load, flag, output }) => {
    const support = await agent(files.handlers, { handlers: { load_customer: () => load as never, flag_customer: () => flag as never } });
    const r = await support.run({ customer_id: "c1" });
    expect(r.status).toBe("completed");
    expect(r.output).toEqual(output);
  });

  test.each<{ name: string; load: () => unknown; kind: string; message?: string }>([
    { name: "a write that does not type-check", load: () => ({ customer: { id: "c1" } }), kind: "state" },
    { name: "a write to an undeclared field", load: () => ({ nope: 1 }), kind: "state", message: "nope" },
    { name: "a number", load: () => 3, kind: "host", message: "must be an object" },
    {
      name: "a throwing handler",
      load: () => {
        throw new Error("crm offline");
      },
      kind: "host",
      message: "crm offline",
    },
  ])("$name fails the step ($kind)", async ({ load, kind, message }) => {
    const support = await agent(files.handlers, { handlers: { load_customer: load as never, flag_customer: () => ({}) } });
    const r = await support.run({ customer_id: "c1" });
    expect(r.status).toBe("failed");
    expect(r.error).toMatchObject({ kind, step: "load" });
    if (message) expect(r.error?.message).toContain(message);
  });
});

// `files.refund` asks with a plain `ask(...)`: the caller answers, through a `caller`
// handler or through `resume`.
describe("ask handlers", () => {
  const input = { order_id: "o1", amount: 40 };

  test("a handler receives the AskRequest", async () => {
    const requests: AskRequest[] = [];
    const support = await agent(files.refund);
    support.ask("caller", (req, ctx) => {
      requests.push(req);
      expect(ctx.step).toBe("review");
      expect(ctx.deadlineMs).toBeUndefined();
      return "Approve";
    });
    const r = await support.run(input);
    expect(requests[0]).toMatchObject({
      askId: "review.on.ask",
      key: "review.on.ask",
      runId: r.runId,
      step: "review",
      to: "caller",
      question: "Refund 40 for order o1?",
      select: "one",
      min: 0,
      custom: false,
    });
    expect(requests[0]!.choices.map((c) => c.value)).toEqual(["Approve", "Partial", "Reject"]);
    expect(requests[0]!.choices[0]!.form).toBeUndefined();
    expect(requests[0]!.choices[1]!.form).toBeTypeOf("object");
    expect(requests[0]!.answerSchema).toBeTypeOf("object");
  });

  test("Defer pauses the run with the pending request", async () => {
    let calls = 0;
    const support = await agent(files.refund);
    support.ask("caller", async () => {
      calls++;
      return Defer;
    });
    const r = await support.run({ order_id: "o2", amount: 40 });
    expect(r.status).toBe("paused");
    expect(r.pending).toHaveLength(1);
    expect(r.pending[0]).toMatchObject({ key: "review.on.ask", question: "Refund 40 for order o2?", to: "caller" });
    expect(r.output).toBeUndefined();
    expect((await support.get(r.runId))?.status).toBe("paused");
    await support.resume(r.runId, { "review.on.ask": "Approve" });
    expect(calls).toBe(1);
  });

  const valid: { name: string; answer: Answer; output: Record<string, unknown> }[] = [
    { name: "a unit variant", answer: "Approve", output: { status: "approved", refunded: 40 } },
    { name: "a payload variant", answer: { Partial: { amount: 15 } }, output: { status: "partial", refunded: 15 } },
    { name: "a payload variant with a string field", answer: { Reject: { reason: "duplicate" } }, output: { status: "declined: duplicate", refunded: 0 } },
  ];
  const invalid: { name: string; answer: Answer }[] = [
    { name: "an unknown variant", answer: "Maybe" },
    { name: "a payload variant missing its field", answer: { Partial: {} } },
    { name: "a payload field of the wrong type", answer: { Partial: { amount: "lots" } } },
    { name: "a custom answer when custom is off", answer: { custom: "something else" } },
    { name: "a number", answer: 3 },
    { name: "null", answer: null },
  ];

  describe.each<{
    mode: string;
    answer: (answer: Answer) => Promise<RunResult>;
    rejects: (answer: Answer) => Promise<void>;
  }>([
    {
      mode: "answered by the caller's handler",
      answer: async (answer) => (await agent(files.refund, { humans: { caller: () => answer } })).run(input),
      rejects: async (answer) => {
        const r = await (await agent(files.refund, { humans: { caller: () => answer } })).run(input);
        expect(r.status).toBe("failed");
        expect(r.error).toMatchObject({ kind: "invalid_answer", step: "review" });
      },
    },
    {
      mode: "answered through resume",
      answer: async (answer) => {
        const support = await agent(files.refund);
        const paused = await support.run(input);
        expect(paused.status).toBe("paused");
        return support.resume(paused.runId, { "review.on.ask": answer });
      },
      rejects: async (answer) => {
        const support = await agent(files.refund);
        const paused = await support.run(input);
        await expect(support.resume(paused.runId, { "review.on.ask": answer })).rejects.toMatchObject({
          code: "InvalidAnswer",
          details: { key: "review.on.ask" },
        });
        expect((await support.get(paused.runId))?.status).toBe("paused");
      },
    },
  ])("$mode", ({ answer, rejects }) => {
    test.each(valid)("accepts $name", async ({ answer: a, output }) => {
      const r = await answer(a);
      expect(r.status).toBe("completed");
      expect(r.output).toEqual(output);
    });

    test.each(invalid)("rejects $name", async ({ answer: a }) => {
      await rejects(a);
    });
  });

  test.each<{ name: string; handler: () => unknown; message: string }>([
    {
      name: "throws",
      handler: () => {
        throw new Error("queue offline");
      },
      message: "queue offline",
    },
    { name: "rejects", handler: () => Promise.reject(new Error("queue full")), message: "queue full" },
    { name: "returns undefined", handler: () => undefined, message: "returned undefined" },
  ])("a handler that $name fails the run", async ({ handler, message }) => {
    const support = await agent(files.refund, { humans: { caller: handler as never } });
    const r = await support.run(input);
    expect(r.status).toBe("failed");
    expect(r.error).toMatchObject({ kind: "host", step: "review" });
    expect(r.error?.message).toContain(message);
  });
});

describe("parallel", () => {
  /** `triage` (declared under `humans:`) answers with `triage`. */
  function host(triage: () => unknown) {
    const calls = { lookup: 0, branches: new Set<number | undefined>() };
    const options = {
      tools: {
        lookup_customer: async ({ ticket_id }: { ticket_id: string }, ctx: CallContext) => {
          calls.lookup++;
          calls.branches.add(ctx.branch);
          await sleep(5);
          return { id: `cust-${ticket_id}`, tier: "gold" };
        },
        echo: ({ text }: { text: string }) => text,
      },
      handlers: {
        note_source: (_s: StateView, ctx: CallContext) => {
          calls.branches.add(ctx.branch);
          return { sources: [ctx.step === "note_crm" ? "crm" : "history"] };
        },
      },
      humans: { triage: triage as never },
    };
    return { calls, options };
  }

  test("branches run tools, handlers and ask handlers", async () => {
    const { calls, options } = host(() => "bug");
    const r = await (await agent(files.parallel, options)).run({ ticket_id: "t1" });
    expect(r.status).toBe("completed");
    expect(r.output).toEqual({ customer: { id: "cust-t1", tier: "gold" }, sources: ["crm", "history"], label: "bug" });
    expect([...calls.branches].sort()).toEqual([0, 1]);
  });

  test("an ask in one branch pauses only that branch", async () => {
    const { calls, options } = host(() => Defer);
    const support = await agent(files.parallel, options);
    const r = await support.run({ ticket_id: "t2" });
    expect(r.status).toBe("paused");
    expect(r.pending.map((p) => p.key)).toEqual(["labeling.input.text.ask#2"]);
    expect(r.pending[0]).toMatchObject({ branch: 2, to: "triage" });
    expect(calls.lookup).toBe(1);
    const r2 = await support.resume(r.runId, { "labeling.input.text.ask": "question" });
    expect(r2.status).toBe("completed");
    expect(r2.output).toMatchObject({ label: "question", sources: ["crm", "history"] });
    expect(calls.lookup).toBe(1);
  });
});

describe("custom model adapters", () => {
  test("support.llm receives the normalized request", async () => {
    const requests: ChatRequest[] = [];
    const contexts: CallContext[] = [];
    const support = await agent(files.llm);
    support.llm("company_llm_proxy", (req, ctx) => {
      requests.push(req);
      contexts.push(ctx);
      return "ok";
    });
    await support.run({ q: "hi" });
    expect(requests[0]).toMatchObject({ model: "house-model", tools: [], stream: expect.any(Boolean) });
    const parts = requests[0]!.messages.flatMap((m) => m.parts);
    expect(parts).toContainEqual({ type: "text", text: "Answer: hi" });
    expect(contexts[0]).toMatchObject({ step: "answer", attempt: 1 });
  });

  const text = (t: string): ChatResponse["message"] => ({ role: "assistant", parts: [{ type: "text", text: t }] });

  test.each<{ name: string; reply: ChatResponse | string; usage: Record<string, number> }>([
    { name: "a plain string", reply: "hello", usage: { inputTokens: 0, outputTokens: 0 } },
    { name: "a ChatResponse", reply: { message: text("hello") }, usage: { inputTokens: 0, outputTokens: 0 } },
    {
      name: "a ChatResponse with usage, finish and model",
      reply: { message: text("hello"), usage: { inputTokens: 3, outputTokens: 2, costUsd: 0.5 }, finish: "stop", model: "m-1" },
      usage: { inputTokens: 3, outputTokens: 2, costUsd: 0.5 },
    },
  ])("a reply as $name", async ({ reply, usage }) => {
    const support = await agent(files.llm, { llms: { company_llm_proxy: async () => reply } });
    const r = await support.run({ q: "x" });
    expect(r.status).toBe("completed");
    expect(r.output).toEqual({ result: "hello" });
    expect(r.meta.usage).toEqual(usage);
  });

  // The model allows one retry: thrown errors map like HTTP statuses.
  test.each<{ name: string; error: Record<string, unknown>; calls: number }>([
    { name: "status 400", error: { status: 400 }, calls: 1 },
    { name: "status 429", error: { status: 429, retryAfterMs: 1 }, calls: 2 },
    { name: "status 503", error: { statusCode: 503, retryAfterMs: 1 }, calls: 2 },
    { name: "no status (a connection error)", error: {}, calls: 2 },
  ])("a throw with $name fails after $calls call(s)", async ({ error, calls }) => {
    let n = 0;
    const support = await agent(files.llm, {
      llms: {
        company_llm_proxy: () => {
          n++;
          throw Object.assign(new Error("proxy said no"), error);
        },
      },
    });
    const r = await support.run({ q: "x" });
    expect(r.status).toBe("failed");
    expect(r.error).toMatchObject({ kind: "gateway", step: "answer" });
    expect(r.error?.message).toContain("proxy said no");
    expect(n).toBe(calls);
  });

  test("an invalid reply fails the step", async () => {
    const support = await agent(files.llm, { llms: { company_llm_proxy: () => ({ nope: 1 }) as never } });
    const r = await support.run({ q: "x" });
    expect(r.status).toBe("failed");
    expect(r.error?.message).toContain("custom adapter must return");
  });
});
