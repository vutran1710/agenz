import { Demo } from "./demo";
import { check, SHIPPED } from "./desk";

export const dynamic = "force-dynamic";

export default async function Page() {
  const { graph } = await check(SHIPPED);
  return <Demo shipped={SHIPPED} shippedGraph={graph ?? ""} />;
}
