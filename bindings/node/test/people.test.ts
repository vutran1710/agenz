// Who answers a question: the handler registered with `person()` for the person asked
// (a name in the `ask:` block, or the implicit `user` without one), else that person's
// channel (`http` is built in), else nobody and the run pauses until `resume` brings the
// answer. A person declared `{}` must have a handler.

import * as http from "node:http";
import type { AddressInfo } from "node:net";

import { describe, expect, test } from "vitest";

import type { Agent, AgentOptions, AskRequest, PersonFn, Requirements, RunResult } from "../index.js";
import { files, SLACK_ENV } from "./files.js";
import { sdk } from "./helpers.js";

const { agent, RegistrationError } = sdk;

/** Lets `askHttp` load; nothing is posted. */
const httpEnv = { env: { ASK_URL: "http://127.0.0.1:9/asks", OPS_TOKEN: "t0k" } };
const slackEnv = { env: SLACK_ENV };

const none: Requirements = { tools: [], handlers: [], people: [], gateways: [] };

test.each<{ name: string; file: string; options?: AgentOptions; people: string[]; requirements: Requirements }>([
  { name: "the implicit user, without an ask: block", file: files.askUser, people: ["user"], requirements: none },
  { name: "pause people", file: files.askModerator, people: ["moderator", "editor"], requirements: none },
  { name: "a person declared {}, required", file: files.askCustomer, people: ["customer"], requirements: { ...none, people: ["customer"] } },
  { name: "a person with an http channel", file: files.askHttp, options: httpEnv, people: ["admin"], requirements: none },
  { name: "people in file order, not name order", file: files.askSlack, options: slackEnv, people: ["oncall", "lead"], requirements: none },
])("people and requirements list $name", async ({ file, options, people, requirements }) => {
  const a = await agent(file, options);
  expect(a.people).toEqual(people);
  expect(a.requirements).toEqual(requirements);
});

// `askUser` asks the implicit `user`; `askModerator` asks `moderator` (`pause`) and also
// declares `editor`; `askCustomer` asks `customer` (`{}`). Each asks once, `review`.
const askers = [
  { person: "user", file: files.askUser },
  { person: "moderator", file: files.askModerator },
  { person: "customer", file: files.askCustomer },
];

test.each(askers)("a question to $person is answered by the handler registered for them", async ({ person, file }) => {
  const seen: AskRequest[] = [];
  const support = await agent(file, {
    people: {
      [person]: (req) => {
        seen.push(req);
        return "publish";
      },
    },
  });
  const r = await support.run("Launch notes");
  expect(r).toMatchObject({ status: "completed", output: "publish", pending: [] });
  expect(seen).toHaveLength(1);
  expect(seen[0]).toMatchObject({ to: person, key: "review", runId: r.runId, question: "Publish Launch notes?" });
});

// `customer` cannot go without a handler (see the registration check below).
describe.each(askers.filter((a) => a.person !== "customer"))("a question to $person", ({ person, file }) => {
  test("with no handler pauses the run until resume answers it", async () => {
    const support = await agent(file);
    const r = await support.run("Launch notes");
    expect(r.status).toBe("paused");
    expect(r.pending).toHaveLength(1);
    expect(r.pending[0]).toMatchObject({ key: "review", to: person, question: "Publish Launch notes?" });
    const done = await support.resume(r.runId, { review: "reject" });
    expect(done).toMatchObject({ status: "completed", output: "reject", pending: [] });
  });

  test("with a handler that defers pauses the run", async () => {
    const support = await agent(file, { people: { [person]: () => sdk.Defer } });
    const r = await support.run("Launch notes");
    expect(r).toMatchObject({ status: "paused", pending: [{ key: "review", to: person }] });
  });
});

test("a question is not answered by someone else's handler", async () => {
  let calls = 0;
  const support = await agent(files.askModerator, {
    people: {
      editor: () => {
        calls++;
        return "publish";
      },
    },
  });
  const r = await support.run("Launch notes");
  expect(r).toMatchObject({ status: "paused", pending: [{ to: "moderator" }] });
  expect(calls).toBe(0);
});

describe("the registration check", () => {
  // `askCustomer` declares `customer: {}`: the app delivers their questions.
  test.each<{ name: string; act: () => Promise<unknown> }>([
    {
      name: "at check()",
      act: async () => {
        const a = await agent(files.askCustomer);
        expect(a.sealed).toBe(false);
        a.check();
      },
    },
    { name: "at the first run", act: async () => (await agent(files.askCustomer)).run("x") },
    { name: "when registering up front", act: () => agent(files.askCustomer, { tools: {} }) },
  ])("reports a person declared {} with no handler $name", async ({ act }) => {
    const e = await act().then(
      () => expect.fail("the check passed"),
      (x: unknown) => x,
    );
    expect(e).toBeInstanceOf(RegistrationError);
    expect(e).toMatchObject({ code: "Registration", agent: "publish", missingPeople: ["customer"], unknownPeople: [] });
    expect((e as Error).message).toContain("customer");
  });

  // `askModerator` declares `moderator` and `editor`. A handler for anyone else is most
  // likely a typo.
  describe.each<{ form: string; register: (names: string[]) => Promise<Agent> }>([
    {
      form: "person() and check()",
      register: async (names) => {
        const a = await agent(files.askModerator);
        for (const name of names) a.person(name, () => "publish");
        a.check();
        return a;
      },
    },
    {
      form: "the options",
      register: (names) => agent(files.askModerator, { people: Object.fromEntries(names.map((n) => [n, () => "publish"])) }),
    },
  ])("handlers by person, through $form", ({ register }) => {
    test.each<{ name: string; names: string[] }>([
      { name: "a declared person", names: ["moderator"] },
      { name: "everyone declared", names: ["moderator", "editor"] },
    ])("a handler for $name passes the check", async ({ names }) => {
      expect((await register(names)).sealed).toBe(true);
    });

    test.each<{ name: string; names: string[]; unknown: string[] }>([
      { name: "a misspelt person", names: ["modrator"], unknown: ["modrator"] },
      { name: "a misspelt person among valid ones", names: ["moderator", "modrator", "editor"], unknown: ["modrator"] },
      { name: "two undeclared people", names: ["zed", "amy"], unknown: ["amy", "zed"] },
    ])("a handler for $name fails with unknownPeople", async ({ names, unknown }) => {
      const e = await register(names).then(
        () => expect.fail("the check passed"),
        (x: unknown) => x,
      );
      expect(e).toBeInstanceOf(RegistrationError);
      expect(e).toMatchObject({
        code: "Registration",
        agent: "publish",
        unknownPeople: unknown,
        missingTools: [],
        missingHandlers: [],
        missingGateways: [],
        missingPeople: [],
        missingChannels: [],
      });
      for (const name of unknown) expect((e as Error).message).toContain(name);
    });
  });
});

interface Reply {
  status: number;
  body: unknown;
}

interface Received {
  body: Record<string, unknown>;
  headers: http.IncomingHttpHeaders;
}

/** A local endpoint answering the n-th POST with `replies[n]` (500 past the end). */
async function askEndpoint(replies: Reply[]) {
  const received: Received[] = [];
  const server = http.createServer((req, res) => {
    let data = "";
    req.setEncoding("utf8");
    req.on("data", (chunk: string) => (data += chunk));
    req.on("end", () => {
      received.push({ body: JSON.parse(data) as Record<string, unknown>, headers: req.headers });
      const reply = replies[received.length - 1] ?? { status: 500, body: { error: "no reply left" } };
      res.writeHead(reply.status, { "content-type": "application/json" });
      res.end(JSON.stringify(reply.body));
    });
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const { port } = server.address() as AddressInfo;
  const close = () =>
    new Promise<void>((resolve) => {
      server.closeAllConnections();
      server.close(() => resolve());
    });
  return { url: `http://127.0.0.1:${port}/asks`, received, close };
}

const answer = (value: unknown): Reply => ({ status: 200, body: { answer: value } });

// `askHttp` asks `admin`, whose channel allows one retry.
describe("a question to a person with an http channel", () => {
  test.each<{ name: string; replies: Reply[]; people?: Record<string, PersonFn>; posts: number; result: Partial<RunResult> }>([
    {
      name: "is answered by the response",
      replies: [answer("approve")],
      posts: 1,
      result: { status: "completed", output: "approve", pending: [] },
    },
    {
      name: "is posted again after a 503, then answered",
      replies: [{ status: 503, body: { error: "busy" } }, answer("approve")],
      posts: 2,
      result: { status: "completed", output: "approve", pending: [] },
    },
    {
      name: "pauses the run when the receiver takes it without an answer (D-64)",
      replies: [{ status: 202, body: { queued: true } }],
      posts: 1,
      result: { status: "paused", pending: [expect.objectContaining({ key: "review", to: "admin" })] },
    },
    {
      name: "is not posted when a handler answers for that person",
      replies: [],
      people: { admin: () => "reject" },
      posts: 0,
      result: { status: "completed", output: "reject", pending: [] },
    },
    {
      name: "fails the step on a 400, without a retry",
      replies: [{ status: 400, body: { error: "unknown run" } }],
      posts: 1,
      result: { status: "failed", pending: [], error: { kind: "host", step: "review", message: expect.stringContaining("400") } },
    },
  ])("$name", async ({ replies, people, posts, result }) => {
    const endpoint = await askEndpoint(replies);
    try {
      const support = await agent(files.askHttp, { env: { ASK_URL: endpoint.url, OPS_TOKEN: "t0k" }, people });
      const r = await support.run("40");
      expect(r).toMatchObject(result);
      expect(endpoint.received).toHaveLength(posts);
      for (const { body, headers } of endpoint.received) {
        // The AskRequest as the core serializes it, the same on every attempt.
        expect(body).toMatchObject({ key: "review", to: "admin", question: "Refund 40?", run_id: r.runId, step: "review" });
        expect(headers.authorization).toBe("Bearer t0k");
        expect(headers["idempotency-key"]).toBe(`${r.runId}/review`);
      }
    } finally {
      await endpoint.close();
    }
  });
});

// `askSlack` asks `oncall`, whose `slack` channel no plugin serves here (kinds other than
// `http` need a channel plugin, see channels.test.ts): only a person handler for
// `oncall` lets it run.
describe("a question to a person whose channel kind nothing serves (slack)", () => {
  test.each<{ name: string; act: () => Promise<unknown> }>([
    {
      name: "nothing registered, at check()",
      act: async () => {
        const a = await agent(files.askSlack, slackEnv);
        expect(a.people).toContain("oncall");
        a.check();
      },
    },
    { name: "nothing registered, at the first run", act: async () => (await agent(files.askSlack, slackEnv)).run("billing") },
    { name: "a handler for someone else", act: () => agent(files.askSlack, { ...slackEnv, people: { lead: () => "rollback" } }) },
  ])("fails the registration check with $name", async ({ act }) => {
    const e = await act().then(
      () => expect.fail("the check passed"),
      (x: unknown) => x,
    );
    expect(e).toBeInstanceOf(RegistrationError);
    expect(e).toMatchObject({
      code: "Registration",
      agent: "incident",
      missingChannels: ["oncall (slack)"],
      unknownPeople: [],
      missingPeople: [],
      missingTools: [],
      missingHandlers: [],
      missingGateways: [],
    });
    expect((e as Error).message).toContain("oncall (slack)");
  });

  test.each<{ name: string; register: (fn: PersonFn) => Promise<Agent> }>([
    { name: "person()", register: async (fn) => (await agent(files.askSlack, slackEnv)).person("oncall", fn) },
    { name: "the options", register: (fn) => agent(files.askSlack, { ...slackEnv, people: { oncall: fn } }) },
  ])("passes the check and is answered by an oncall handler registered through $name", async ({ register }) => {
    const seen: AskRequest[] = [];
    const support = await register((req) => {
      seen.push(req);
      return "rollback";
    });
    support.check();
    expect(support.sealed).toBe(true);
    const r = await support.run("billing");
    expect(r).toMatchObject({ status: "completed", output: "rollback", pending: [] });
    expect(seen).toHaveLength(1);
    expect(seen[0]).toMatchObject({ to: "oncall", runId: r.runId, question: "billing is down. Roll back?" });
  });
});
