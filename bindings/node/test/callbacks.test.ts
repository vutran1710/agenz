// Host callbacks with real JavaScript functions: tools, `run:` handlers, person handlers
// (answer shapes, Defer, confirmations), parallel branches and custom gateways.

import { describe, expect, test } from "vitest";

import type { Answer, AskRequest, CallContext, ChatRequest, ChatResponse, PersonFn, RunResult, StateView, ToolOptions } from "../index.js";
import { files } from "./files.js";
import { sdk, sleep, writeAgent } from "./helpers.js";

const { agent, Defer } = sdk;

describe("tools", () => {
  type Lookup = (input: { invoice_id: string }) => unknown;
  type Receipt = (input: { amount: number }) => unknown;

  test.each<{ name: string; lookup: Lookup; receipt: Receipt }>([
    {
      name: "sync",
      lookup: ({ invoice_id }) => ({ amount: 40, id: invoice_id }),
      receipt: ({ amount }) => `receipt for ${amount}`,
    },
    {
      name: "async",
      lookup: async ({ invoice_id }) => {
        await sleep(5);
        return { amount: 40, id: invoice_id };
      },
      receipt: async ({ amount }) => `receipt for ${amount}`,
    },
    {
      name: "promise-returning",
      lookup: ({ invoice_id }) => Promise.resolve({ amount: 40, id: invoice_id }),
      receipt: ({ amount }) => new Promise((r) => setTimeout(() => r(`receipt for ${amount}`), 5)),
    },
  ])("$name tools run and receive their input and context", async ({ lookup, receipt }) => {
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
    const r = await support.run("inv-1");
    expect(r.status).toBe("completed");
    // The output is the last step's result: here a `return` step's.
    expect(r.output).toEqual({ invoice: { amount: 40, id: "inv-1" }, receipt: "receipt for 40" });
    expect(r.pending).toEqual([]);
    expect(r.meta).toMatchObject({ steps: 3, runs: { invoice: 1, receipt: 1, done: 1 }, stoppedBy: null });
    expect(seen.map((c) => c.step)).toEqual(["invoice", "receipt"]);
    for (const ctx of seen) {
      expect(ctx).toMatchObject({ runId: r.runId, attempt: 1 });
      expect(ctx.branch).toBeUndefined();
      expect(ctx.deadlineMs).toBeGreaterThan(before);
      expect(ctx.signal).toBeInstanceOf(AbortSignal);
      expect(ctx.signal.aborted).toBe(false);
      expect(Object.isFrozen(ctx)).toBe(true);
    }
  });

  test.each<{ name: string; lookup: () => unknown; kind: string; step: string; message: string }>([
    {
      name: "a throwing tool",
      lookup: () => {
        throw new Error("db down");
      },
      kind: "host",
      step: "invoice",
      message: "tool `lookup_invoice`: db down",
    },
    {
      name: "a rejecting tool",
      lookup: () => Promise.reject(new Error("upstream timeout")),
      kind: "host",
      step: "invoice",
      message: "upstream timeout",
    },
    {
      name: "a thrown string",
      lookup: () => {
        throw "plain string";
      },
      kind: "host",
      step: "invoice",
      message: "plain string",
    },
    {
      name: "a result without a path the next step reads (D-68)",
      lookup: () => ({ id: "inv-1" }),
      kind: "eval",
      step: "receipt",
      message: "$invoice.amount",
    },
    { name: "a result that is not JSON", lookup: () => ({ amount: 10n }), kind: "host", step: "invoice", message: "not JSON-serializable" },
    {
      name: "Defer from a tool",
      lookup: () => Defer,
      kind: "host",
      step: "invoice",
      message: "only person handlers and channels may return Defer",
    },
  ])("$name fails the step ($kind)", async ({ lookup, kind, step, message }) => {
    const support = await agent(files.tools, { tools: { lookup_invoice: lookup, make_receipt: () => "x" } });
    const r = await support.run("inv-1");
    expect(r.status).toBe("failed");
    expect(r.error).toMatchObject({ kind, step });
    expect(r.error?.message).toContain(message);
    expect(r.output).toBeUndefined();
  });

  test("a tool registered with a description and input schema runs", async () => {
    const support = await agent(files.llmTools);
    support
      .tool("lookup_invoice", ({ id }: { id: string }) => ({ id, amount: 3 }), {
        description: "Find an invoice by id",
        inputSchema: { type: "object", properties: { id: { type: "string" } }, required: ["id"] },
      })
      .llm("internal", (req) =>
        req.messages.some((m) => m.role === "tool")
          ? "found it"
          : { message: { role: "assistant", parts: [{ type: "tool_call", id: "c1", name: "lookup_invoice", arguments: { id: "i9" } }] } },
      );
    expect(await support.run("where is i9?")).toMatchObject({ status: "completed", output: "found it" });
  });
});

describe("run: handlers", () => {
  test("a handler gets the step's with: value and a frozen view of the run", async () => {
    const seen: { input: unknown; state: StateView; ctx: CallContext }[] = [];
    const support = await agent(files.handlers);
    support.handler("load_customer", async (input: { id: string; query: string }, state, ctx) => {
      seen.push({ input, state, ctx });
      return { id: input.id, tier: "gold" };
    });
    support.handler("flag_customer", (input, state, ctx) => {
      seen.push({ input, state, ctx });
      return ["vip", (state.state.customer as { tier: string }).tier];
    });
    const r = await support.run("hi", { context: { customer_id: "c1" } });
    expect(r.status).toBe("completed");
    // The handler's return value is the step's result; the last one is the output.
    expect(r.output).toEqual(["vip", "gold"]);
    expect(seen.map((s) => s.ctx.step)).toEqual(["customer", "flags"]);
    // `with: { id: $context.customer_id, query: $input }`; no `with:` gives `{}`.
    expect(seen.map((s) => s.input)).toEqual([{ id: "c1", query: "hi" }, {}]);
    expect(seen[0]!.state).toEqual({ state: {}, input: "hi", context: { customer_id: "c1" }, runId: r.runId });
    expect(seen[1]!.state).toEqual({ state: { customer: { id: "c1", tier: "gold" } }, input: "hi", context: { customer_id: "c1" }, runId: r.runId });
    for (const { state } of seen) {
      expect(Object.isFrozen(state)).toBe(true);
      expect(Object.isFrozen(state.context)).toBe(true);
    }
    expect(Object.isFrozen(seen[1]!.state.state.customer)).toBe(true);
  });

  test.each<{ name: string; result: unknown; output: unknown }>([
    { name: "a record", result: { flagged: true }, output: { flagged: true } },
    { name: "a list", result: ["vip"], output: ["vip"] },
    { name: "text", result: "vip", output: "vip" },
    { name: "a number", result: 3, output: 3 },
    { name: "null", result: null, output: undefined },
    { name: "undefined (saved as null)", result: undefined, output: undefined },
  ])("a handler may return $name", async ({ result, output }) => {
    const support = await agent(files.handlers, { handlers: { load_customer: () => ({ tier: "gold" }), flag_customer: () => result } });
    const r = await support.run("hi");
    expect(r.status).toBe("completed");
    expect(r.output).toEqual(output);
  });

  test.each<{ name: string; load: () => unknown; message: string }>([
    {
      name: "a throwing handler",
      load: () => {
        throw new Error("crm offline");
      },
      message: "handler `load_customer`: crm offline",
    },
    { name: "a rejecting handler", load: () => Promise.reject(new Error("crm busy")), message: "crm busy" },
    { name: "Defer from a handler", load: () => Defer, message: "only person handlers and channels may return Defer" },
  ])("$name fails the step (host)", async ({ load, message }) => {
    const support = await agent(files.handlers, { handlers: { load_customer: load, flag_customer: () => ({}) } });
    const r = await support.run("hi");
    expect(r.status).toBe("failed");
    expect(r.error).toMatchObject({ kind: "host", step: "customer" });
    expect(r.error?.message).toContain(message);
  });
});

// `files.refund` asks the implicit `user` (no `ask:` block): a `user` handler answers,
// or the run pauses until `resume` answers `review`.
describe("person handlers", () => {
  const context = { amount: 40 };

  test("a handler receives the AskRequest", async () => {
    const requests: AskRequest[] = [];
    const support = await agent(files.refund);
    support.person("user", (req, ctx) => {
      requests.push(req);
      expect(ctx.step).toBe("review");
      return "approve";
    });
    const r = await support.run("o1", { context });
    expect(r).toMatchObject({ status: "completed", output: { status: "approved", refunded: 40 } });
    expect(requests).toHaveLength(1);
    expect(requests[0]).toMatchObject({
      askId: "review",
      key: "review",
      runId: r.runId,
      step: "review",
      to: "user",
      kind: { type: "ask" },
      question: "Refund 40 for order o1?",
      pick: "one",
      allowOther: false,
    });
    const choices = requests[0]!.choices;
    expect(choices.map((c) => c.value)).toEqual(["approve", "partial", "reject"]);
    expect(choices[0]!.form).toBeUndefined();
    expect(choices[1]!.form).toMatchObject({ properties: { amount: { type: "number" } } });
    expect(requests[0]!.answerSchema).toBeTypeOf("object");
    expect(requests[0]!.deadlineMs).toBeUndefined();
  });

  test("Defer pauses the run with the pending request", async () => {
    let calls = 0;
    const support = await agent(files.refund);
    support.person("user", async () => {
      calls++;
      return Defer;
    });
    const r = await support.run("o2", { context });
    expect(r.status).toBe("paused");
    expect(r.pending).toHaveLength(1);
    expect(r.pending[0]).toMatchObject({ key: "review", question: "Refund 40 for order o2?", to: "user" });
    expect(r.output).toBeUndefined();
    expect((await support.get(r.runId))?.status).toBe("paused");
    expect(await support.resume(r.runId, { review: "approve" })).toMatchObject({ status: "completed" });
    expect(calls).toBe(1);
  });

  const valid: { name: string; answer: Answer; output: Record<string, unknown> }[] = [
    { name: "a choice", answer: "approve", output: { status: "approved", refunded: 40 } },
    { name: "a choice with fields", answer: { partial: { amount: 15 } }, output: { status: "partial", refunded: 15 } },
    { name: "a choice with a text field", answer: { reject: { reason: "duplicate" } }, output: { status: "declined: duplicate", refunded: 0 } },
  ];
  const invalid: { name: string; answer: Answer }[] = [
    { name: "an unknown choice", answer: "maybe" },
    { name: "a choice missing its field", answer: { partial: {} } },
    { name: "a field of the wrong type", answer: { partial: { amount: "lots" } } },
    { name: "free text when allowOther is off", answer: { other: "something else" } },
    { name: "a number", answer: 3 },
    { name: "null", answer: null },
  ];

  describe.each<{
    mode: string;
    answer: (answer: Answer) => Promise<RunResult>;
    rejects: (answer: Answer) => Promise<void>;
  }>([
    {
      mode: "answered by the user's handler",
      answer: async (answer) => (await agent(files.refund, { people: { user: () => answer } })).run("o1", { context }),
      rejects: async (answer) => {
        const r = await (await agent(files.refund, { people: { user: () => answer } })).run("o1", { context });
        expect(r.status).toBe("failed");
        expect(r.error).toMatchObject({ kind: "invalid_answer", step: "review" });
      },
    },
    {
      mode: "answered through resume",
      answer: async (answer) => {
        const support = await agent(files.refund);
        const paused = await support.run("o1", { context });
        expect(paused.status).toBe("paused");
        return support.resume(paused.runId, { review: answer });
      },
      rejects: async (answer) => {
        const support = await agent(files.refund);
        const paused = await support.run("o1", { context });
        await expect(support.resume(paused.runId, { review: answer })).rejects.toMatchObject({
          code: "InvalidAnswer",
          details: { key: "review" },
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
  ])("a handler that $name fails the step", async ({ handler, message }) => {
    const support = await agent(files.refund, { people: { user: handler as never } });
    const r = await support.run("o1", { context });
    expect(r.status).toBe("failed");
    expect(r.error).toMatchObject({ kind: "host", step: "review" });
    expect(r.error?.message).toContain(message);
  });
});

// `files.confirm`: `issue_refund` has `confirm: admin`, and `admin` is declared `{}`.
describe("tool confirmations", () => {
  test("the handler is asked before the call, with the tool and its input", async () => {
    const requests: AskRequest[] = [];
    const support = await agent(files.confirm, {
      tools: { issue_refund: (input: unknown) => ({ refunded: input }) },
      people: {
        admin: (req) => {
          requests.push(req);
          return "yes";
        },
      },
    });
    const r = await support.run("o1", { context: { amount: 5 } });
    expect(r).toMatchObject({ status: "completed", output: { refund: { refunded: { order: "o1", amount: 5 } } } });
    expect(requests).toHaveLength(1);
    expect(requests[0]).toMatchObject({
      key: "refund.confirm",
      step: "refund",
      to: "admin",
      kind: { type: "confirm", tool: "issue_refund", input: { order: "o1", amount: 5 } },
    });
    expect(requests[0]!.choices.map((c) => c.value)).toEqual(["yes", "no"]);
  });

  test.each<{ name: string; answer: Answer; calls: number; refund: unknown }>([
    { name: "yes makes the call", answer: "yes", calls: 1, refund: { ok: true } },
    { name: "true makes the call", answer: true, calls: 1, refund: { ok: true } },
    { name: "no skips it, and says it was declined", answer: "no", calls: 0, refund: { declined: true, by: "admin" } },
  ])("$name", async ({ answer, calls, refund }) => {
    let n = 0;
    const support = await agent(files.confirm, {
      tools: {
        issue_refund: () => {
          n++;
          return { ok: true };
        },
      },
      people: { admin: () => answer },
    });
    expect(await support.run("o1", { context: { amount: 5 } })).toMatchObject({ status: "completed", output: { refund } });
    expect(n).toBe(calls);
  });
});

describe("parallel", () => {
  /** `triage` (declared `pause`) answers with `triage`. */
  function host(triage: () => ReturnType<PersonFn>) {
    const calls = { lookup: 0, branches: new Map<string, number | undefined>() };
    const options = {
      tools: {
        lookup_customer: async ({ ticket_id }: { ticket_id: string }, ctx: CallContext) => {
          calls.lookup++;
          calls.branches.set(ctx.step, ctx.branch);
          await sleep(5);
          return { id: `cust-${ticket_id}` };
        },
      },
      handlers: {
        load_ticket: () => ({ ok: true }),
        note_source: ({ source }: { source: string }, _state: StateView, ctx: CallContext) => {
          calls.branches.set(ctx.step, ctx.branch);
          return source;
        },
      },
      people: {
        triage: (_req: AskRequest, ctx: CallContext) => {
          calls.branches.set(ctx.step, ctx.branch);
          return triage();
        },
      },
    };
    return { calls, options };
  }

  test("branches run tools, handlers and person handlers", async () => {
    const { calls, options } = host(() => "bug");
    const r = await (await agent(files.parallel, options)).run("t1");
    expect(r.status).toBe("completed");
    // Writes from branches merge in branch order.
    expect(r.output).toEqual({ customer: { id: "cust-t1" }, sources: ["crm", "history"], label: "bug" });
    const b = calls.branches;
    expect([...b.keys()].sort()).toEqual(["customer", "history", "label", "note_crm"]);
    // A branch keeps its index along its chain; the three branches have their own.
    expect(b.get("note_crm")).toBe(b.get("customer"));
    expect(new Set([b.get("customer"), b.get("history"), b.get("label")]).size).toBe(3);
    for (const v of b.values()) expect(v).toBeTypeOf("number");
  });

  test("an ask in one branch pauses only that branch", async () => {
    const { calls, options } = host(() => Defer);
    const support = await agent(files.parallel, options);
    const r = await support.run("t2");
    expect(r.status).toBe("paused");
    expect(r.pending.map((p) => p.key)).toEqual(["label"]);
    expect(r.pending[0]).toMatchObject({ to: "triage", step: "label" });
    // The other branches ran to the join.
    expect(r.meta.runs).toMatchObject({ customer: 1, note_crm: 1, history: 1 });
    expect(calls.lookup).toBe(1);
    const r2 = await support.resume(r.runId, { label: "question" });
    expect(r2.status).toBe("completed");
    expect(r2.output).toMatchObject({ label: "question", sources: ["crm", "history"] });
    expect(calls.lookup).toBe(1);
  });
});

describe("custom gateways", () => {
  test("llm(gateway, fn) receives the normalized request", async () => {
    const requests: ChatRequest[] = [];
    const contexts: CallContext[] = [];
    const support = await agent(files.llm);
    support.llm("internal", (req, ctx) => {
      requests.push(req);
      contexts.push(ctx);
      return "ok";
    });
    await support.run("hi");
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
    const support = await agent(files.llm, { llms: { internal: async () => reply } });
    const r = await support.run("x");
    expect(r.status).toBe("completed");
    // A prompt step without `returns:` gives text.
    expect(r.output).toBe("hello");
    expect(r.meta.usage).toEqual(usage);
  });

  // The model rates its answer on a last line, which never reaches the output.
  test.each([
    { name: "rated", reply: "Done.\nconfidence: 0.7", confidence: 0.7 },
    { name: "unrated", reply: "Done.", confidence: 0.5 },
  ])("outputMeta: $name", async ({ reply, confidence }) => {
    const support = await agent(files.llm, { llms: { internal: async () => reply } });
    const ended: number[] = [];
    const s = support.stream("x");
    for await (const e of s) {
      if (e.type === "step_ended" && e.meta) ended.push(e.meta.confidence);
    }
    const r = await s.result();
    expect(r.output).toBe("Done.");
    expect(r.outputMeta).toEqual({ confidence });
    expect(ended).toEqual([confidence]);
  });

  // What the model is told about a tool: the file's `description:` and `input:` win, and
  // what the app registers fills whichever the file leaves out.
  const fileSchema = {
    type: "object",
    properties: { invoice_id: { type: "string" } },
    required: ["invoice_id"],
    additionalProperties: false,
  };
  const codeSchema = { type: "object", properties: { id: { type: "integer" } } };
  const fromApp = { description: "From the app", inputSchema: codeSchema };
  test.each<{ name: string; inFile: string; inCode?: ToolOptions; description?: string; schema: object }>([
    { name: "neither", inFile: " {}", schema: { type: "object" } },
    { name: "only the app", inFile: " {}", inCode: fromApp, description: "From the app", schema: codeSchema },
    { name: "the file's description", inFile: "\n    description: Find an invoice", inCode: fromApp, description: "Find an invoice", schema: codeSchema },
    { name: "the file's input", inFile: "\n    input: InvoiceLookup", inCode: fromApp, description: "From the app", schema: fileSchema },
    {
      name: "both from the file",
      inFile: "\n    description: Find an invoice\n    input: InvoiceLookup",
      inCode: fromApp,
      description: "Find an invoice",
      schema: fileSchema,
    },
  ])("the model sees the tool as described by $name", async ({ name, inFile, inCode, description, schema }) => {
    const file = writeAgent(
      `tool-spec-${name.replace(/\W+/g, "-")}`,
      `
name: tool-spec
types:
  InvoiceLookup: { invoice_id: text }
gateways:
  internal: { type: custom }
models:
  main: { use: house-model, via: internal, retries: 0 }
tools:
  lookup_invoice:${inFile}
steps:
  answer:
    prompt: "Answer: {{ $input }}"
    tools: [lookup_invoice]
`,
    );
    const seen: ChatRequest["tools"] = [];
    // Registered after loading: callbacks passed to `agent()` are checked at once.
    const a = await agent(file);
    a.llm("internal", (req) => (seen.push(...req.tools), "ok"));
    a.tool("lookup_invoice", () => ({}), inCode);
    expect(await a.run("x")).toMatchObject({ status: "completed" });
    expect(seen).toEqual([{ name: "lookup_invoice", ...(description === undefined ? {} : { description }), inputSchema: schema }]);
  });

  test("the model's tool calls go to the app's tools", async () => {
    const requests: ChatRequest[] = [];
    const inputs: unknown[] = [];
    const support = await agent(files.llmTools, {
      tools: {
        lookup_invoice: (input: unknown) => {
          inputs.push(input);
          return { amount: 3 };
        },
      },
      llms: {
        internal: (req) => {
          requests.push(req);
          if (requests.length === 1) {
            return { message: { role: "assistant", parts: [{ type: "tool_call", id: "c1", name: "lookup_invoice", arguments: { id: "i9" } }] } };
          }
          return "it is 3";
        },
      },
    });
    const r = await support.run("how much is i9?");
    expect(r).toMatchObject({ status: "completed", output: "it is 3" });
    expect(inputs).toEqual([{ id: "i9" }]);
    expect(requests[0]!.tools).toEqual([{ name: "lookup_invoice", description: "Find an invoice by id", inputSchema: { type: "object" } }]);
    expect(requests[1]!.messages.at(-1)).toEqual({
      role: "tool",
      parts: [{ type: "tool_result", callId: "c1", content: { amount: 3 }, isError: false }],
    });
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
        internal: () => {
          n++;
          throw Object.assign(new Error("proxy said no"), error);
        },
      },
    });
    const r = await support.run("x");
    expect(r.status).toBe("failed");
    expect(r.error).toMatchObject({ kind: "gateway", step: "answer" });
    expect(r.error?.message).toContain("proxy said no");
    expect(n).toBe(calls);
  });

  test("an invalid reply fails the step", async () => {
    const support = await agent(files.llm, { llms: { internal: () => ({ nope: 1 }) as never } });
    const r = await support.run("x");
    expect(r.status).toBe("failed");
    expect(r.error?.message).toContain("custom gateway must return");
  });
});
