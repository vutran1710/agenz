import type { RunResult } from "agenz";

import { reader } from "@/lib/agent-reader";
import { call } from "@/lib/agent-worker";
import { BadRequest, errorResponse, json } from "@/lib/http";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";

/**
 * Read a run. `?wait=<seconds>` waits until it is terminal or the time is up.
 *
 * By default the Next server reads the sqlite store itself, through a read-only agent in
 * this process: no worker involved. `?via=worker` asks the worker instead.
 */
export async function GET(req: Request, { params }: { params: Promise<{ id: string }> }) {
  try {
    const { id } = await params;
    const url = new URL(req.url);
    const wait = url.searchParams.get("wait");
    const seconds = wait === null ? null : Number(wait);
    if (seconds !== null && !(Number.isFinite(seconds) && seconds >= 0 && seconds <= 300)) {
      throw new BadRequest("wait must be a number of seconds, 0 to 300");
    }
    const timeoutMs = seconds === null ? null : Math.round(seconds * 1000);

    if (url.searchParams.get("via") === "worker") {
      const { value: result, workerPid } =
        timeoutMs === null
          ? await call<RunResult | null>("get", { runId: id })
          : await call<RunResult | null>("wait", { runId: id, timeoutMs });
      if (!result) return json({ error: { code: "UnknownRun", message: `no run ${id}` }, nextPid: process.pid }, 404);
      return json({ nextPid: process.pid, workerPid, readBy: "worker", result });
    }

    const agent = await reader();
    const result = timeoutMs === null ? await agent.get(id) : await agent.wait(id, { timeout: timeoutMs / 1000 });
    if (!result) return json({ error: { code: "UnknownRun", message: `no run ${id}` }, nextPid: process.pid }, 404);
    return json({ nextPid: process.pid, readBy: "next", result });
  } catch (e) {
    return errorResponse(e);
  }
}
