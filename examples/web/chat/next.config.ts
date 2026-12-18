import type { NextConfig } from "next";

// `agenz` loads a native addon: Node requires it at runtime instead of Next bundling it.
const nextConfig: NextConfig = { serverExternalPackages: ["agenz"] };

export default nextConfig;
