// The test agents, written once per test process.

import * as path from "node:path";

import * as A from "./agents.js";
import { tempDir, writeAgent } from "./helpers.js";

export const files = {
  tools: writeAgent("tools", A.TOOLS),
  handlers: writeAgent("handlers", A.HANDLERS),
  refund: writeAgent("refund", A.REFUND),
  parallel: writeAgent("parallel", A.PARALLEL),
  slow: writeAgent("slow", A.SLOW),
  slowRun: writeAgent("slow-run", A.SLOW_NO_TIMEOUT),
  slowAfterAsk: writeAgent("slow-after-ask", A.SLOW_AFTER_ASK),
  llm: writeAgent("llm", A.CUSTOM_LLM),
  env: writeAgent("env", A.ENV),
  bad: writeAgent("bad", A.BAD),
  missing: path.join(tempDir(), "missing.agenz.yaml"),
};

/** A valid run id no store knows. */
export const UNKNOWN_RUN = "01890a5d-ac96-774b-bcce-b302099a8057";
