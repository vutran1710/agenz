import type { RunEvent } from "agenz";

import { streamRun } from "@/lib/agent-worker";
import { errorResponse, runInput } from "@/lib/http";

export const runtime = "nodejs";
export const dynamic = "force-dynamic";

const encoder = new TextEncoder();

function sse(type: string, data: unknown, id?: number): Uint8Array {
  return encoder.encode(`event: ${type}\n${id === undefined ? "" : `id: ${id}\n`}data: ${JSON.stringify(data)}\n\n`);
}

/**
 * Start a run in the worker and relay its events as server-sent events, one per run
 * event (`event: <type>`, `data: <the event as JSON>`), ending with `run_ended`.
 * Errors before the first event are plain JSON errors; a disconnect cancels the run.
 */
export async function POST(req: Request) {
  let run;
  let first: IteratorResult<RunEvent>;
  let events: AsyncIterator<RunEvent>;
  try {
    run = streamRun(await runInput(req));
    events = run[Symbol.asyncIterator]();
    first = await events.next();
  } catch (e) {
    return errorResponse(e);
  }
  const streamed = run;
  let pending: IteratorResult<RunEvent> | null = first;

  const body = new ReadableStream<Uint8Array>({
    async pull(controller) {
      try {
        const r = pending ?? (await events.next());
        pending = null;
        if (r.done) {
          controller.close();
          return;
        }
        controller.enqueue(sse(r.value.type, r.value, r.value.seq));
      } catch (e) {
        const message = e instanceof Error ? e.message : String(e);
        const code = (e as { code?: string }).code ?? "Internal";
        controller.enqueue(sse("error", { code, message }));
        controller.close();
      }
    },
    cancel() {
      streamed.cancel();
    },
  });
  req.signal.addEventListener("abort", () => streamed.cancel(), { once: true });

  return new Response(body, {
    headers: {
      "content-type": "text/event-stream; charset=utf-8",
      "cache-control": "no-cache, no-transform",
      "x-next-pid": String(process.pid),
      "x-worker-pid": String(streamed.workerPid ?? ""),
    },
  });
}
