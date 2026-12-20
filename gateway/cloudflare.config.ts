// denrei push gateway. One deployment serves one APNs environment: deploy `--mode sandbox` for
// development builds and `--mode production` for release builds. The modes `test` (the
// tests) and `development` (`cf dev`) get a local Worker on the sandbox. Any other mode is
// refused, so a typo can't pick a Worker. Always pass `--mode`: without it, `cf build` and
// `cf deploy` use Vite's default, `production`.
// The bundle IDs and the rate-limit namespaces of each mode are in modes.ts.

import { bindings, defineConfig, exports } from "cf/config";
import { deploymentFor } from "./modes.ts";
import * as entrypoint from "./src/index.ts" with { type: "cf-worker" };

export default defineConfig(({ mode }) => {
  const d = deploymentFor(mode);
  return {
    worker: {
      name: d.name,
      compatibilityDate: "2026-12-01",
      entrypoint,
      // Set on every deploy, so the dashboard can't leave them otherwise. Without Workers
      // Logs, and with no Logpush, nothing keeps the Worker's logs or traces.
      logpush: false,
      observability: {
        enabled: d.logs,
        logs: { enabled: d.logs, persist: d.logs, invocationLogs: d.logs },
        traces: { enabled: false, persist: false },
      },
      env: {
        /** The iOS app's bundle ID. */
        TOPIC_IOS: bindings.text(d.topicIos),
        /** The Mac app's bundle ID. */
        TOPIC_MAC: bindings.text(d.topicMac),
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
        /**
         * 600 POSTs per minute per client IP (/64 for IPv6), across the POST endpoints, before the
         * body is read or any signature is checked. Counted per Cloudflare location.
         */
        CLIENT_IP_LIMITER: bindings.rateLimit({
          namespace: d.clientNamespace,
          simple: { limit: 600, period: 60 },
        }),
      },
      exports: {
        /** Bind challenge and renewal counters, reached through `ctx.exports`. */
        BindLimiter: exports.durableObject({ storage: "sqlite" }),
        /** One per host: the relay connection of its daemon (src/room.ts). Stores nothing. */
        HostRoom: exports.durableObject({ storage: "sqlite" }),
      },
    },
  };
});
