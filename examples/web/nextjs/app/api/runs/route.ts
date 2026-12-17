import type { RunResult } from "agenz";

import { call } from "@/lib/agent-worker";
import { errorResponse, json, runInput } from "@/lib/http";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";

/** Start a run in the worker: `{ order_id, message }`. It pauses at the refund question. */
export async function POST(req: Request) {
  try {
    const input = await runInput(req);
    const { value: result, workerPid } = await call<RunResult>("run", { input });
    return json({ nextPid: process.pid, workerPid, result });
  } catch (e) {
    return errorResponse(e);
  }
}
