// The Worker as deployed: its default export and its bindings.

import { exports, env as workerEnv } from "cloudflare:workers";
import { describe, expect, it } from "vitest";
import { pushLimits } from "../src/limits";

describe("worker", () => {
  it("answers healthz through its default export", async () => {
    const res = await exports.default.fetch("https://gateway.example/v1/healthz");
    expect(res.status).toBe(200);
    expect(await res.text()).toBe("ok");
  });

  it("refuses requests before it reaches APNs when the secrets are missing", async () => {
    const res = await exports.default.fetch("https://gateway.example/v1/push", { method: "POST", body: "{}" });
    expect(res.status).toBe(500);
    expect(await res.json()).toEqual({ error: "misconfigured" });
  });

  it("limits pushes with the rate-limit binding", async () => {
    const limits = pushLimits(workerEnv.PUSH_LIMITER);
    for (let i = 0; i < 30; i++) expect((await limits.take("token-a")).ok).toBe(true);
    expect(await limits.take("token-a")).toEqual({ ok: false, retryAfter: 60 });
    expect((await limits.take("token-b")).ok).toBe(true);
  });

  it("gets the bindings and the Durable Object from cloudflare.config.ts", () => {
    expect(workerEnv.TOPIC_IOS).toBe("com.example.denrei");
    expect(workerEnv.TOPIC_MAC).toBe("com.example.denrei.mac");
    expect(workerEnv.APNS_ENVIRONMENT).toBe("sandbox");
    expect(typeof workerEnv.BIND_IP_LIMITER.limit).toBe("function");
    expect(typeof workerEnv.CLIENT_IP_LIMITER.limit).toBe("function");
    expect(typeof exports.BindLimiter.idFromName).toBe("function");
  });
});
