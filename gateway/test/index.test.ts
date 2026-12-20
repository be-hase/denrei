// The Worker as deployed: its default export and its bindings.

import { exports, env as workerEnv } from "cloudflare:workers";
import { describe, expect, it } from "vitest";

describe("worker", () => {
  it("answers healthz through its default export", async () => {
    const res = await exports.default.fetch("https://gateway.example/v1/healthz");
    expect(res.status).toBe(200);
    expect(await res.text()).toBe("ok");
  });

  it("refuses relay requests when the secret is missing", async () => {
    const res = await exports.default.fetch("https://gateway.example/v1/relay", { method: "POST", body: "{}" });
    expect(res.status).toBe(500);
    expect(await res.json()).toEqual({ error: "misconfigured" });
  });

  it("gets the bindings and the Durable Object from cloudflare.config.ts", () => {
    expect(typeof workerEnv.CLIENT_IP_LIMITER.limit).toBe("function");
    expect(typeof exports.HostRoom.idFromName).toBe("function");
  });
});
