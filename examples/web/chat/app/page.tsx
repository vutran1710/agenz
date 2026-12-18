import { readFile } from "node:fs/promises";
import path from "node:path";

import { Demo } from "./demo";
import { graphOf } from "./graph";

export default async function Page() {
  const yaml = await readFile(path.join(process.cwd(), "refund-desk.agent.yaml"), "utf8");
  return <Demo yaml={yaml} graph={graphOf(yaml)} />;
}
