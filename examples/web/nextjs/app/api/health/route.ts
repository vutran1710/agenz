import { call, startedWorkers } from "@/lib/agent-worker";
import { errorResponse, json } from "@/lib/http";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";

/** The Next server's pid and its worker's pid, as the worker itself reports it. */
export async function GET() {
  try {
    const { value } = await call<{ pid: number; agent: string }>("ping");
    return json({ nextPid: process.pid, workerPid: value.pid, agent: value.agent, workersStarted: startedWorkers() });
  } catch (e) {
    return errorResponse(e);
  }
}
