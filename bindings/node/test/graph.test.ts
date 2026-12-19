// `Agent.graph()`: the agent's flow as a Mermaid flowchart, from the loaded program.

import { describe, expect, test } from "vitest";

import { files } from "./files.js";
import { sdk } from "./helpers.js";

const { agent } = sdk;

describe("graph", () => {
  test.each([
    ["refund", files.refund, ["review", "approved", "partial", "declined"]],
    ["parallel", files.parallel, ["ticket", "customer", "note_crm", "history", "label", "done"]],
    ["saySlack", files.saySlack, ["tell", "note"]],
  ])("%s: a flowchart with every step and the end", async (_name, file, steps) => {
    const g = (await agent(file, { env: { SLACK_TOKEN: "xoxb-test" } })).graph();
    expect(g.startsWith("flowchart")).toBe(true);
    for (const s of steps) expect(g).toContain(`s_${s}`);
    expect(g).toContain("end_");
  });
});
