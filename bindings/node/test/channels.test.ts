// Channel plugins written in JavaScript: a plugin object (`agent.channel(plugin)`), the
// shorthand `agent.channel(kind, ask)`, and the `channels` option. `askSlack` declares
// `oncall: { slack: { channel: "#ops", token: $env.SLACK_TOKEN } }` in its `ask:` block
// and asks them in its `page` step.

import { describe, expect, test } from "vitest";

import type {
  Agent,
  AskRequest,
  CallContext,
  Channel,
  ChannelAskFn,
  Person,
  PersonFn,
  RunEvent,
  RunResult,
  SayRequest,
} from "../index.js";
import { files, SLACK_ENV } from "./files.js";
import { sdk, sleep } from "./helpers.js";

const { agent, Defer, AgentError } = sdk;

const input = "billing";
const QUESTION = "billing is down. Roll back?";
/** `oncall` as a plugin sees them: the config with `$env.SLACK_TOKEN` resolved. */
const ONCALL: Person = { name: "oncall", channel: "slack", config: { channel: "#ops", token: SLACK_ENV.SLACK_TOKEN } };

interface Setup {
  ask: ChannelAskFn;
  check?: Channel["check"];
  /** Person handlers registered next to the plugin. */
  people?: Record<string, PersonFn>;
}

/** Each way to register the `slack` plugin; `withCheck`: the form can carry a `check`. */
const forms: { form: string; withCheck: boolean; register: (s: Setup) => Promise<Agent> }[] = [
  {
    form: "agent.channel(plugin)",
    withCheck: true,
    register: async ({ ask, check, people }) => {
      const a = await agent(files.askSlack, { env: SLACK_ENV });
      a.channel({ kind: "slack", ask, check });
      for (const [name, fn] of Object.entries(people ?? {})) a.person(name, fn);
      return a;
    },
  },
  {
    form: "agent.channel(kind, ask)",
    withCheck: false,
    register: async ({ ask, people }) => {
      const a = await agent(files.askSlack, { env: SLACK_ENV });
      a.channel("slack", ask);
      for (const [name, fn] of Object.entries(people ?? {})) a.person(name, fn);
      return a;
    },
  },
  {
    form: "the channels option",
    withCheck: true,
    register: ({ ask, check, people }) => agent(files.askSlack, { env: SLACK_ENV, channels: [{ kind: "slack", ask, check }], people }),
  },
];

const failed = (message: string): Partial<RunResult> => ({
  status: "failed",
  pending: [],
  error: { kind: "host", step: "page", message: expect.stringContaining(message) },
});

describe.each(forms)("a plugin registered through $form", ({ register }) => {
  test.each<{ name: string; ask: ChannelAskFn; result: Partial<RunResult> }>([
    { name: "answers: the run completes", ask: () => "rollback", result: { status: "completed", output: "rollback", pending: [] } },
    {
      name: "answers asynchronously: the run completes",
      ask: async () => {
        await sleep(5);
        return "wait";
      },
      result: { status: "completed", output: "wait", pending: [] },
    },
    {
      name: "defers: the run pauses, the ask pending for oncall",
      ask: () => Defer,
      result: { status: "paused", pending: [expect.objectContaining({ key: "page", to: "oncall", question: QUESTION })] },
    },
    {
      name: "throws: the step fails",
      ask: () => {
        throw new Error("slack is down");
      },
      result: failed("slack is down"),
    },
    { name: "rejects: the step fails", ask: () => Promise.reject(new Error("rate limited")), result: failed("rate limited") },
    { name: "returns undefined: the step fails", ask: () => undefined as never, result: failed("returned undefined") },
  ])("$name", async ({ ask, result }) => {
    const r = await (await register({ ask })).run(input);
    expect(r).toMatchObject(result);
  });

  test("ask receives the person with the resolved config, the AskRequest and ctx", async () => {
    const seen: { person: Person; request: AskRequest; ctx: CallContext }[] = [];
    const support = await register({
      ask: (person, request, ctx) => {
        seen.push({ person, request, ctx });
        return "rollback";
      },
    });
    const r = await support.run(input);
    expect(r.status).toBe("completed");
    expect(seen).toHaveLength(1);
    const { person, request, ctx } = seen[0]!;
    expect(person).toEqual(ONCALL);
    expect(Object.isFrozen(person.config)).toBe(true);
    expect(request).toMatchObject({ key: "page", to: "oncall", question: QUESTION, runId: r.runId, step: "page", pick: "one" });
    expect(request.choices.map((c) => c.value)).toEqual(["rollback", "wait"]);
    expect(ctx).toMatchObject({ runId: r.runId, step: "page", attempt: 1 });
    expect(ctx.signal).toBeInstanceOf(AbortSignal);
    expect(ctx.signal.aborted).toBe(false);
  });

  test("a deferred ask is answered through resume", async () => {
    let calls = 0;
    const support = await register({
      ask: () => {
        calls++;
        return Defer;
      },
    });
    const paused = await support.run(input);
    expect(paused.status).toBe("paused");
    const done = await support.resume(paused.runId, { [paused.pending[0]!.key]: "wait" });
    expect(done).toMatchObject({ status: "completed", output: "wait" });
    expect(calls).toBe(1);
  });

  test("a person handler for oncall wins over the plugin", async () => {
    let calls = 0;
    const support = await register({
      ask: () => {
        calls++;
        return "rollback";
      },
      people: { oncall: () => "wait" },
    });
    expect(await support.run(input)).toMatchObject({ status: "completed", output: "wait" });
    expect(calls).toBe(0);
  });
});

describe.each(forms.filter((f) => f.withCheck))("check, through $form", ({ register }) => {
  /** Register, then seal: `check()` (the option form seals on its own). */
  const sealed = async (s: Setup) => {
    const a = await register(s);
    a.check();
    return a;
  };

  test("runs once per person of its kind, at the seal, on the resolved config", async () => {
    const seen: Person[] = [];
    const support = await sealed({
      ask: () => "rollback",
      check: (person) => {
        seen.push(person);
      },
    });
    support.check();
    expect(support.sealed).toBe(true);
    // `lead` is `pause`: only `oncall` is checked.
    expect(seen).toEqual([ONCALL]);
    expect((await support.run(input)).status).toBe("completed");
    expect(seen).toHaveLength(1);
  });

  const notSync = "ask.oncall.slack: the check of channel `slack` returned a Promise: check must be synchronous";

  test.each<{ name: string; check: (person: Person) => unknown; message: string }>([
    {
      name: "throws",
      check: (person) => {
        if (!String(person.config.channel).startsWith("@")) throw new Error("channel must start with @");
      },
      message: "ask.oncall.slack: channel must start with @",
    },
    {
      name: "throws a string",
      check: () => {
        throw "no token";
      },
      message: "ask.oncall.slack: no token",
    },
    { name: "returns a Promise", check: async () => undefined, message: notSync },
    { name: "returns a rejected Promise", check: () => Promise.reject(new Error("later")), message: notSync },
  ])("a check that $name fails the seal with a Config error", async ({ check, message }) => {
    const e = await sealed({ ask: () => "rollback", check: check as Channel["check"] }).then(
      () => expect.fail("the agent sealed"),
      (x: unknown) => x,
    );
    expect(e).toBeInstanceOf(AgentError);
    expect(e).toMatchObject({ name: "AgentError", code: "Config", message });
  });
});

describe("channel registration", () => {
  test.each<{ name: string; register: (a: Agent) => unknown }>([
    { name: "no plugin", register: () => undefined },
    { name: "a plugin for another kind", register: (a) => a.channel("telegram", () => "rollback") },
  ])("with $name, oncall is a missing channel", async ({ register }) => {
    const support = await agent(files.askSlack, { env: SLACK_ENV });
    register(support);
    expect(() => support.check()).toThrow(expect.objectContaining({ code: "Registration", missingChannels: ["oncall (slack)"] }));
  });

  test("registering a kind again replaces the earlier plugin", async () => {
    const support = await agent(files.askSlack, { env: SLACK_ENV });
    support.channel("slack", () => "wait").channel({ kind: "slack", ask: () => "rollback" });
    expect(await support.run(input)).toMatchObject({ status: "completed", output: "rollback" });
  });

  test("an http plugin replaces the built-in channel", async () => {
    // Nothing listens there: the built-in channel would fail to deliver.
    const url = "http://127.0.0.1:9/asks";
    const seen: Person[] = [];
    const support = await agent(files.askHttp, {
      env: { ASK_URL: url, OPS_TOKEN: "t0k" },
      channels: [
        {
          kind: "http",
          ask: (person) => {
            seen.push(person);
            return "approve";
          },
        },
      ],
    });
    expect(await support.run("40")).toMatchObject({ status: "completed", output: "approve" });
    expect(seen).toEqual([
      { name: "admin", channel: "http", config: expect.objectContaining({ url, headers: { Authorization: "Bearer t0k" } }) },
    ]);
  });

  // The file loads either way: configs are checked at the seal, against the plugins
  // registered by then.
  test.each<{ name: string; channels?: Channel[]; verdict?: string; error?: string }>([
    {
      name: "with a JavaScript http plugin, the agent seals and the plugin answers",
      channels: [{ kind: "http", ask: (person) => (person.config.signing_key === "k" ? "approve" : "reject") }],
      verdict: "approve",
    },
    {
      name: "with the built-in http channel, the seal fails",
      error: "ask.admin.http: unknown option `signing_key`",
    },
  ])("an http option the built-in channel does not take: $name", async ({ channels, verdict, error }) => {
    const support = await agent(files.askHttpSigned, { channels });
    if (error !== undefined) {
      expect(() => support.check()).toThrow(expect.objectContaining({ name: "AgentError", code: "Config", message: expect.stringContaining(error) }));
      expect(support.sealed).toBe(false);
      return;
    }
    expect(support.sealed).toBe(true);
    expect(await support.run("40")).toMatchObject({ status: "completed", output: verdict });
  });

  test.each<{ name: string; act: () => Promise<unknown> }>([
    { name: "a kind that is not an identifier", act: async () => (await agent(files.tools)).channel("my-slack", () => 1) },
    { name: "the built-in kind pause", act: async () => (await agent(files.tools)).channel("pause", () => 1) },
    { name: "the built-in kind cli", act: async () => (await agent(files.tools)).channel({ kind: "cli", ask: () => 1 }) },
    { name: "a kind that is not a string", act: async () => (await agent(files.tools)).channel({ kind: 3, ask: () => 1 } as never) },
    { name: "a plugin without ask", act: async () => (await agent(files.tools)).channel({ kind: "slack" } as never) },
    {
      name: "a check that is not a function",
      act: async () => (await agent(files.tools)).channel({ kind: "slack", ask: () => 1, check: "yes" } as never),
    },
    {
      name: "a say that is not a function",
      act: async () => (await agent(files.tools)).channel({ kind: "slack", ask: () => 1, say: "hi" } as never),
    },
    { name: "a kind without ask", act: async () => (await agent(files.tools)).channel("slack", undefined as never) },
    { name: "a plugin that is not an object", act: async () => (await agent(files.tools)).channel(null as never) },
    { name: "a channels option that is not a list", act: () => agent(files.tools, { channels: { kind: "slack" } as never }) },
  ])("$name is a TypeError", async ({ act }) => {
    await expect(act()).rejects.toThrow(TypeError);
  });

  test("registering a channel after sealing is a Sealed error", async () => {
    const support = await agent(files.askSlack, { env: SLACK_ENV, channels: [{ kind: "slack", ask: () => "wait" }] });
    expect(() => support.channel("slack", () => "rollback")).toThrow(expect.objectContaining({ code: "Sealed" }));
  });
});

describe("say: telling people", () => {
  test("a plugin's say gets the person and the message; the run streams both said events", async () => {
    const said: [string, SayRequest][] = [];
    const a = await agent(files.saySlack, {
      env: SLACK_ENV,
      channels: [{ kind: "slack", ask: () => Defer, say: (person, request) => void said.push([person.name, request]) }],
    });
    const events: RunEvent[] = [];
    for await (const e of a.stream(input)) events.push(e);
    expect(said).toEqual([
      [
        "oncall",
        expect.objectContaining({
          step: "tell",
          to: "oncall",
          message: "billing is down.",
          key: "tell#1.after.oncall",
          hook: "after",
          metadata: { severity: 1 },
        }),
      ],
    ]);
    expect(events.filter((e) => e.type === "said")).toEqual([
      expect.objectContaining({ type: "said", step: "tell", to: "oncall", message: "billing is down.", hook: "after", metadata: { severity: 1 } }),
      expect.objectContaining({ type: "said", step: "note", to: "lead", message: "Paged oncall about billing.", hook: "after" }),
    ]);
  });

  test("a plugin without say: the run still completes", async () => {
    const a = await agent(files.saySlack, { env: SLACK_ENV, channels: [{ kind: "slack", ask: () => Defer }] });
    const r = await a.run(input);
    // Steps with only a `say:` hook give no result, like routing steps.
    expect(r.status).toBe("completed");
    expect(r.output ?? null).toBeNull();
  });

  test("a say that throws fails the step", async () => {
    const say = () => {
      throw new Error("slack is down");
    };
    const a = await agent(files.saySlack, { env: SLACK_ENV, channels: [{ kind: "slack", ask: () => Defer, say }] });
    const r = await a.run(input);
    expect(r).toMatchObject({ status: "failed", error: { kind: "host", step: "tell", message: expect.stringContaining("slack is down") } });
  });
});
