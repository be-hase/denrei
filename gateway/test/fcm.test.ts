// `POST /v1/notify` for an Android device, against the vectors and a Google of the tests' own.

import { describe, expect, it } from "vitest";
import { ACCESS_REUSE } from "../src/fcm";
import { handle } from "../src/handlers";
import { KEPT, MAX_MESSAGE, data } from "../src/notify";
import { fcmAccount, post, testDeps, testEnv, unb64url, utf8, vectors } from "./helpers";

const N = vectors.notify;
const TOKEN = "https://oauth2.googleapis.com/token";

type Answer = { status?: number; body?: unknown; headers?: Record<string, string> };

/** A Google that gives access tokens, `t1` first, and answers as told. */
function google(answer: Answer = {}, token: Answer = {}) {
  const sent: { url: string; headers: Headers; body: string }[] = [];
  let tokens = 0;
  const fetcher = (async (url: string, init: RequestInit) => {
    sent.push({ url, headers: new Headers(init.headers), body: init.body as string });
    const a = url === TOKEN ? { body: { access_token: `t${++tokens}`, expires_in: 3599 }, ...token } : { body: { name: "m" }, ...answer };
    return new Response(JSON.stringify(a.body), { status: a.status ?? 200, headers: a.headers ?? {} });
  }) as unknown as typeof fetch;
  return { sent, fetch: fetcher, asked: () => sent.filter((s) => s.url === TOKEN), pushes: () => sent.filter((s) => s.url !== TOKEN) };
}

/** Each with a key of its own, as an access token is kept for the key it is by. */
async function send(service: Pick<ReturnType<typeof google>, "fetch">, over: { env?: Record<string, unknown>; now?: number; fresh?: boolean } = {}) {
  const deps = testDeps({ now: () => over.now ?? N.now, fetch: service.fetch });
  const account = (await fcmAccount()).json;
  const env = { FCM_KEY: over.fresh === false ? account : account + " ".repeat(++runs), ...over.env };
  const res = await handle(post("/v1/notify", N.fcm.body), await testEnv(env), deps);
  return { status: res.status, body: await res.json(), retry: res.headers.get("retry-after"), logs: deps.logs };
}
let runs = 0;

const failed = (status: number, errorCode: string, headers: Record<string, string> = {}): Answer => ({
  status,
  headers,
  body: { error: { code: status, status: "X", details: [{ "@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError", errorCode }] } },
});

describe("a notification for Android", () => {
  it("goes to FCM as data alone, for the app to open", async () => {
    const g = google();
    expect(await send(g)).toMatchObject({ status: 200, body: { sent: true } });
    const [push] = g.pushes();
    expect(push!.url).toBe("https://fcm.googleapis.com/v1/projects/app-1/messages:send");
    expect(push!.headers.get("authorization")).toBe("Bearer t1");
    expect(JSON.parse(push!.body)).toEqual({
      message: {
        fid: N.fcm.installation,
        android: { priority: "HIGH", ttl: `${KEPT}s`, restricted_package_name: "app.example" },
        data: { host: N.host_id, message: N.content.message, replaces: JSON.parse(N.request_json).replaces },
      },
    });
  });

  it("asks for an access token as the service account", async () => {
    const g = google();
    await send(g);
    const form = new URLSearchParams(g.asked()[0]!.body);
    expect(form.get("grant_type")).toBe("urn:ietf:params:oauth:grant-type:jwt-bearer");
    const [head, claims, sig] = form.get("assertion")!.split(".") as [string, string, string];
    const read = (part: string) => JSON.parse(new TextDecoder().decode(unb64url(part)!));
    expect(read(head)).toEqual({ alg: "RS256", typ: "JWT" });
    expect(read(claims)).toEqual({
      iss: "send@app-1.example",
      scope: "https://www.googleapis.com/auth/firebase.messaging",
      aud: TOKEN,
      iat: N.now,
      exp: N.now + 3600,
    });
    const { pub } = await fcmAccount();
    expect(await crypto.subtle.verify("RSASSA-PKCS1-v1_5", pub, unb64url(sig)!, utf8(`${head}.${claims}`))).toBe(true);
  });

  it("uses an access token again, and asks for another when FCM refuses it", async () => {
    const g = google();
    await send(g);
    await send(g, { fresh: true });
    expect(g.asked().length).toBe(2);
    const same = { env: { FCM_KEY: (await fcmAccount()).json } };
    const h = google();
    await send(h, same);
    await send(h, { ...same, now: N.now + 200 });
    expect([h.asked().length, h.pushes().length]).toEqual([1, 2]);
    expect(await send(google(failed(401, "")), same)).toMatchObject({ status: 503, retry: "5" });
    await send(h, same);
    expect(h.asked().length).toBe(2);
    expect(ACCESS_REUSE).toBeLessThan(3600);
  });

  it("fits what FCM takes with the largest message", async () => {
    const all = await data({ host: JSON.parse(N.fcm.address_json).host, message: "A".repeat(MAX_MESSAGE), replaces: "A".repeat(22) });
    expect(Object.entries(all).flat().join("").length).toBeLessThanOrEqual(4096);
  });
});

describe("what FCM answers", () => {
  it("an app that is gone, or is another project's", async () => {
    for (const [status, code] of [[404, "UNREGISTERED"], [403, "SENDER_ID_MISMATCH"]] as const) {
      const r = await send(google(failed(status, code)));
      expect([r.status, r.body]).toEqual([410, { error: "gone" }]);
      expect(r.logs[0]).toMatchObject({ service: "fcm", push: `${status} ${code}` });
    }
  });

  it("not now", async () => {
    expect(await send(google(failed(503, "UNAVAILABLE", { "retry-after": "20" })))).toMatchObject({ status: 503, retry: "20" });
    expect(await send(google(failed(500, "INTERNAL")))).toMatchObject({ status: 503, retry: "15" });
    expect(await send(google(failed(429, "QUOTA_EXCEEDED")))).toMatchObject({ status: 503, retry: "60" });
    expect(await send(google({}, { status: 503 }))).toMatchObject({ status: 503, retry: "15" });
    expect(await send({ fetch: (() => Promise.reject(new Error("net"))) as typeof fetch })).toMatchObject({ status: 503 });
  });

  it("that the service account or the request is refused", async () => {
    const account = await send(google({}, { status: 400, body: { error: "invalid_grant" } }));
    expect([account.status, account.body, account.logs[0]!.push]).toEqual([500, { error: "misconfigured" }, "access token 400"]);
    for (const [status, code] of [[403, "PERMISSION_DENIED"], [400, "INVALID_ARGUMENT"]] as const) {
      expect((await send(google(failed(status, code)))).status).toBe(500);
    }
  });
});

describe("a deployment with one service only", () => {
  it("answers 500 for the other, and never says a value", async () => {
    for (const [value, message] of [
      ["unset", "missing configuration: FCM_KEY"],
      ["secret", "FCM_KEY is not a service account's key"],
      [JSON.stringify({ client_email: "a", project_id: "secret/x", private_key: "secret" }), "FCM_KEY is not a service account's key"],
    ] as const) {
      const r = await send(google(), { env: { FCM_KEY: value } });
      expect([r.status, r.logs[0]!.config]).toEqual([500, message]);
      expect(JSON.stringify(r.logs)).not.toContain("secret");
    }
    expect((await send(google(), { env: { APNS_KEY: "unset" } })).status).toBe(200);
  });
});
