// rca push gateway. One deployment serves one APNs environment: deploy `--mode sandbox` for
// development builds and `--mode production` for release builds. Any other mode (the tests'
// `test`, or none for `cf dev` and `cf build`) gets a local configuration on the sandbox.
// The bundle IDs are examples: replace them with your own (docs/spec/09-setup-and-operations.md).

import { bindings, defineConfig, exports } from "cf/config";
import * as entrypoint from "./src/index.ts" with { type: "cf-worker" };

interface Deployment {
  name: string;
  apnsEnvironment: "sandbox" | "production";
  /** Rate-limit namespace IDs: any integers unique among your account's rate limiters. */
  pushNamespace: string;
  bindNamespace: string;
}

const deployments: Record<string, Deployment> = {
  sandbox: {
    name: "rca-gateway-sandbox",
    apnsEnvironment: "sandbox",
    pushNamespace: "4701",
    bindNamespace: "4711",
  },
  production: {
    name: "rca-gateway-production",
    apnsEnvironment: "production",
    pushNamespace: "4702",
    bindNamespace: "4712",
  },
};

const local: Deployment = {
  name: "rca-gateway-dev",
  apnsEnvironment: "sandbox",
  pushNamespace: "4700",
  bindNamespace: "4710",
};

export default defineConfig(({ mode }) => {
  const d = (mode !== undefined ? deployments[mode] : undefined) ?? local;
  return {
    worker: {
      name: d.name,
      compatibilityDate: "2026-12-01",
      entrypoint,
      env: {
        /** The iOS app's bundle ID. */
        TOPIC_IOS: bindings.text("com.example.rca"),
        /** The Mac app's bundle ID. */
        TOPIC_MAC: bindings.text("com.example.rca.mac"),
        APNS_ENVIRONMENT: bindings.text(d.apnsEnvironment),
        APNS_KEY_P8: bindings.secret(),
        APNS_KEY_ID: bindings.secret(),
        APNS_TEAM_ID: bindings.secret(),
        GATEWAY_KEY: bindings.secret(),
        /** 30 pushes per minute per token. Counted per Cloudflare location, so approximate. */
        PUSH_LIMITER: bindings.rateLimit({
          namespace: d.pushNamespace,
          simple: { limit: 30, period: 60 },
        }),
        /**
         * 5 unauthenticated binds per minute per client IP (/64 for IPv6), in front of the
         * Durable Object counters, so refused traffic never reaches them.
         */
        BIND_IP_LIMITER: bindings.rateLimit({
          namespace: d.bindNamespace,
          simple: { limit: 5, period: 60 },
        }),
      },
      exports: {
        /** Bind challenge and renewal counters, reached through `ctx.exports`. */
        BindLimiter: exports.durableObject({ storage: "sqlite" }),
      },
    },
  };
});
