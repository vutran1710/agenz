import type { RunResult } from "agenz";

import { call } from "@/lib/agent-worker";
import { BadRequest, body, errorResponse, json } from "@/lib/http";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";

/**
 * Answer a paused run in the worker: `{ answers: { "decide.on.ask": "Approve" } }`.
 * 400 invalid answer, 404 unknown run, 409 not paused (or another process resumed it first).
 */
export async function POST(req: Request, { params }: { params: Promise<{ id: string }> }) {
  try {
    const { id } = await params;
    const { answers } = await body(req);
    if (!answers || typeof answers !== "object" || Array.isArray(answers)) {
      throw new BadRequest("expected { answers: { <ask key>: <answer> } }");
    }
    const { value: result, workerPid } = await call<RunResult>("resume", { runId: id, answers });
    return json({ nextPid: process.pid, workerPid, result });
  } catch (e) {
    return errorResponse(e);
  }
}
