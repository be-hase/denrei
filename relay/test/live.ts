// Exercises a running relay (`npm run dev`) the way the daemon and devices use it.
//   node test/live.ts [http://127.0.0.1:8787]

import assert from "node:assert/strict";
import {
  b64,

  deviceListMessage,
  encodeId,
  idOf,
  relayAuthMessage,
  sha256,
  unb64,
} from "../src/crypto.ts";
import { FLAG_PAIRING, KIND_CONTROL, KIND_DATA, NO_PEER, control, decode, encode } from "../src/frame.ts";

const base = (process.argv[2] ?? "http://127.0.0.1:8787").replace(/^http/, "ws");

interface Key {
  priv: CryptoKey;
  pub: Uint8Array;
  id: Uint8Array;
}

async function newKey(): Promise<Key> {
  const k = await crypto.subtle.generateKey({ name: "ECDSA", namedCurve: "P-256" }, false, ["sign", "verify"]);
  const pub = new Uint8Array(await crypto.subtle.exportKey("raw", k.publicKey));
  return { priv: k.privateKey, pub, id: await idOf(pub) };
}

async function sign(k: Key, msg: Uint8Array): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.sign({ name: "ECDSA", hash: "SHA-256" }, k.priv, msg));
}

type Msg = { kind: number; flags: number; peer: Uint8Array; payload: Uint8Array; json?: Record<string, unknown> };

class Conn {
  ws: WebSocket;
  inbox: Msg[] = [];
  waiters: (() => void)[] = [];
  closed?: number;

  constructor(url: string) {
    this.ws = new WebSocket(url);
    this.ws.binaryType = "arraybuffer";
    this.ws.onmessage = (e) => {
      if (typeof e.data === "string") {
        this.inbox.push({ kind: -1, flags: 0, peer: new Uint8Array(16), payload: new TextEncoder().encode(e.data) });
        this.waiters.splice(0).forEach((w) => w());
        return;
      }
      const f = decode(new Uint8Array(e.data as ArrayBuffer))!;
      const m: Msg = { ...f };
      if (f.kind === KIND_CONTROL) m.json = JSON.parse(new TextDecoder().decode(f.payload));
      this.inbox.push(m);
      this.waiters.splice(0).forEach((w) => w());
    };
    this.ws.onclose = (e) => {
      this.closed = e.code;
      this.waiters.splice(0).forEach((w) => w());
    };
  }

  open(): Promise<void> {
    return new Promise((ok, err) => {
      this.ws.onopen = () => ok();
      this.ws.onerror = () => err(new Error("connect failed"));
    });
  }

  async next(pred: (m: Msg) => boolean = () => true, ms = 3000): Promise<Msg> {
    const deadline = Date.now() + ms;
    for (;;) {
      const i = this.inbox.findIndex(pred);
      if (i >= 0) return this.inbox.splice(i, 1)[0];
      if (this.closed !== undefined) throw new Error(`closed ${this.closed}`);
      const left = deadline - Date.now();
      if (left <= 0) throw new Error("timeout");
      await new Promise<void>((r) => {
        this.waiters.push(r);
        setTimeout(r, left);
      });
    }
  }

  ctl(t: string, ms?: number): Promise<Msg> {
    return this.next((m) => m.json?.t === t, ms);
  }

  send(bytes: Uint8Array): void {
    this.ws.send(bytes);
  }

  async waitClose(ms = 3000): Promise<number> {
    const deadline = Date.now() + ms;
    while (this.closed === undefined && Date.now() < deadline) await new Promise((r) => setTimeout(r, 20));
    return this.closed ?? -1;
  }
}

async function connectHost(host: Key): Promise<Conn> {
  const c = new Conn(`${base}/v1/hosts/${encodeId(host.id)}/connect`);
  await c.open();
  const ch = unb64((await c.ctl("challenge")).json!.c as string)!;
  const sig = await sign(host, relayAuthMessage(host.id, host.id, ch));
  c.send(control({ t: "auth", key: b64(host.pub), sig: b64(sig) }));
  await c.ctl("ready");
  return c;
}

async function connectDevice(host: Key, dev: Key): Promise<Conn> {
  const c = new Conn(`${base}/v1/hosts/${encodeId(host.id)}/devices/${encodeId(dev.id)}/connect`);
  await c.open();
  const ch = unb64((await c.ctl("challenge")).json!.c as string)!;
  c.send(control({ t: "auth", sig: b64(await sign(dev, relayAuthMessage(host.id, dev.id, ch))) }));
  return c;
}

async function uploadDevices(c: Conn, host: Key, version: number, devices: { key: Key; revoked?: boolean }[]) {
  const list = JSON.stringify({
    version,
    host: encodeId(host.id),
    devices: devices.map((d) => ({ id: encodeId(d.key.id), key: b64(d.key.pub), revoked: d.revoked ?? false })),
  });
  c.send(control({ t: "devices", list, sig: b64(await sign(host, deviceListMessage(host.id, list))) }));
  return c.next((m) => (m.json?.t === "ack" && m.json.what === "devices") || m.json?.t === "error");
}

const data = (payload: string, peer = NO_PEER) =>
  encode({ kind: KIND_DATA, flags: 0, peer, payload: new TextEncoder().encode(payload) });
const text = (m: Msg) => new TextDecoder().decode(m.payload);

async function main() {
  const host = await newKey();
  const dev = await newKey();
  const other = await newKey();

  // Wrong key for the host id.
  {
    const c = new Conn(`${base}/v1/hosts/${encodeId(host.id)}/connect`);
    await c.open();
    const ch = unb64((await c.ctl("challenge")).json!.c as string)!;
    c.send(control({ t: "auth", key: b64(other.pub), sig: b64(await sign(other, relayAuthMessage(host.id, host.id, ch))) }));
    assert.equal((await c.ctl("error")).json!.code, "unauthorized");
    assert.equal(await c.waitClose(), 4003);
  }

  const h = await connectHost(host);

  // Unknown device.
  {
    const d = await connectDevice(host, dev);
    assert.equal((await d.ctl("error")).json!.code, "unauthorized");
  }

  // Device list: bad signature, then good, then stale.
  {
    const list = JSON.stringify({ version: 1, host: encodeId(host.id), devices: [] });
    h.send(control({ t: "devices", list, sig: b64(await sign(other, deviceListMessage(host.id, list))) }));
    assert.equal((await h.ctl("error")).json!.message, "bad signature");
  }
  {
    const ack = await uploadDevices(h, host, 2, [{ key: dev }]);
    assert.equal(ack.json!.version, 2);
    assert.equal(typeof ack.json!.digest, "string");
  }
  // Not newer: the ack names the version the relay keeps.
  assert.equal((await uploadDevices(h, host, 1, [{ key: dev }])).json!.version, 2);

  // Keepalive: a text "ping" is answered with "pong".
  h.ws.send("ping");
  assert.equal(text(await h.next((m) => m.kind === -1)), "pong");

  // Device connects; frames flow both ways.
  const d = await connectDevice(host, dev);
  const ready = await d.ctl("ready");
  const peerText = ready.json!.peer as string;
  assert.equal((await d.ctl("host")).json!.online, true);
  const peerMsg = await h.ctl("peer");
  assert.deepEqual(
    { peer: peerMsg.json!.peer, device: peerMsg.json!.device, online: peerMsg.json!.online, pairing: peerMsg.json!.pairing },
    { peer: peerText, device: encodeId(dev.id), online: true, pairing: false },
  );
  const peer = peerMsg.peer;
  d.send(data("\x01hello"));
  const up = await h.next((m) => m.kind === KIND_DATA);
  assert.equal(text(up), "\x01hello");
  assert.equal(encodeId(up.peer), peerText);
  assert.equal(up.flags, 0);
  h.send(data("\x02world", peer));
  const down = await d.next((m) => m.kind === KIND_DATA);
  assert.equal(text(down), "\x02world");
  assert.deepEqual(down.peer, NO_PEER);

  // Unknown peer.
  h.send(data("x", new Uint8Array(16).fill(7)));
  assert.equal((await h.ctl("error")).json!.code, "peer_offline");

  // A new daemon connection replaces the old one and learns about open peers.
  const h2 = await connectHost(host);
  assert.equal(await h.waitClose(), 4001);
  assert.equal((await h2.ctl("peer")).json!.peer, peerText);
  assert.equal((await d.ctl("host")).json!.online, true);

  // Pairing: no ticket, then an open ticket.
  const ticket = crypto.getRandomValues(new Uint8Array(32));
  const hash = await sha256(ticket);
  {
    const p = new Conn(`${base}/v1/hosts/${encodeId(host.id)}/pair`);
    await p.open();
    p.send(control({ t: "pair_auth", hash: b64(hash) }));
    assert.equal((await p.ctl("error")).json!.code, "unauthorized");
  }
  h2.send(control({ t: "pair_open", hash: b64(hash), ttl: 60 }));
  await h2.next((m) => m.json?.t === "ack" && m.json.what === "pair_open");
  const p = new Conn(`${base}/v1/hosts/${encodeId(host.id)}/pair`);
  await p.open();
  p.send(control({ t: "pair_auth", hash: b64(hash) }));
  const pReady = await p.ctl("ready");
  const pPeer = await h2.next((m) => m.json?.t === "peer" && m.json.pairing === true);
  assert.equal(pPeer.json!.peer, pReady.json!.peer);
  assert.equal(pPeer.json!.ticket, b64(hash));
  p.send(data("\x01pair"));
  const pUp = await h2.next((m) => m.kind === KIND_DATA);
  assert.equal(pUp.flags & FLAG_PAIRING, FLAG_PAIRING);
  // The ticket is single use.
  {
    const p2 = new Conn(`${base}/v1/hosts/${encodeId(host.id)}/pair`);
    await p2.open();
    p2.send(control({ t: "pair_auth", hash: b64(hash) }));
    assert.equal((await p2.ctl("error")).json!.code, "unauthorized");
  }
  h2.send(control({ t: "kick", peer: pReady.json!.peer as string }));
  assert.equal(await p.waitClose(), 4009);
  await h2.next((m) => m.json?.t === "peer" && m.json.online === false && m.json.pairing === true);
  h2.send(control({ t: "pair_close" }));
  await h2.next((m) => m.json?.t === "ack" && m.json.what === "pair_close");

  // A new ticket ends the previous pairing connection.
  {
    h2.send(control({ t: "pair_open", hash: b64(hash), ttl: 60 }));
    await h2.next((m) => m.json?.t === "ack" && m.json.what === "pair_open");
    const p3 = new Conn(`${base}/v1/hosts/${encodeId(host.id)}/pair`);
    await p3.open();
    p3.send(control({ t: "pair_auth", hash: b64(hash) }));
    await p3.ctl("ready");
    // The same ticket again (a daemon reconnect) keeps the connection.
    h2.send(control({ t: "pair_open", hash: b64(hash), ttl: 60 }));
    await h2.next((m) => m.json?.t === "ack" && m.json.what === "pair_open");
    assert.equal(p3.closed, undefined);
    h2.send(control({ t: "pair_open", hash: b64(new Uint8Array(32).fill(9)), ttl: 60 }));
    await h2.next((m) => m.json?.t === "ack" && m.json.what === "pair_open");
    assert.equal(await p3.waitClose(), 4009);
    h2.send(control({ t: "pair_close" }));
    await h2.next((m) => m.json?.t === "ack" && m.json.what === "pair_close");
  }

  // pair_close with a hash ends only that ticket and its connection.
  {
    const other = new Uint8Array(32).fill(7);
    h2.send(control({ t: "pair_open", hash: b64(hash), ttl: 60 }));
    await h2.next((m) => m.json?.t === "ack" && m.json.what === "pair_open");
    const p4 = new Conn(`${base}/v1/hosts/${encodeId(host.id)}/pair`);
    await p4.open();
    p4.send(control({ t: "pair_auth", hash: b64(hash) }));
    await p4.ctl("ready");
    h2.send(control({ t: "pair_close", hash: b64(other) }));
    await h2.next((m) => m.json?.t === "ack" && m.json.what === "pair_close");
    assert.equal(p4.closed, undefined);
    h2.send(control({ t: "pair_close", hash: b64(hash) }));
    await h2.next((m) => m.json?.t === "ack" && m.json.what === "pair_close");
    assert.equal(await p4.waitClose(), 4009);
  }

  // A device keeps at most four connections: the oldest gives way.
  {
    const extra: Conn[] = [];
    for (let i = 0; i < 4; i++) {
      const c = await connectDevice(host, dev);
      await c.ctl("ready");
      extra.push(c);
    }
    assert.equal(await d.waitClose(), 4001);
    await h2.next((m) => m.json?.t === "peer" && m.json.online === false && m.json.peer === peerText);
    for (const c of extra) c.ws.close(1000);
  }

  // Duplicate ids in a device list are refused.
  assert.equal((await uploadDevices(h2, host, 9, [{ key: dev }, { key: dev, revoked: true }])).json!.message, "duplicate device");

  // Revocation closes the device's connections.
  const dr = await connectDevice(host, dev);
  const drPeer = (await dr.ctl("ready")).json!.peer;
  assert.equal((await uploadDevices(h2, host, 3, [{ key: dev, revoked: true }])).json!.t, "ack");
  assert.equal(await dr.waitClose(), 4003);
  await h2.next((m) => m.json?.t === "peer" && m.json.online === false && m.json.peer === drPeer);
  const d2 = await connectDevice(host, dev);
  assert.equal((await d2.ctl("error")).json!.code, "unauthorized");

  // Daemon goes away: devices learn it.
  assert.equal((await uploadDevices(h2, host, 4, [{ key: dev }])).json!.t, "ack");
  const d3 = await connectDevice(host, dev);
  await d3.ctl("ready");
  assert.equal((await d3.ctl("host")).json!.online, true);
  h2.ws.close(1000);
  assert.equal((await d3.ctl("host")).json!.online, false);
  d3.send(data("x"));
  assert.equal((await d3.ctl("error")).json!.code, "host_offline");

  // Silent connections are closed.
  {
    const c = new Conn(`${base}/v1/hosts/${encodeId(host.id)}/connect`);
    await c.open();
    assert.equal((await c.ctl("error", 8000)).json!.code, "timeout");
  }
  d3.ws.close(1000);
  console.log("relay live test: ok");

}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
