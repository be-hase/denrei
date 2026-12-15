import { cloudflareTest } from "@cloudflare/vitest-plugin";
import { defineConfig } from "vitest/config";

// The tests run inside the Workers runtime, with the Worker and bindings that
// cloudflare.config.ts declares for the mode `test`.
export default defineConfig({
  plugins: [cloudflareTest({ config: true })],
});
