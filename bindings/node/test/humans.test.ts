// Who answers an ask: the handler registered with `ask()` for the person asked (`caller`
// for a plain `ask(...)`, a name under `humans:` for `ask:<name>(...)`), else that
// person's channel (`http` is built in), else nobody and the run pauses until `resume`
// brings the answer.

import * as http from "node:http";
import type { AddressInfo } from "node:net";

import { describe, expect, test } from "vitest";

import type { Agent, AgentOptions, AskFn, AskRequest, RunResult } from "../index.js";
import { files, SLACK_ENV } from "./files.js";
import { sdk } from "./helpers.js";

const { agent, RegistrationError } = sdk;

const input = { title: "Launch notes" };

/** Lets `askHttp` load; nothing is posted. */
const httpEnv = { env: { ASK_URL: "http://127.0.0.1:9/asks", OPS_TOKEN: "t0k" } };
const slackEnv = { env: SLACK_ENV };

test.each<{ name: string; file: string; options?: AgentOptions; humans: string[] }>([
  { name: "no one (a plain ask only)", file: files.refund, humans: [] },
  { name: "a person without a channel", file: files.askModerator, humans: ["moderator"] },
  { name: "a person with an http channel", file: files.askHttp, options: httpEnv, humans: ["admin"] },
  { name: "people in file order, not name order", file: files.askSlack, options: slackEnv, humans: ["oncall", "lead"] },
])("requirements.humans lists $name", async ({ file, options, humans }) => {
  expect((await agent(file, options)).requirements.humans).toEqual(humans);
});

// Both agents declare `moderator` (no channel) and ask once: `askCaller` with `ask(...)`,
// `askModerator` with `ask:moderator(...)`.
describe.each<{ person: string; file: string; other: string }>([
  { person: "caller", file: files.askCaller, other: "moderator" },
  { person: "moderator", file: files.askModerator, other: "caller" },
])("an ask to $person", ({ person, file, other }) => {
  test("with no handler pauses the run until resume answers it", async () => {
    const support = await agent(file);
    const r = await support.run(input);
    expect(r.status).toBe("paused");
    expect(r.pending).toHaveLength(1);
    expect(r.pending[0]).toMatchObject({ to: person, question: "Publish Launch notes?" });
    const done = await support.resume(r.runId, { [r.pending[0]!.key]: "reject" });
    expect(done).toMatchObject({ status: "completed", output: { verdict: "reject" }, pending: [] });
  });

  test("is answered by the handler registered for that person", async () => {
    const seen: AskRequest[] = [];
    const support = await agent(file, {
      humans: {
        [person]: (req) => {
          seen.push(req);
          return "publish";
        },
      },
    });
    const r = await support.run(input);
    expect(r).toMatchObject({ status: "completed", output: { verdict: "publish" }, pending: [] });
    expect(seen).toHaveLength(1);
    expect(seen[0]).toMatchObject({ to: person, runId: r.runId, question: "Publish Launch notes?" });
  });

  test("is not answered by someone else's handler", async () => {
    let calls = 0;
    const support = await agent(file, {
      humans: {
        [other]: () => {
          calls++;
          return "publish";
        },
      },
    });
    const r = await support.run(input);
    expect(r.status).toBe("paused");
    expect(r.pending[0]?.to).toBe(person);
    expect(calls).toBe(0);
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
describe("an ask to a person with an http channel", () => {
  test.each<{ name: string; replies: Reply[]; humans?: Record<string, AskFn>; posts: number; result: Partial<RunResult> }>([
    {
      name: "is answered by the response",
      replies: [answer("Approve")],
      posts: 1,
      result: { status: "completed", output: { verdict: "Approve" } },
    },
    {
      name: "is posted again after a 503, then answered",
      replies: [{ status: 503, body: { error: "busy" } }, answer("Approve")],
      posts: 2,
      result: { status: "completed", output: { verdict: "Approve" } },
    },
    {
      name: "is not posted when a handler answers for that person",
      replies: [],
      humans: { admin: () => "Reject" },
      posts: 0,
      result: { status: "completed", output: { verdict: "Reject" } },
    },
    {
      name: "fails the step on a 400, without a retry",
      replies: [{ status: 400, body: { error: "unknown run" } }],
      posts: 1,
      result: { status: "failed", error: { kind: "host", step: "review", message: expect.stringContaining("400") } },
    },
  ])("$name", async ({ replies, humans, posts, result }) => {
    const endpoint = await askEndpoint(replies);
    try {
      const support = await agent(files.askHttp, { env: { ASK_URL: endpoint.url, OPS_TOKEN: "t0k" }, humans });
      const r = await support.run({ amount: 40 });
      expect(r).toMatchObject({ ...result, pending: [] });
      expect(endpoint.received).toHaveLength(posts);
      for (const { body, headers } of endpoint.received) {
        // The AskRequest as the core serializes it, the same on every attempt.
        expect(body).toMatchObject({ to: "admin", question: "Refund 40?", run_id: r.runId, step: "review" });
        expect(headers.authorization).toBe("Bearer t0k");
        expect(headers["idempotency-key"]).toBe(`${r.runId}/${String(body.key)}`);
      }
    } finally {
      await endpoint.close();
    }
  });
});

// `askSlack` asks `oncall`, whose `slack` channel no plugin serves here (other kinds than
// `http` need a channel plugin, see channels.test.ts): only an ask handler for `oncall`
// lets it run.
describe("an ask to a person whose channel kind nothing serves (slack)", () => {
  test.each<{ name: string; act: () => Promise<unknown> }>([
    {
      name: "nothing registered, at check()",
      act: async () => {
        const a = await agent(files.askSlack, slackEnv);
        expect(a.requirements.humans).toContain("oncall");
        a.check();
      },
    },
    { name: "nothing registered, at the first run", act: async () => (await agent(files.askSlack, slackEnv)).run({ service: "billing" }) },
    { name: "a handler for someone else", act: () => agent(files.askSlack, { ...slackEnv, humans: { lead: () => "rollback" } }) },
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
      unknownHumans: [],
      missingTools: [],
      missingHandlers: [],
      missingAdapters: [],
    });
    expect((e as Error).message).toContain("oncall (slack)");
  });

  test.each<{ name: string; register: (fn: AskFn) => Promise<Agent> }>([
    { name: "ask()", register: async (fn) => (await agent(files.askSlack, slackEnv)).ask("oncall", fn) },
    { name: "the options", register: (fn) => agent(files.askSlack, { ...slackEnv, humans: { oncall: fn } }) },
  ])("passes the check and is answered by an oncall handler registered through $name", async ({ register }) => {
    const seen: AskRequest[] = [];
    const support = await register((req) => {
      seen.push(req);
      return "rollback";
    });
    support.check();
    expect(support.sealed).toBe(true);
    const r = await support.run({ service: "billing" });
    expect(r).toMatchObject({ status: "completed", output: { action: "rollback" }, pending: [] });
    expect(seen).toHaveLength(1);
    expect(seen[0]).toMatchObject({ to: "oncall", runId: r.runId, question: "billing is down. Roll back?" });
  });
});
