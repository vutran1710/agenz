// The shared conformance suite (repo-root conformance/), run through the binding's
// native runner (the facade's `testing` module). One test per file, titled by its name:
// every `tests/*.test.yaml`, and every invalid fixture, `invalid/*.agent.yaml` or
// `invalid/<name>/agent.yaml` (titled `<name>`).

import * as fs from "node:fs";
import * as path from "node:path";
import { fileURLToPath } from "node:url";

import { describe, expect, test } from "vitest";

import { sdk } from "./helpers.js";

const root = fileURLToPath(new URL("../../../conformance/", import.meta.url));

const TEST = ".test.yaml";
const AGENT = ".agent.yaml";

interface Case {
  name: string;
  file: string;
}

/** Files under `dir` that `keep` accepts, sorted, as `{ name, file }`. */
function discover(dir: string, keep: (file: string) => string | undefined): Case[] {
  return (fs.readdirSync(path.join(root, dir), { recursive: true }) as string[])
    .sort()
    .flatMap((f) => {
      const name = keep(f);
      return name === undefined ? [] : [{ name, file: path.join(root, dir, f) }];
    });
}

/** A test file's name: its stem. */
const testName = (f: string) => (f.endsWith(TEST) ? path.basename(f, TEST) : undefined);

/** An agent file's name: its stem, or its folder's name for `<name>/agent.yaml`. */
const agentName = (f: string) =>
  f.endsWith(AGENT) ? path.basename(f, AGENT) : path.basename(f) === "agent.yaml" ? path.basename(path.dirname(f)) : undefined;

/** The leading comment block of an invalid fixture holds `# expect:` (or `# skip:`) lines. */
function header(file: string): string[] {
  const lines = fs.readFileSync(file, "utf8").split("\n");
  const end = lines.findIndex((l) => l.trim() !== "" && !l.trim().startsWith("#"));
  return lines.slice(0, end < 0 ? lines.length : end).map((l) => l.trim().replace(/^#\s*/, ""));
}

const runs = discover("tests", testName);
const fixtures = discover("invalid", agentName);
const skipped = fixtures.filter((c) => header(c.file).some((l) => l.startsWith("skip:")));
const invalid = fixtures.filter((c) => !skipped.includes(c));

async function runOne(file: string) {
  const reports = await sdk.runTests([file], 1);
  expect(reports).toHaveLength(1);
  return reports[0]!;
}

describe("conformance tests", () => {
  test.each(runs)("$name", async ({ file }) => {
    const r = await runOne(file);
    expect(r.failures, r.failures.join("\n")).toEqual([]);
    expect(r.outcome).toBe("passed");
  });
});

describe("conformance invalid fixtures", () => {
  test.each(invalid)("$name", async ({ file }) => {
    expect(header(file).some((l) => l.startsWith("expect:"))).toBe(true);
    const r = await runOne(file);
    expect(r.failures, r.failures.join("\n")).toEqual([]);
    expect(r.outcome).toBe("passed");
  });

  // `# skip:` fixtures: the runner reports them skipped, and so do we.
  test.skip.each(skipped)("$name", () => {});
});

describe("conformance discovery", () => {
  test("the suite is there", () => {
    expect(runs.length).toBeGreaterThan(0);
    expect(fixtures.length).toBeGreaterThan(0);
  });

  test("the native runner discovers the same files", async () => {
    const reports = await sdk.runTests([root]);
    expect(reports.map((r) => r.file).sort()).toEqual([...runs, ...fixtures].map((c) => c.file).sort());
    expect(reports.filter((r) => r.outcome === "skipped").map((r) => r.file)).toEqual(skipped.map((c) => c.file));
  });

  test.each([
    { name: "a missing path", paths: [path.join(root, "nope")] },
    { name: "a missing file among valid ones", paths: [runs[0]!.file, path.join(root, `nope${TEST}`)] },
  ])("runTests rejects $name", async ({ paths }) => {
    await expect(sdk.runTests(paths)).rejects.toMatchObject({ code: "Config" });
  });
});
