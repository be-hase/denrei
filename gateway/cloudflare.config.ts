// denrei gateway. Two deployments: `--mode sandbox` serves development builds and
// `--mode production` serves release builds. The modes `test` (the tests) and `development`
// (`cf dev`) get a local Worker. Any other mode is refused, so a typo can't pick a Worker.
// Always pass `--mode`: without it, `cf build` and `cf deploy` use Vite's default,
// `production`. The names and the rate-limit namespace of each mode are in modes.ts.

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
        LIMIT_KEY: bindings.secret(),
        // Notifications. `cf deploy` wants a value for each. With one that is "unset" the
        // relay works, and /v1/notify answers 500 to what needs it.
        NOTIFY_KEY: bindings.secret(),
        APNS_KEY: bindings.secret(),
        APNS_KEY_ID: bindings.secret(),
        APNS_TEAM_ID: bindings.secret(),
        FCM_KEY: bindings.secret(),
        /** The apps' bundle identifiers and package names: no secret, but each deployment's own. */
        NOTIFY_APPS: bindings.secret(),
        /**
         * 600 POSTs and host connections per minute per client IP (/64 for IPv6), before the body is read or any
         * signature is checked. Counted per Cloudflare location.
         */
        CLIENT_IP_LIMITER: bindings.rateLimit({
          namespace: d.clientNamespace,
          simple: { limit: 600, period: 60 },
        }),
        /** 60 notifications per minute per host, and per token. Counted per location too. */
        NOTIFY_LIMITER: bindings.rateLimit({
          namespace: d.notifyNamespace,
          simple: { limit: 60, period: 60 },
        }),
      },
      exports: {
        /** One per host: the relay connection of its daemon (src/room.ts). Stores nothing. */
        HostRoom: exports.durableObject({ storage: "sqlite" }),
        /** A deleted class: a deployment that had it drops its namespace and data. */
        BindLimiter: exports.durableObject({ state: "deleted" }),
      },
    },
  };
});
