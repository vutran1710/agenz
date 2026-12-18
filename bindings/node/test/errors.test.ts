// Registration (D-20, handlers for undeclared people), options, and how every error
// reaches JavaScript: the class, `code` and details for each kind the core reports.

import * as fs from "node:fs";
import * as path from "node:path";

import { describe, expect, test } from "vitest";

import type { Agent, AgentErrorCode, Answers, ResumeOptions, RunResult } from "../index.js";
import { REFUND } from "./agents.js";
import { files, UNKNOWN_RUN } from "./files.js";
import { sdk, tempDir } from "./helpers.js";

const { agent, AgentError, LoadError, RegistrationError, agentSwarm } = sdk;

const invoiceTools = { lookup_invoice: () => ({ amount: 1, status: "paid" }), make_receipt: () => "r" };
const toolsAgent = () => agent(files.tools, { tools: invoiceTools });

/** A refund run paused in sqlite, and an agent object for an edited (compatible) copy of the file. */
async function pausedThenChanged() {
  const uri = `sqlite://${path.join(tempDir(), "runs.db")}`;
  const { runId } = await pausedRefund(uri);
  const file = path.join(tempDir(), "refund.agenz.yaml");
  fs.writeFileSync(file, REFUND.replace("Refund {{", "Refund now {{"));
  const changed = await agent(file, { checkpoints: uri });
  return { changed, runId };
}

async function pausedRefund(checkpoints?: string) {
  const support = await agent(files.refund, { checkpoints });
  const r = await support.run({ order_id: "o", amount: 1 });
  return { support, runId: r.runId };
}

describe("errors", () => {
  const classes = { AgentError, LoadError, RegistrationError };

  test.each<{
    name: string;
    code: AgentErrorCode;
    cls: keyof typeof classes;
    act: () => unknown;
    details?: Record<string, unknown>;
  }>([
    { name: "an invalid agent file", code: "Load", cls: "LoadError", act: () => agent(files.bad) },
    { name: "a missing agent file", code: "Io", cls: "AgentError", act: () => agent(files.missing) },
    { name: "an unknown checkpoint store", code: "Config", cls: "AgentError", act: () => agent(files.tools, { checkpoints: "redis://x" }) },
    { name: "a non-string env value", code: "Config", cls: "AgentError", act: () => agent(files.tools, { env: { A: 1 as never } }) },
    { name: "a missing tool", code: "Registration", cls: "RegistrationError", act: () => agent(files.tools, { tools: {} }) },
    {
      name: "a handler for a person the agent does not declare",
      code: "Registration",
      cls: "RegistrationError",
      act: () => agent(files.refund, { humans: { reviewer: () => "Approve" } }),
    },
    { name: "input of the wrong type", code: "InvalidInput", cls: "AgentError", act: async () => (await toolsAgent()).run({ invoice_id: 3 }) },
    { name: "input that is not JSON", code: "InvalidInput", cls: "AgentError", act: async () => (await toolsAgent()).run({ invoice_id: 1n }) },
    { name: "a malformed run id", code: "InvalidRunId", cls: "AgentError", act: async () => (await toolsAgent()).get("not-a-run") },
    {
      name: "resuming an unknown run",
      code: "UnknownRun",
      cls: "AgentError",
      act: async () => (await pausedRefund()).support.resume(UNKNOWN_RUN, {}),
      details: { runId: UNKNOWN_RUN },
    },
    {
      name: "resuming a finished run",
      code: "NotPaused",
      cls: "AgentError",
      act: async () => {
        const a = await toolsAgent();
        const r = await a.run({ invoice_id: "i" });
        return a.resume(r.runId, {});
      },
      details: { status: "completed" },
    },
    {
      name: "an invalid answer",
      code: "InvalidAnswer",
      cls: "AgentError",
      act: async () => {
        const { support, runId } = await pausedRefund();
        return support.resume(runId, { "review.on.ask": "Maybe" });
      },
      details: { key: "review.on.ask" },
    },
    {
      name: "an answer to an unknown ask",
      code: "InvalidAnswer",
      cls: "AgentError",
      act: async () => {
        const { support, runId } = await pausedRefund();
        return support.resume(runId, { nope: "Approve" });
      },
    },
    {
      name: "answers that are not an object",
      code: "InvalidInput",
      cls: "AgentError",
      act: async () => {
        const { support, runId } = await pausedRefund();
        return support.resume(runId, ["Approve"] as never);
      },
    },
    {
      name: "resuming with a changed agent file",
      code: "IncompatibleCheckpoint",
      cls: "AgentError",
      act: async () => {
        const { changed, runId } = await pausedThenChanged();
        return changed.resume(runId, { "review.on.ask": "Approve" });
      },
    },
    {
      name: "resuming another agent's run",
      code: "WrongAgent",
      cls: "AgentError",
      act: async () => {
        const uri = `sqlite://${path.join(tempDir(), "wrong.db")}`;
        const { runId } = await pausedRefund(uri);
        const other = await agent(files.tools, { checkpoints: uri, tools: invoiceTools });
        return other.resume(runId, {});
      },
      details: { agent: "refund-review" },
    },
    {
      name: "registering after sealing",
      code: "Sealed",
      cls: "AgentError",
      act: async () => (await toolsAgent()).tool("late", () => 1),
    },
    { name: "agentSwarm", code: "NotImplemented", cls: "AgentError", act: () => agentSwarm("a", "b") },
  ])("$code: $name", async ({ code, cls, act, details }) => {
    let error: unknown;
    try {
      await act();
    } catch (e) {
      error = e;
    }
    expect(error).toBeInstanceOf(AgentError);
    expect(error).toBeInstanceOf(classes[cls]);
    const e = error as InstanceType<typeof AgentError>;
    expect(e.name).toBe(cls);
    expect(e.code).toBe(code);
    expect(e.message).not.toBe("");
    expect(e.message.startsWith("{")).toBe(false);
    if (details) expect(e.details).toMatchObject(details);
  });

  test("LoadError carries the diagnostics and origin", async () => {
    const e = (await agent(files.bad).catch((x: unknown) => x)) as InstanceType<typeof LoadError>;
    expect(e.origin).toBe(files.bad);
    expect(e.diagnostics.length).toBeGreaterThan(0);
    expect(e.diagnostics[0]).toMatchObject({ code: "UnknownStep", level: "error", path: "entry" });
    expect(e.message).toContain("UnknownStep");
  });

});

describe.each<{ name: string; resume: (a: Agent, runId: string, answers: Answers, o?: ResumeOptions) => Promise<RunResult> }>([
  { name: "resume()", resume: (a, runId, answers, o) => a.resume(runId, answers, o) },
  { name: "streamResume()", resume: (a, runId, answers, o) => a.streamResume(runId, answers, o).result() },
])("a run paused under a changed agent file, through $name", ({ resume }) => {
  const answers = { "review.on.ask": "Approve" };

  test.each([{ allowUpgrade: undefined }, { allowUpgrade: false }])(
    "is refused with allowUpgrade: $allowUpgrade",
    async (options) => {
      const { changed, runId } = await pausedThenChanged();
      await expect(resume(changed, runId, answers, options)).rejects.toMatchObject({ code: "IncompatibleCheckpoint" });
      expect((await changed.get(runId))?.status).toBe("paused");
    },
  );

  test("resumes with allowUpgrade: true", async () => {
    const { changed, runId } = await pausedThenChanged();
    const r = await resume(changed, runId, answers, { allowUpgrade: true });
    expect(r).toMatchObject({ runId, status: "completed", output: { status: "approved", refunded: 1 } });
  });
});

describe("registration", () => {
  test("check() and the first run list everything missing", async () => {
    const support = await agent(files.parallel);
    expect(support.sealed).toBe(false);
    // `triage` is listed, not missing: an ask to them with no handler pauses the run.
    expect(support.requirements).toEqual({ tools: ["lookup_customer", "echo"], handlers: ["note_source"], humans: ["triage"], adapters: [] });
    expect(() => support.check()).toThrow(RegistrationError);
    try {
      support.check();
    } catch (e) {
      expect(e).toMatchObject({
        code: "Registration",
        agent: "enrich",
        missingTools: ["lookup_customer", "echo"],
        missingHandlers: ["note_source"],
        missingAdapters: [],
        missingChannels: [],
        unknownHumans: [],
      });
      expect((e as Error).message).toContain("missing tools: lookup_customer, echo");
    }
    support.tool("echo", ({ text }: { text: string }) => text);
    await expect(support.run({ ticket_id: "t" })).rejects.toMatchObject({
      missingTools: ["lookup_customer"],
      missingHandlers: ["note_source"],
    });
    expect(() => support.stream({ ticket_id: "t" })).toThrow(RegistrationError);
    expect(support.sealed).toBe(false);
    support.tool("lookup_customer", () => ({ id: "c", tier: "t" })).step("note_source", () => ({})).ask("triage", () => "bug");
    support.check();
    support.check();
    expect(support.sealed).toBe(true);
    expect((await support.run({ ticket_id: "t" })).status).toBe("completed");
  });

  test("a custom adapter is a requirement", async () => {
    const support = await agent(files.llm);
    expect(support.requirements.adapters).toEqual(["company_llm_proxy"]);
    expect(() => support.check()).toThrow(expect.objectContaining({ missingAdapters: ["company_llm_proxy"] }));
  });

  test("registering up front checks immediately", async () => {
    await expect(agent(files.tools, { tools: { lookup_invoice: invoiceTools.lookup_invoice } })).rejects.toMatchObject({
      missingTools: ["make_receipt"],
    });
    expect((await toolsAgent()).sealed).toBe(true);
  });

  // `askModerator` declares `moderator` under `humans:`. A handler for any other name
  // than `caller` and the declared ones is most likely a typo: the check reports it.
  describe.each<{ form: string; register: (names: string[]) => Promise<Agent> }>([
    {
      form: "ask() and check()",
      register: async (names) => {
        const a = await agent(files.askModerator);
        for (const name of names) a.ask(name, () => "publish");
        a.check();
        return a;
      },
    },
    {
      form: "the options",
      register: (names) => agent(files.askModerator, { humans: Object.fromEntries(names.map((n) => [n, () => "publish"])) }),
    },
  ])("handlers by person, through $form", ({ register }) => {
    test.each<{ name: string; names: string[] }>([
      { name: "the caller", names: ["caller"] },
      { name: "a declared person", names: ["moderator"] },
      { name: "both", names: ["caller", "moderator"] },
    ])("a handler for $name passes the check", async ({ names }) => {
      expect((await register(names)).sealed).toBe(true);
    });

    test.each<{ name: string; names: string[]; unknown: string[] }>([
      { name: "a misspelt person", names: ["modrator"], unknown: ["modrator"] },
      { name: "a misspelt person among valid ones", names: ["caller", "modrator", "moderator"], unknown: ["modrator"] },
      { name: "two undeclared people", names: ["zed", "amy"], unknown: ["amy", "zed"] },
    ])("a handler for $name fails with unknownHumans", async ({ names, unknown }) => {
      const e = await register(names).then(
        () => expect.fail("the check passed"),
        (x: unknown) => x,
      );
      expect(e).toBeInstanceOf(RegistrationError);
      expect(e).toMatchObject({
        code: "Registration",
        agent: "publish",
        unknownHumans: unknown,
        missingTools: [],
        missingHandlers: [],
        missingAdapters: [],
        missingChannels: [],
      });
      for (const name of unknown) expect((e as Error).message).toContain(name);
    });
  });

  test.each<{ name: string; call: (a: Agent) => unknown }>([
    { name: "an empty tool name", call: (a) => a.tool("", () => 1) },
    { name: "a non-string handler name", call: (a) => a.step(3 as never, () => ({})) },
    { name: "a tool that is not a function", call: (a) => a.tool("x", 3 as never) },
    { name: "an ask handler that is not a function", call: (a) => a.ask("x", "Approve" as never) },
    { name: "an adapter that is not a function", call: (a) => a.llm("x", {} as never) },
  ])("$name is a TypeError", async ({ call }) => {
    const support = await agent(files.tools);
    expect(() => call(support)).toThrow(TypeError);
    expect(support.sealed).toBe(false);
  });
});

describe("env", () => {
  test.each<{ name: string; env?: Record<string, string>; process?: string; status: string; output?: Record<string, string> }>([
    { name: "a variable of the env map", env: { GREETING: "hello" }, status: "completed", output: { greeting: "hello" } },
    { name: "a process variable hidden by the env map", env: {}, process: "from process", status: "failed" },
    { name: "a process variable without an env map", process: "from process", status: "completed", output: { greeting: "from process" } },
  ])("$name", async ({ env, process: value, status, output }) => {
    const saved = process.env.GREETING;
    if (value === undefined) delete process.env.GREETING;
    else process.env.GREETING = value;
    try {
      const r = await (await agent(files.env, { env })).run();
      expect(r.status).toBe(status);
      if (output) expect(r.output).toEqual(output);
    } finally {
      if (saved === undefined) delete process.env.GREETING;
      else process.env.GREETING = saved;
    }
  });
});
