// One Durable Object per host: the daemon's connection, its devices' connections, the signed
// device list and the open pairing ticket (docs/spec/04-transport.md#relay).
//
// The relay forwards opaque frames between the daemon and devices. It never sees plaintext:
// channels are end-to-end encrypted between the daemon and each device.

import { DurableObject } from "cloudflare:workers";
import {
  b64,
  decodeId,
  deviceListMessage,
  encodeId,
  equal,
  idOf,
  importKey,
  relayAuthMessage,
  unb64,
  verify,
} from "./crypto";
import {
  FLAG_PAIRING,
  KIND_CONTROL,
  KIND_DATA,
  NO_PEER,
  type Control,
  control,
  decode,
  encode,
  parseControl,
} from "./frame";

export interface Env {
  HOST_ROOM: DurableObjectNamespace<HostRoom>;
  /** Optional comma-separated host ids this relay serves. Empty: any host. */
  RCA_HOSTS?: string;
}

type Role = "host" | "device" | "pair";

interface Attachment {
  role: Role;
  host: string;
  /** Device id (base32), for device connections. */
  device?: string;
  /** Connection id (base32), for device and pairing connections. */
  peer?: string;
  challenge: string;
  authed: boolean;
  /** Unauthenticated connections are closed after this time. */
  deadline: number;
  /** Pairing connections are closed after this time. */
  expires?: number;
}

interface StoredDevices {
  version: number;
  list: string;
  sig: string;
  keys: Record<string, string>;
}

interface StoredTicket {
  hash: string;
  expires: number;
}

const AUTH_TIMEOUT_MS = 5_000;
const PAIR_CONNECTION_MS = 10 * 60_000;
const SWEEP_SLACK_MS = 250;
const MAX_TICKET_TTL_S = 300;
const RATE_FRAMES = 50;
const RATE_BYTES = 4 * 1024 * 1024;

const CLOSE_POLICY = 1008;
const CLOSE_TOO_BIG = 1009;
const CLOSE_REPLACED = 4001;
const CLOSE_UNAUTHORIZED = 4003;
const CLOSE_RATE = 4008;
const CLOSE_KICKED = 4009;
const CLOSE_TIMEOUT = 4010;

/** Token bucket per connection. Kept in memory only: it resets when the object hibernates. */
class Bucket {
  frames = RATE_FRAMES;
  bytes = RATE_BYTES;
  at = Date.now();

  take(size: number): boolean {
    const now = Date.now();
    const dt = (now - this.at) / 1000;
    this.at = now;
    this.frames = Math.min(RATE_FRAMES, this.frames + dt * RATE_FRAMES);
    this.bytes = Math.min(RATE_BYTES, this.bytes + dt * RATE_BYTES);
    if (this.frames < 1 || this.bytes < size) return false;
    this.frames -= 1;
    this.bytes -= size;
    return true;
  }
}

function randomBytes(n: number): Uint8Array {
  return crypto.getRandomValues(new Uint8Array(n));
}

function send(ws: WebSocket, bytes: Uint8Array): void {
  try {
    ws.send(bytes);
  } catch {
    // Closed meanwhile.
  }
}

function close(ws: WebSocket, code: number, reason: string): void {
  try {
    ws.close(code, reason);
  } catch {
    // Already closed.
  }
}

export class HostRoom extends DurableObject<Env> {
  private buckets = new WeakMap<WebSocket, Bucket>();

  async fetch(request: Request): Promise<Response> {
    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
      return new Response("expected a WebSocket upgrade", { status: 426 });
    }
    const url = new URL(request.url);
    const role = url.searchParams.get("role") as Role | null;
    const host = url.searchParams.get("host") ?? "";
    const device = url.searchParams.get("device") ?? undefined;
    if (!role || !["host", "device", "pair"].includes(role)) {
      return new Response("bad role", { status: 400 });
    }
    const pair = new WebSocketPair();
    const [client, server] = [pair[0], pair[1]];
    const now = Date.now();
    const att: Attachment = {
      role,
      host,
      device: role === "device" ? device : undefined,
      peer: role === "host" ? undefined : encodeId(randomBytes(16)),
      challenge: b64(randomBytes(32)),
      authed: false,
      deadline: now + AUTH_TIMEOUT_MS,
      expires: role === "pair" ? now + PAIR_CONNECTION_MS : undefined,
    };
    const tags: string[] = [role];
    if (att.peer) tags.push(`peer:${att.peer}`);
    if (att.device) tags.push(`dev:${att.device}`);
    this.ctx.acceptWebSocket(server, tags);
    server.serializeAttachment(att);
    if (role !== "pair") {
      send(server, control({ t: "challenge", c: att.challenge }));
    }
    await this.scheduleSweep(att.deadline);
    return new Response(null, { status: 101, webSocket: client });
  }

  async webSocketMessage(ws: WebSocket, message: ArrayBuffer | string): Promise<void> {
    if (typeof message === "string") {
      close(ws, CLOSE_POLICY, "binary frames only");
      return;
    }
    const frame = decode(new Uint8Array(message));
    if (!frame) {
      close(ws, CLOSE_TOO_BIG, "bad frame");
      return;
    }
    const att = ws.deserializeAttachment() as Attachment;
    if (!att.authed) {
      await this.authenticate(ws, att, frame.kind === KIND_CONTROL ? parseControl(frame.payload) : null);
      return;
    }
    let bucket = this.buckets.get(ws);
    if (!bucket) {
      bucket = new Bucket();
      this.buckets.set(ws, bucket);
    }
    if (!bucket.take(message.byteLength)) {
      close(ws, CLOSE_RATE, "rate limit");
      return;
    }
    if (att.role === "host") {
      if (frame.kind === KIND_DATA) {
        this.toPeer(ws, frame.peer, frame.payload);
      } else if (frame.kind === KIND_CONTROL) {
        await this.hostControl(ws, att, parseControl(frame.payload));
      }
      return;
    }
    if (frame.kind === KIND_DATA) {
      const host = this.currentHost();
      if (!host) {
        send(ws, control({ t: "error", code: "host_offline" }));
        return;
      }
      const peer = decodeId(att.peer!)!;
      send(host, encode({ kind: KIND_DATA, flags: att.role === "pair" ? FLAG_PAIRING : 0, peer, payload: frame.payload }));
    } else {
      send(ws, control({ t: "error", code: "bad_request" }));
    }
  }

  async webSocketClose(ws: WebSocket, code: number): Promise<void> {
    close(ws, code === 1005 || code === 1006 ? 1000 : code, "closing");
    await this.gone(ws);
  }

  async webSocketError(ws: WebSocket): Promise<void> {
    await this.gone(ws);
  }

  async alarm(): Promise<void> {
    // The clock inside a Worker is coarse, and an alarm may run a little early.
    const now = Date.now() + SWEEP_SLACK_MS;
    let next = Infinity;
    for (const ws of this.ctx.getWebSockets()) {
      const att = ws.deserializeAttachment() as Attachment;
      if (!att.authed) {
        if (now >= att.deadline) this.expire(ws, "auth timeout");
        else next = Math.min(next, att.deadline);
      } else if (att.expires !== undefined) {
        if (now >= att.expires) this.expire(ws, "pairing timeout");
        else next = Math.min(next, att.expires);
      }
    }
    if (next !== Infinity) await this.ctx.storage.setAlarm(Math.max(next, Date.now() + SWEEP_SLACK_MS));
  }

  /** Says why before closing: a close from an alarm doesn't always reach the client. */
  private expire(ws: WebSocket, why: string): void {
    send(ws, control({ t: "error", code: "timeout", message: why }));
    close(ws, CLOSE_TIMEOUT, why);
  }

  private async scheduleSweep(at: number): Promise<void> {
    const current = await this.ctx.storage.getAlarm();
    if (current === null || current > at) await this.ctx.storage.setAlarm(at);
  }

  private authed(tag: string): WebSocket[] {
    return this.ctx.getWebSockets(tag).filter((ws) => (ws.deserializeAttachment() as Attachment).authed);
  }

  private currentHost(): WebSocket | undefined {
    return this.authed("host")[0];
  }

  private devices(): WebSocket[] {
    return [...this.authed("device"), ...this.authed("pair")];
  }

  private reject(ws: WebSocket, message: string): void {
    send(ws, control({ t: "error", code: "unauthorized", message }));
    close(ws, CLOSE_UNAUTHORIZED, "unauthorized");
  }

  private async authenticate(ws: WebSocket, att: Attachment, msg: Record<string, unknown> | null): Promise<void> {
    if (Date.now() > att.deadline) {
      close(ws, CLOSE_TIMEOUT, "auth timeout");
      return;
    }
    const hostId = decodeId(att.host)!;
    const challenge = unb64(att.challenge)!;
    if (att.role === "pair") {
      if (msg?.t !== "pair_auth" || typeof msg.hash !== "string") return this.reject(ws, "expected pair_auth");
      const ticket = await this.ctx.storage.get<StoredTicket>("ticket");
      const presented = unb64(msg.hash);
      if (!ticket || Date.now() > ticket.expires || !presented || !equal(presented, unb64(ticket.hash)!)) {
        return this.reject(ws, "no matching pairing ticket");
      }
      if (this.authed("pair").length > 0) {
        send(ws, control({ t: "error", code: "busy", message: "another device is pairing" }));
        close(ws, CLOSE_POLICY, "busy");
        return;
      }
    } else {
      if (msg?.t !== "auth" || typeof msg.sig !== "string") return this.reject(ws, "expected auth");
      const sig = unb64(msg.sig);
      if (!sig) return this.reject(ws, "bad signature encoding");
      if (att.role === "host") {
        const raw = typeof msg.key === "string" ? unb64(msg.key) : null;
        const key = raw ? await importKey(raw) : null;
        if (!raw || !key || !equal(await idOf(raw), hostId)) return this.reject(ws, "key does not match the host id");
        if (!(await verify(key, relayAuthMessage(hostId, hostId, challenge), sig))) return this.reject(ws, "bad signature");
        if (!(await this.ctx.storage.get<string>("host"))) await this.ctx.storage.put("host", b64(raw));
      } else {
        const devices = await this.ctx.storage.get<StoredDevices>("devices");
        const raw = devices?.keys[att.device!] ? unb64(devices.keys[att.device!]) : null;
        const key = raw ? await importKey(raw) : null;
        if (!key) return this.reject(ws, "unknown device");
        const deviceId = decodeId(att.device!)!;
        if (!(await verify(key, relayAuthMessage(hostId, deviceId, challenge), sig))) return this.reject(ws, "bad signature");
      }
    }
    // Pairing connections keep their expiry; the auth deadline no longer applies.
    att.authed = true;
    ws.serializeAttachment(att);
    if (att.role === "host") {
      for (const other of this.authed("host")) {
        if (other !== ws) close(other, CLOSE_REPLACED, "replaced");
      }
      send(ws, control({ t: "ready" }));
      for (const d of this.devices()) {
        const a = d.deserializeAttachment() as Attachment;
        send(ws, this.peerMessage(a, true));
        send(d, control({ t: "host", online: true }));
      }
    } else {
      send(ws, control({ t: "ready", peer: att.peer }));
      const host = this.currentHost();
      send(ws, control({ t: "host", online: host !== undefined }));
      if (host) send(host, this.peerMessage(att, true));
      if (att.expires !== undefined) await this.scheduleSweep(att.expires);
    }
  }

  private peerMessage(att: Attachment, online: boolean): Uint8Array {
    const msg: Control = { t: "peer", peer: att.peer!, online, pairing: att.role === "pair" };
    if (att.device) msg.device = att.device;
    return control(msg, decodeId(att.peer!)!);
  }

  private toPeer(host: WebSocket, peer: Uint8Array, payload: Uint8Array): void {
    const target = this.authed(`peer:${encodeId(peer)}`)[0];
    if (!target) {
      send(host, control({ t: "error", code: "peer_offline", peer: encodeId(peer) }, peer));
      return;
    }
    send(target, encode({ kind: KIND_DATA, flags: 0, peer: NO_PEER, payload }));
  }

  private async hostControl(ws: WebSocket, att: Attachment, msg: Record<string, unknown> | null): Promise<void> {
    const fail = (code: string, message: string) => send(ws, control({ t: "error", code, message }));
    switch (msg?.t) {
      case "devices": {
        if (typeof msg.list !== "string" || typeof msg.sig !== "string") return fail("bad_request", "devices");
        const result = await this.updateDevices(att, msg.list, msg.sig);
        if (result) return fail("bad_request", result);
        send(ws, control({ t: "ack", what: "devices" }));
        return;
      }
      case "pair_open": {
        const hash = typeof msg.hash === "string" ? unb64(msg.hash) : null;
        const ttl = typeof msg.ttl === "number" ? Math.min(Math.max(msg.ttl, 1), MAX_TICKET_TTL_S) : MAX_TICKET_TTL_S;
        if (!hash || hash.length !== 32) return fail("bad_request", "pair_open");
        await this.ctx.storage.put<StoredTicket>("ticket", { hash: b64(hash), expires: Date.now() + ttl * 1000 });
        send(ws, control({ t: "ack", what: "pair_open" }));
        return;
      }
      case "pair_close":
        await this.ctx.storage.delete("ticket");
        send(ws, control({ t: "ack", what: "pair_close" }));
        return;
      case "kick": {
        const peer = typeof msg.peer === "string" ? msg.peer : "";
        for (const d of this.ctx.getWebSockets(`peer:${peer}`)) close(d, CLOSE_KICKED, "kicked");
        send(ws, control({ t: "ack", what: "kick" }));
        return;
      }
      default:
        fail("bad_request", "unknown control message");
    }
  }

  /** Checks and stores a signed device list; returns an error message or null. */
  private async updateDevices(att: Attachment, list: string, sigText: string): Promise<string | null> {
    const hostId = decodeId(att.host)!;
    const hostKey = await this.ctx.storage.get<string>("host");
    const key = hostKey ? await importKey(unb64(hostKey)!) : null;
    const sig = unb64(sigText);
    if (!key || !sig || !(await verify(key, deviceListMessage(hostId, list), sig))) return "bad signature";
    let parsed: { version?: unknown; host?: unknown; devices?: unknown };
    try {
      parsed = JSON.parse(list);
    } catch {
      return "list is not JSON";
    }
    if (typeof parsed.version !== "number" || parsed.host !== att.host || !Array.isArray(parsed.devices)) {
      return "malformed list";
    }
    const stored = await this.ctx.storage.get<StoredDevices>("devices");
    if (stored && parsed.version <= stored.version) return "stale version";
    const keys: Record<string, string> = {};
    for (const d of parsed.devices as { id?: unknown; key?: unknown; revoked?: unknown }[]) {
      if (typeof d?.id !== "string" || typeof d.key !== "string") return "malformed device";
      const raw = unb64(d.key);
      if (!raw || !(await importKey(raw)) || encodeId(await idOf(raw)) !== d.id) return "device key does not match its id";
      if (d.revoked !== true) keys[d.id] = d.key;
    }
    await this.ctx.storage.put<StoredDevices>("devices", { version: parsed.version, list, sig: sigText, keys });
    // Close connections of devices that are no longer allowed.
    for (const ws of this.authed("device")) {
      const a = ws.deserializeAttachment() as Attachment;
      if (!keys[a.device!]) close(ws, CLOSE_UNAUTHORIZED, "revoked");
    }
    return null;
  }

  private async gone(ws: WebSocket): Promise<void> {
    const att = ws.deserializeAttachment() as Attachment | null;
    if (!att?.authed) return;
    if (att.role === "host") {
      if (this.authed("host").some((h) => h !== ws)) return; // Replaced, not gone.
      for (const d of this.devices()) send(d, control({ t: "host", online: false }));
    } else {
      const host = this.currentHost();
      if (host) send(host, this.peerMessage(att, false));
    }
  }
}
