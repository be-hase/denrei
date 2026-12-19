// POST /v1/bind/child: bindings for Live Activity tokens under the app's own `ios` binding.

import { beforeAll, describe, expect, it } from "vitest";
import { fromUtf8 } from "../src/bytes";
import { CTX_BINDING, childMessage, signedBytes } from "../src/canonical";
import { p256Sign } from "../src/crypto";
import { handle } from "../src/handlers";
import type { Signed } from "../src/objects";
import {
  type KeyPair,
  T0,
  TOPIC_IOS,
  TOPIC_MAC,
  V,
  b64url,
  fakeApns,
  gateway,
  issueAddress,
  issueBinding,
  newPair,
  post,
  pushBody,
  randomId,
  randomToken,
  testDeps,
  testEnv,
  unb64url,
} from "./helpers";

const NOW = T0 + 100;
const DAY = 86_400;

let device: KeyPair;
let host: KeyPair;

beforeAll(async () => {
  device = await newPair();
  host = await newPair();
});

async function parentBinding(
  over: { app?: string; topic?: string; env?: string; expires?: number; owner?: KeyPair } = {},
): Promise<Signed> {
  return issueBinding({
    token: randomToken(),
    app: over.app ?? "ios",
    topic: over.topic ?? TOPIC_IOS,
    owner: (over.owner ?? device).raw,
    ...(over.env !== undefined ? { env: over.env } : {}),
    ...(over.expires !== undefined ? { expires: over.expires } : {}),
  });
}

async function request(
  parent: Signed,
  opts: { app?: string; token?: string; t?: number; signer?: KeyPair } = {},
): Promise<Record<string, unknown>> {
  const app = opts.app ?? "ios-liveactivity";
  const token = opts.token ?? randomToken();
  const t = opts.t ?? NOW - 10;
  const sig = b64url(await p256Sign((opts.signer ?? device).priv, childMessage(parent.sig, app, token, t)));
  return { token, app, parent, t, sig };
}

async function child(body: unknown, now = NOW) {
  const apns = fakeApns();
  const res = await handle(post("/v1/bind/child", body), await testEnv(), testDeps({ now: () => now, fetch: apns.fetch }));
  return { res, apns };
}

const bodyOf = (b: Signed) => JSON.parse(fromUtf8(unb64url(b.body)!)) as Record<string, unknown>;

describe("POST /v1/bind/child", () => {
  it("signs a child binding for the parent's owner, without pushing anything, the same each time", async () => {
    const parent = await parentBinding();
    for (const app of ["ios-liveactivity", "ios-start"]) {
      const req = await request(parent, { app });
      const { res, apns } = await child(req);
      expect(res.status).toBe(200);
      expect(apns.calls).toHaveLength(0);
      const { binding } = (await res.json()) as { binding: Signed };
      expect(bodyOf(binding)).toEqual({
        v: 1,
        token: req.token,
        app,
        env: "sandbox",
        topic: TOPIC_IOS,
        owner: device.raw,
        issued: NOW - 10,
        // The parent's expiry comes first.
        expires: T0 + 400 * DAY,
      });
      const g = await gateway();
      expect(await g.verify(signedBytes(CTX_BINDING, binding.body), unb64url(binding.sig)!)).toBe(true);
      const again = await child(req, NOW + 200);
      expect(await again.res.json()).toEqual({ binding });
    }
  });

  it("lasts 400 days when the parent outlives that", async () => {
    const parent = await parentBinding({ expires: T0 + 1000 * DAY });
    const { res } = await child(await request(parent));
    const { binding } = (await res.json()) as { binding: Signed };
    expect(bodyOf(binding).expires).toBe(NOW - 10 + 400 * DAY);
  });

  it("gives bindings that live activity pushes can use", async () => {
    const parent = await parentBinding();
    const { res } = await child(await request(parent, { app: "ios-start" }));
    const { binding } = (await res.json()) as { binding: Signed };
    const address = await issueAddress(device, binding, host.raw);
    const start = {
      id: randomId(),
      kind: "liveactivity",
      expires: NOW + 60,
      payload: {
        event: "start",
        timestamp: NOW,
        "content-state": { v: 1, state: "needs_you" },
        "attributes-type": "DenreiActivityAttributes",
        attributes: { host: "h", ref: "r" },
        alert: { title: "Claude", body: { "loc-key": "A session needs you" } },
        relevance: 100,
        priority: 10,
        "input-push-token": true,
      },
    };
    const apns = fakeApns();
    const r = await handle(
      post("/v1/push", await pushBody(host, address, start)),
      await testEnv(),
      testDeps({ now: () => NOW, fetch: apns.fetch }),
    );
    expect(r.status).toBe(200);
    expect(apns.calls[0]!.headers["apns-topic"]).toBe(`${TOPIC_IOS}.push-type.liveactivity`);
    expect((apns.calls[0]!.payload as { aps: Record<string, unknown> }).aps["relevance-score"]).toBe(100);
  });

  it("refuses requests that don't check out", async () => {
    const parent = await parentBinding();
    const other = await newPair();
    const ok = await request(parent);
    const cases: [Record<string, unknown> | string, number][] = [
      // Signed by someone other than the parent's owner.
      [await request(parent, { signer: other }), 403],
      // A signature over other fields.
      [{ ...ok, token: randomToken() }, 403],
      [{ ...ok, app: "ios-start" }, 403],
      [{ ...ok, t: (ok.t as number) + 1 }, 403],
      // Not fresh, or ahead.
      [await request(parent, { t: NOW - 600 }), 403],
      [await request(parent, { t: NOW + 61 }), 403],
      // Parents that aren't the app's own `ios` binding of this deployment, or have expired.
      [await request(await parentBinding({ app: "mac", topic: TOPIC_MAC })), 403],
      [await request(await parentBinding({ app: "ios-start" })), 403],
      [await request(await parentBinding({ topic: "other.topic" })), 403],
      [await request(await parentBinding({ env: "production" })), 403],
      [await request(await parentBinding({ expires: NOW })), 403],
      [await request({ body: parent.body, sig: b64url(new Uint8Array(64)) }), 403],
      // Malformed.
      [await request(parent, { app: "ios" }), 400],
      [await request(parent, { app: "mac" }), 400],
      [await request(parent, { token: "ABCD" }), 400],
      [{ ...ok, parent: "x" }, 400],
      [{ ...ok, t: "1" }, 400],
      [{ ...ok, sig: 7 }, 400],
      ["[]", 400],
    ];
    for (const [b, status] of cases) {
      const { res, apns } = await child(b);
      expect([b, res.status]).toEqual([b, status]);
      expect(apns.calls).toHaveLength(0);
    }
  });

  it("allows 60 child bindings per parent token per hour", async () => {
    const parent = await parentBinding();
    for (let i = 0; i < 60; i++) {
      expect((await child(await request(parent))).res.status).toBe(200);
    }
    const { res } = await child(await request(parent));
    expect(res.status).toBe(429);
    expect(Number(res.headers.get("retry-after"))).toBeGreaterThan(0);
    // Another parent token has its own budget.
    expect((await child(await request(await parentBinding()))).res.status).toBe(200);
  });

  it("issue the vectors' child binding", async () => {
    const c = V.child;
    const { res } = await child({ token: c.token, app: c.app, parent: c.parent, t: c.t, sig: c.sig }, c.t + 10);
    expect(res.status).toBe(200);
    expect(await res.json()).toEqual({ binding: c.binding });
    expect(fromUtf8(unb64url(c.binding.body)!)).toBe(c.binding_json);
  });
});
