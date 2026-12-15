import { cloudflareTest } from "@cloudflare/vitest-plugin";
import { defineConfig } from "vitest/config";

export default defineConfig({
  test: {
    projects: [
      {
        // The Worker's tests run inside the Workers runtime, with the Worker and bindings that
        // cloudflare.config.ts declares for the mode `test`.
        plugins: [cloudflareTest({ config: true })],
        test: { name: "worker", include: ["test/**/*.test.ts"] },
      },
      {
        // The deployment scripts and the modes, in Node.
        test: { name: "node", include: ["test-node/**/*.test.mjs"], environment: "node" },
      },
    ],
  },
});
