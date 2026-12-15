import { cloudflare } from "@cloudflare/vite-plugin";
import { defineConfig } from "vite";

// The bundler behind `cf build`, `cf dev` and `cf deploy`. The Worker, its bindings and its
// modes are in cloudflare.config.ts; Env is written by hand in src/config.ts and checked
// against the config in test/config-types.ts.
export default defineConfig({
  plugins: [cloudflare({ types: { generate: false } })],
});
