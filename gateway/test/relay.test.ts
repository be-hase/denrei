// The relay: a host's connection, and requests from the senders it granted.

import { describe, expect, it } from "vitest";
import { b64url, concat, utf8 } from "../src/bytes";
import { MAX_BODY, handle } from "../src/handlers";
import { CTX_GRANT, CTX_RELAY_REQUEST, MAX_MESSAGE, hostAuthMessage } from "../src/relay";
import { type KeyPair, newPair, testDeps, testEnv } from "./helpers";
import { PER_SENDER_WAITING } from "../src/room";

const ORIGIN = "gateway.example";
const now = () => Math.floor(Date.now() / 1000);

async function sign(k: KeyPair, bytes: Uint8Array): Promise<string> {
  return b64url(new Uint8Array(await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, k.priv, bytes)));
}

async function grant(host: KeyPair, sender: KeyPair, purpose = "peer", expires = now() + 3600) {
  const body = b64url(utf8(JSON.stringify({ v: 1, host: host.raw, sender: sender.raw, purpose, expires })));
  return { body, sig: await sign(host, concat(utf8(CTX_GRANT), utf8(body))) };
}

let counter = 0;
async function relayBody(
  sender: KeyPair,
  g: { body: string; sig: string },
  over: { id?: string; t?: number; message?: string } = {},
) {
  const id = over.id ?? b64url(crypto.getRandomValues(new Uint8Array(16)));
  const body = b64url(
    utf8(JSON.stringify({ v: 1, id, t: over.t ?? now(), grant: g.sig, message: over.message ?? b64url(utf8(`message-${counter++}`)) })),
  );
  return JSON.stringify({ grant: g, request: { body, sig: await sign(sender, concat(utf8(CTX_RELAY_REQUEST), utf8(body))) } });
}

/** A WebSocket's messages, in order. */
function inbox(ws: WebSocket) {
  const queue: string[] = [];
  const waiters: ((m: string) => void)[] = [];
  let closed: { code: number } | undefined;
  ws.addEventListener("message", (e) => {
    const m = typeof e.data === "string" ? e.data : "";
    const w = waiters.shift();
    if (w) w(m);
    else queue.push(m);
  });
  ws.addEventListener("close", (e) => {
    closed = { code: e.code };
  });
  return {
    next: () =>
      new Promise<Record<string, unknown>>((resolve) => {
        const take = (m: string) => resolve(JSON.parse(m));
        const m = queue.shift();
        if (m !== undefined) take(m);
        else waiters.push(take);
      }),
    closed: () => closed,
  };
}

async function connect(host: KeyPair, signer: KeyPair = host) {
  const env = await testEnv();
  const deps = testDeps({ now });
  const res = await handle(
    new Request(`https://${ORIGIN}/v1/host?key=${host.raw}`, { headers: { upgrade: "websocket" } }),
    env,
    deps,
  );
  expect(res.status).toBe(101);
  const ws = res.webSocket!;
  ws.accept();
  const box = inbox(ws);
  const challenge = await box.next();
  expect(challenge.t).toBe("challenge");
  const nonce = Uint8Array.from(atob((challenge.nonce as string).replace(/-/g, "+").replace(/_/g, "/")), (c) =>
    c.charCodeAt(0),
  );
  ws.send(JSON.stringify({ t: "auth", sig: await sign(signer, hostAuthMessage(ORIGIN, nonce)) }));
  return { ws, box };
}

async function post(body: string) {
  const res = await handle(new Request(`https://${ORIGIN}/v1/relay`, { method: "POST", body }), await testEnv(), testDeps({ now }));
  return { status: res.status, body: (await res.json()) as Record<string, unknown> };
}

const settle = () => new Promise((r) => setTimeout(r, 50));

describe("relay", () => {
  it("takes a message of the largest size, whose body fits the body limit", async () => {
    const host = await newPair();
    const device = await newPair();
    const { ws, box } = await connect(host);
    expect((await box.next()).t).toBe("ready");
    const g = await grant(host, device);
    const message = "A".repeat(MAX_MESSAGE);
    const body = await relayBody(device, g, { message });
    expect(body.length).toBeLessThanOrEqual(MAX_BODY);
    const reply = post(body);
    const m = await box.next();
    expect(m.message).toBe(message);
    ws.send(JSON.stringify({ t: "reply", id: m.id, message: null }));
    expect((await reply).status).toBe(200);
    expect((await post(await relayBody(device, g, { message: "A".repeat(MAX_MESSAGE + 4) }))).status).toBe(400);
    ws.close();
  });

  it("forwards a granted request to the host and returns its reply", async () => {
    const host = await newPair();
    const device = await newPair();
    const { ws, box } = await connect(host);
    expect((await box.next()).t).toBe("ready");
    const g = await grant(host, device);
    const reply = post(await relayBody(device, g, { message: "b2ZmZXI" }));
    const m = await box.next();
    expect(m).toMatchObject({ t: "message", purpose: "peer", sender: device.raw, message: "b2ZmZXI" });
    ws.send(JSON.stringify({ t: "reply", id: m.id, message: "YW5zd2Vy" }));
    expect(await reply).toEqual({ status: 200, body: { reply: "YW5zd2Vy" } });
    // A reply with nothing in it: the host took the message.
    const second = post(await relayBody(device, g));
    const n = await box.next();
    ws.send(JSON.stringify({ t: "reply", id: n.id, message: null }));
    expect(await second).toEqual({ status: 200, body: { reply: null } });
    ws.close();
  });

  it("says at once that a host without a connection is offline", async () => {
    const host = await newPair();
    const device = await newPair();
    expect(await post(await relayBody(device, await grant(host, device)))).toEqual({
      status: 503,
      body: { error: "offline" },
    });
  });

  it("refuses requests that don't check out, before the host learns of them", async () => {
    const host = await newPair();
    const device = await newPair();
    const stranger = await newPair();
    const g = await grant(host, device);
    // Signed by someone the grant doesn't name, or with a grant the host didn't sign.
    expect((await post(await relayBody(stranger, g))).status).toBe(403);
    expect((await post(await relayBody(device, { ...g, sig: (await grant(stranger, device)).sig }))).status).toBe(403);
    expect((await post(await relayBody(device, await grant(host, device, "peer", now() - 1)))).status).toBe(403);
    expect((await post(await relayBody(device, g, { t: now() - 600 }))).status).toBe(403);
    expect((await post("{}")).status).toBe(400);
  });

  it("takes a request id once", async () => {
    const host = await newPair();
    const device = await newPair();
    const { ws, box } = await connect(host);
    await box.next();
    const g = await grant(host, device);
    const id = b64url(crypto.getRandomValues(new Uint8Array(16)));
    const first = post(await relayBody(device, g, { id }));
    const m = await box.next();
    ws.send(JSON.stringify({ t: "reply", id: m.id, message: null }));
    expect((await first).status).toBe(200);
    expect(await post(await relayBody(device, g, { id }))).toEqual({ status: 409, body: { error: "replayed" } });
    ws.close();
  });

  it("closes a connection that doesn't prove the host key", async () => {
    const host = await newPair();
    const { box } = await connect(host, await newPair());
    await settle();
    expect(box.closed()?.code).toBe(4003);
  });

  it("lets the newest proved connection replace the other, whose waits end", async () => {
    const host = await newPair();
    const device = await newPair();
    const old = await connect(host);
    await old.box.next();
    const waiting = post(await relayBody(device, await grant(host, device)));
    await old.box.next();
    const fresh = await connect(host);
    expect((await fresh.box.next()).t).toBe("ready");
    // It was sent on the old connection and may have reached the host.
    expect(await waiting).toEqual({ status: 504, body: { error: "no reply" } });
    await settle();
    expect(old.box.closed()?.code).toBe(4001);
    // The new one gets what comes next.
    const next = post(await relayBody(device, await grant(host, device)));
    const m = await fresh.box.next();
    fresh.ws.send(JSON.stringify({ t: "reply", id: m.id, message: null }));
    expect((await next).status).toBe(200);
    fresh.ws.close();
  });

  it("lets one sender wait for only a few replies at once", async () => {
    const host = await newPair();
    const device = await newPair();
    const other = await newPair();
    const { ws, box } = await connect(host);
    await box.next();
    const g = await grant(host, device);
    const waits = [];
    for (let i = 0; i < PER_SENDER_WAITING; i++) {
      waits.push(post(await relayBody(device, g)));
      await box.next();
    }
    expect(await post(await relayBody(device, g))).toEqual({
      status: 429,
      body: { error: "rate limited", retry_after: 1 },
    });
    // Another sender still gets through.
    const theirs = post(await relayBody(other, await grant(host, other)));
    const m = await box.next();
    expect(m.sender).toBe(other.raw);
    ws.send(JSON.stringify({ t: "reply", id: m.id, message: null }));
    expect((await theirs).status).toBe(200);
    ws.close();
    for (const w of waits) expect((await w).status).toBe(504);
  });

  it("gives up on a host that doesn't reply", async () => {
    const host = await newPair();
    const device = await newPair();
    const { ws, box } = await connect(host);
    await box.next();
    expect(await post(await relayBody(device, await grant(host, device)))).toEqual({
      status: 504,
      body: { error: "no reply" },
    });
    ws.close();
  }, 20_000);

  it("answers the host's pings itself", async () => {
    const host = await newPair();
    const { ws, box } = await connect(host);
    await box.next();
    const pong = new Promise<string>((resolve) =>
      ws.addEventListener("message", (e) => {
        if (e.data === "pong") resolve(e.data);
      }),
    );
    ws.send("ping");
    expect(await pong).toBe("pong");
    ws.close();
  });
});
