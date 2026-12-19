import { check } from "../../desk";

export const runtime = "nodejs";

/** Saving the agent file in the page: what is wrong with it, if anything. */
export async function POST(req: Request) {
  const { yaml } = (await req.json()) as { yaml: string };
  return Response.json({ diagnostics: await check(yaml) });
}
