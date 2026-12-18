import type { NextConfig } from "next";

const nextConfig: NextConfig = {
  // A self-contained server bundle, so the production image needs no node_modules.
  output: "standalone",
  images: {
    remotePatterns: [
      { protocol: "https", hostname: "**" },
    ],
  },
  turbopack: {
    root: __dirname,
  },
};

export default nextConfig;
