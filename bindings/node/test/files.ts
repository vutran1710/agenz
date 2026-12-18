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
  confirm: writeAgent("confirm", A.CONFIRM),
  askUser: writeAgent("ask-user", A.ASK_USER),
  askModerator: writeAgent("ask-moderator", A.ASK_MODERATOR),
  askCustomer: writeAgent("ask-customer", A.ASK_CUSTOMER),
  askHttp: writeAgent("ask-http", A.ASK_HTTP),
  askSlack: writeAgent("ask-slack", A.ASK_SLACK),
  saySlack: writeAgent("say-slack", A.SAY_SLACK),
  askHttpSigned: writeAgent("ask-http-signed", A.ASK_HTTP_SIGNED),
  llm: writeAgent("llm", A.CUSTOM_LLM),
  llmTools: writeAgent("llm-tools", A.CUSTOM_LLM_TOOLS),
  env: writeAgent("env", A.ENV),
  bad: writeAgent("bad", A.BAD),
  missing: path.join(tempDir(), "missing.agent.yaml"),
};

/** The environment `askSlack` needs (`token: $env.SLACK_TOKEN`). */
export const SLACK_ENV = { SLACK_TOKEN: "xoxb-test" };

/** A valid run id no store knows. */
export const UNKNOWN_RUN = "01890a5d-ac96-774b-bcce-b302099a8057";
