import type { NextConfig } from "next";

const nextConfig: NextConfig = {
  // `agenz` loads a native addon (`native/agenz.<platform>.node`): Next must leave
  // `require("agenz")` to Node at runtime instead of bundling it. This only applies to a
  // package installed in node_modules, which is why .npmrc installs the `file:` dependency
  // as a copy (`install-links`) instead of a symlink out of the project.
  serverExternalPackages: ["agenz"],
};

export default nextConfig;
