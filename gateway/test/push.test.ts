// POST /v1/push: the checks in their order, and the responses.

import { beforeAll, describe, expect, it } from "vitest";
import { CTX_REQUEST } from "../src/canonical";
import { handle } from "../src/handlers";
import type { Signed } from "../src/objects";
import {
  DEVICE_ID,
  HOST_ID,
  type KeyPair,
  T0,
  apnsError,
  fakeApns,
  issueAddress,
  issueBinding,
  memoryPushLimits,
  newPair,
  post,
  pushBody,
  randomId,
  randomToken,
  sealP256,
  testDeps,
  testEnv,
  TOPIC_IOS,
  TOPIC_MAC,
} from "./helpers";

const NOW = T0 + 100;

let host: KeyPair;
let device: KeyPair;
let stranger: KeyPair;

beforeAll(async () => {
  host = await newPair();
  device = await newPair();
  stranger = await newPair();
});

/** A Mac app binding owned by `host`, and an address for `device`. */
async function macAddress(
  opts: { token?: string; purpose?: string; expires?: number; bindingExpires?: number; topic?: string; env?: string } = {},
) {
  const binding = await issueBinding({
    token: opts.token ?? randomToken(),
    app: "mac",
    topic: opts.topic ?? TOPIC_MAC,
    owner: host.raw,
    ...(opts.env !== undefined ? { env: opts.env } : {}),
    ...(opts.bindingExpires !== undefined ? { expires: opts.bindingExpires } : {}),
  });
  return issueAddress(host, binding, device.raw, opts.purpose ?? "peer", opts.expires ?? T0 + 30 * 86_400);
}

/** An iOS binding of `app` owned by `device`, and an address for `host`. */
async function iosAddress(app: string) {
  const binding = await issueBinding({ token: randomToken(), app, topic: TOPIC_IOS, owner: device.raw });
  return issueAddress(device, binding, host.raw);
}

function sealed(extra: Record<string, unknown> = {}) {
  return { id: randomId(), kind: "sealed", urgent: true, from: DEVICE_ID, expires: NOW + 600, payload: "c2VhbGVk", ...extra };
}

async function send(body: unknown, over: Parameters<typeof testDeps>[0] = {}) {
  const apns = fakeApns();
  const deps = testDeps({ now: () => NOW, fetch: apns.fetch, ...over });
  const res = await handle(post("/v1/push", body), await testEnv(), deps);
  return { res, apns, deps, json: (await res.clone().json()) as Record<string, unknown> };
}

describe("POST /v1/push", () => {
  it("sends a valid push", async () => {
    const { res, apns } = await send(await pushBody(device, await macAddress(), sealed()));
    expect(res.status).toBe(200);
    expect(apns.calls).toHaveLength(1);
    expect(apns.calls[0]!.headers.authorization).toMatch(/^bearer [\w-]+\.[\w-]+\.[\w-]+$/);
  });

  it("lets APNs keep a push at most 600 s, and no longer than the address and binding", async () => {
    const at = async (address: Signed, expires: number) => {
      const { res, apns } = await send(await pushBody(device, address, sealed({ expires })));
      expect(res.status).toBe(200);
      return Number(apns.calls[0]!.headers["apns-expiration"]);
    };
    const address = await macAddress();
    expect(await at(address, NOW + 300)).toBe(NOW + 300);
    // Accepted with a minute of clock difference, but stored for 600 s at most.
    expect(await at(address, NOW + 660)).toBe(NOW + 600);
    expect(await at(await macAddress({ expires: NOW + 100 }), NOW + 600)).toBe(NOW + 100);
    expect(await at(await macAddress({ bindingExpires: NOW + 50 }), NOW + 600)).toBe(NOW + 50);
  });

  it("passes the collapse id", async () => {
    const { res, apns } = await send(await pushBody(device, await macAddress(), sealed({ collapse: "appr:abc" })));
    expect(res.status).toBe(200);
    expect(apns.calls[0]!.headers["apns-collapse-id"]).toBe("appr:abc");
  });

  describe("refuses as malformed (400)", () => {
    it("non-JSON and missing parts", async () => {
      expect((await send("{")).res.status).toBe(400);
      expect((await send({ address: {} })).res.status).toBe(400);
      expect((await send([])).res.status).toBe(400);
    });

    it("a request body that doesn't parse after its signature checks", async () => {
      const address = await macAddress();
      const request = await sealP256(device.priv, CTX_REQUEST, { address_sig: address.sig, kind: "sealed" });
      expect((await send({ address, request })).res.status).toBe(400);
    });

    it("bad fields", async () => {
      const address = await macAddress();
      for (const extra of [
        { id: "short" },
        { kind: "smoke" },
        { urgent: "yes" },
        { from: "NOT-AN-ID" },
        { payload: "not base64url!" },
        { collapse: "x".repeat(65) },
        { collapse: "é" },
        { expires: -1 },
      ]) {
        const { res } = await send(await pushBody(device, address, sealed(extra)));
        expect(res.status, JSON.stringify(extra)).toBe(400);
      }
    });
  });

  describe("refuses what doesn't check out (403)", () => {
    it("a binding the gateway didn't sign", async () => {
      const real = await issueBinding({ token: randomToken(), app: "mac", topic: TOPIC_MAC, owner: host.raw });
      const forged: Signed = { body: real.body, sig: (await issueBinding({ token: randomToken(), app: "mac", topic: TOPIC_MAC, owner: host.raw })).sig };
      const address = await issueAddress(host, forged, device.raw);
      const { res, json } = await send(await pushBody(device, address, sealed()));
      expect(res.status).toBe(403);
      expect(json.error).toBe("binding signature");
    });

    it("an expired binding, and one for another deployment", async () => {
      for (const [opts, reason] of [
        [{ bindingExpires: NOW }, "binding expired"],
        [{ env: "production" }, "binding for another deployment"],
        [{ topic: "com.other.app" }, "binding for another deployment"],
      ] as const) {
        const { res, json } = await send(await pushBody(device, await macAddress(opts), sealed()));
        expect(res.status).toBe(403);
        expect(json.error).toBe(reason);
      }
    });

    it("an address not signed by the binding's owner", async () => {
      const binding = await issueBinding({ token: randomToken(), app: "mac", topic: TOPIC_MAC, owner: host.raw });
      const address = await issueAddress(stranger, binding, device.raw);
      const { res, json } = await send(await pushBody(device, address, sealed()));
      expect(res.status).toBe(403);
      expect(json.error).toBe("address signature");
    });

    it("an expired address", async () => {
      const { res, json } = await send(await pushBody(device, await macAddress({ expires: NOW }), sealed()));
      expect(res.status).toBe(403);
      expect(json.error).toBe("address expired");
    });

    it("a request not signed by the address's sender", async () => {
      const { res, json } = await send(await pushBody(stranger, await macAddress(), sealed()));
      expect(res.status).toBe(403);
      expect(json.error).toBe("request signature");
    });

    it("a request for another address", async () => {
      // Both addresses name the same sender, so the request's signature checks out.
      const a1 = await macAddress();
      const a2 = await macAddress();
      const body = await pushBody(device, a1, sealed());
      const { res, json } = await send({ address: a2, request: body.request });
      expect(res.status).toBe(403);
      expect(json.error).toBe("request for another address");
    });

    it("an expired request, or one that expires too late", async () => {
      const address = await macAddress();
      for (const [expires, reason] of [
        [NOW, "request expired"],
        [NOW - 1, "request expired"],
        [NOW + 600 + 61, "request expires too late"],
      ] as const) {
        const { res, json } = await send(await pushBody(device, address, sealed({ expires })));
        expect(res.status).toBe(403);
        expect(json.error).toBe(reason);
      }
      // A minute of clock difference is tolerated.
      expect((await send(await pushBody(device, address, sealed({ expires: NOW + 660 })))).res.status).toBe(200);
    });

    it("a pairing address for anything but sealed", async () => {
      const address = await macAddress({ purpose: "pair" });
      expect((await send(await pushBody(device, address, sealed()))).res.status).toBe(200);
      const { res } = await send(await pushBody(device, address, { id: randomId(), kind: "background", expires: NOW + 60 }));
      expect(res.status).toBe(403);
    });

    it("kinds the binding's app doesn't take", async () => {
      const alert = {
        id: randomId(),
        kind: "alert",
        from: HOST_ID,
        expires: NOW + 60,
        alert: { thread: "t", level: "active", priority: 10 },
        payload: "c2VhbGVk",
      };
      expect((await send(await pushBody(device, await macAddress(), alert))).res.status).toBe(403);
      expect((await send(await pushBody(host, await iosAddress("ios"), alert))).res.status).toBe(200);
      expect((await send(await pushBody(host, await iosAddress("ios-liveactivity"), alert))).res.status).toBe(403);
    });
  });

  it("sends live activity pushes with child bindings", async () => {
    const update = {
      id: randomId(),
      kind: "liveactivity",
      expires: NOW + 60,
      payload: { event: "update", timestamp: NOW, "content-state": { state: "running" } },
    };
    const { res, apns } = await send(await pushBody(host, await iosAddress("ios-liveactivity"), update));
    expect(res.status).toBe(200);
    expect(apns.calls[0]!.headers["apns-topic"]).toBe(`${TOPIC_IOS}.push-type.liveactivity`);
    expect(apns.calls[0]!.headers["apns-push-type"]).toBe("liveactivity");
    const start = { ...update, payload: { ...update.payload, event: "start" } };
    expect((await send(await pushBody(host, await iosAddress("ios-liveactivity"), start))).res.status).toBe(400);
  });

  describe("sizes (413)", () => {
    it("a request body over 8 KiB", async () => {
      const body = await pushBody(device, await macAddress(), sealed({ payload: "A".repeat(9000) }));
      expect((await send(body)).res.status).toBe(413);
      const declared = new Request("https://gateway.example/v1/push", {
        method: "POST",
        headers: { "content-length": "9000" },
        body: "x".repeat(9000),
      });
      expect((await handle(declared, await testEnv(), testDeps())).status).toBe(413);
    });

    it("an APNs payload over 4096 bytes", async () => {
      const address = await macAddress();
      // The fixed parts of a quiet push's payload take 88 bytes around the sealed text, so a
      // text of 4008 characters fills it exactly. The next one base64url can have is 2 longer.
      const fits = await send(await pushBody(device, address, sealed({ urgent: false, payload: "A".repeat(4096 - 88) })));
      expect(fits.res.status).toBe(200);
      expect(fits.apns.calls[0]!.body.length).toBe(4096);
      const over = await send(await pushBody(device, address, sealed({ urgent: false, payload: "A".repeat(4096 - 86) })));
      expect(over.res.status).toBe(413);
      expect(over.apns.calls).toHaveLength(0);
    });
  });

  it("limits pushes per token (429), after the checks", async () => {
    const limits = memoryPushLimits(30);
    const address = await macAddress();
    const deps = { pushLimits: limits };
    for (let i = 0; i < 30; i++) {
      expect((await send(await pushBody(device, address, sealed()), deps)).res.status).toBe(200);
    }
    const { res } = await send(await pushBody(device, address, sealed()), deps);
    expect(res.status).toBe(429);
    expect(res.headers.get("retry-after")).toBe("60");
    // A request that fails its checks doesn't count.
    const before = [...limits.counts.values()].reduce((a, b) => a + b, 0);
    await send(await pushBody(stranger, address, sealed()), deps);
    expect([...limits.counts.values()].reduce((a, b) => a + b, 0)).toBe(before);
  });

  describe("APNs failures", () => {
    const cases: [Response, number, unknown][] = [
      [apnsError(410, "Unregistered"), 410, { error: "Unregistered" }],
      [apnsError(400, "BadDeviceToken"), 410, { error: "Unregistered" }],
      [apnsError(400, "BadCollapseId"), 502, { error: "APNs", reason: "BadCollapseId" }],
      [apnsError(500, "InternalServerError"), 502, { error: "APNs", reason: "InternalServerError" }],
      [apnsError(429, "TooManyRequests"), 502, { error: "APNs", reason: "TooManyRequests" }],
      [new Response("not json", { status: 503 }), 502, { error: "APNs", reason: "" }],
    ];
    it.each(cases)("%#", async (apnsRes, status, json) => {
      const apns = fakeApns(() => apnsRes);
      const r = await send(await pushBody(device, await macAddress(), sealed()), { fetch: apns.fetch });
      expect(r.res.status).toBe(status);
      expect(r.json).toEqual(json);
    });

    it("an unreachable APNs", async () => {
      const failing = (async () => {
        throw new TypeError("network");
      }) as typeof fetch;
      const r = await send(await pushBody(device, await macAddress(), sealed()), { fetch: failing });
      expect(r.res.status).toBe(502);
    });
  });

  it("logs no tokens or payloads", async () => {
    const token = randomToken();
    const { deps } = await send(await pushBody(device, await macAddress({ token }), sealed()));
    const logged = JSON.stringify(deps.logs);
    expect(logged).not.toContain(token);
    expect(logged).not.toContain("c2VhbGVk");
    expect(deps.logs[0]).toMatchObject({ path: "/v1/push", status: 200, kind: "sealed" });
  });
});

describe("routing", () => {
  it("answers healthz", async () => {
    const res = await handle(new Request("https://gateway.example/v1/healthz"), await testEnv(), testDeps());
    expect(res.status).toBe(200);
    expect(await res.text()).toBe("ok");
  });

  it("answers 404 and 405", async () => {
    const env = await testEnv();
    expect((await handle(new Request("https://gateway.example/v1/nope"), env, testDeps())).status).toBe(404);
    expect((await handle(new Request("https://gateway.example/v1/push"), env, testDeps())).status).toBe(405);
    expect((await handle(new Request("https://gateway.example/v1/bind/child"), env, testDeps())).status).toBe(405);
  });

  it("answers 500 when misconfigured", async () => {
    const res = await handle(post("/v1/push", {}), await testEnv({ GATEWAY_KEY: "" }), testDeps());
    expect(res.status).toBe(500);
    const bad = await handle(post("/v1/push", {}), await testEnv({ APNS_ENVIRONMENT: "staging" }), testDeps());
    expect(bad.status).toBe(500);
  });
});
