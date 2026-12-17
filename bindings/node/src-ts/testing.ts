// Layer 4: the conformance runner.

import type * as Api from "../index.js";
import { toTestReport } from "./convert.js";
import { wait } from "./errors.js";
import { native } from "./native.js";

export async function runTests(paths: string[], jobs?: number): Promise<Api.TestReport[]> {
  const json = await wait(() => native.runTests(paths, jobs ?? null));
  return (JSON.parse(json) as Record<string, unknown>[]).map(toTestReport);
}
