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
  sha256,
  unb64,
  utf8,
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
  /** Comma-separated host ids this relay serves; "*" for any (local development only). */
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
  /** When the connection was accepted. */
  since: number;
  /** Set before the relay closes a connection: it no longer counts, sends or receives. */
  closed?: boolean;
  /** For pairing connections: the hash of the ticket they used. */
  ticket?: string;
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
/** Connections still authenticating, per host. */
const MAX_PENDING = 16;
/** All connections, per host. */
const MAX_SOCKETS = 64;
/** Connections of one device (the app and its extensions). The oldest gives way. */
const MAX_PER_DEVICE = 4;
const MAX_TICKET_TTL_S = 300;
/** Per device or pairing connection, per second (and burst). */
const RATE_FRAMES = 50;
const RATE_BYTES = 4 * 1024 * 1024;
/** For the daemon, which carries every device's traffic. */
const HOST_RATE_FRAMES = 500;
const HOST_RATE_BYTES = 16 * 1024 * 1024;

const CLOSE_POLICY = 1008;
const CLOSE_TOO_BIG = 1009;
const CLOSE_REPLACED = 4001;
const CLOSE_UNAUTHORIZED = 4003;
const CLOSE_RATE = 4008;
const CLOSE_KICKED = 4009;
const CLOSE_TIMEOUT = 4010;

/** Token bucket per connection. Kept in memory only: it resets when the object hibernates. */
class Bucket {
  frames: number;
  bytes: number;
  at = Date.now();

  constructor(
    private readonly maxFrames: number,
    private readonly maxBytes: number,
  ) {
    this.frames = maxFrames;
    this.bytes = maxBytes;
  }

  take(size: number): boolean {
    const now = Date.now();
    const dt = (now - this.at) / 1000;
    this.at = now;
    this.frames = Math.min(this.maxFrames, this.frames + dt * this.maxFrames);
    this.bytes = Math.min(this.maxBytes, this.bytes + dt * this.maxBytes);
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
  /** Rate budgets per device (or pairing connection, or the daemon). */
  private buckets = new Map<string, Bucket>();

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    // Keepalive without waking the object: a text "ping" is answered with "pong".
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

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
    const open = this.ctx.getWebSockets().map((ws) => ws.deserializeAttachment() as Attachment).filter((a) => !a.closed);
    if (open.length >= MAX_SOCKETS || open.filter((a) => !a.authed).length >= MAX_PENDING) {
      return new Response("too many connections", { status: 429 });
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
      since: now,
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
      // "ping" is answered by the runtime; nothing else is text.
      this.terminate(ws, CLOSE_POLICY, "binary frames only");
      return;
    }
    const frame = decode(new Uint8Array(message));
    if (!frame) {
      this.terminate(ws, CLOSE_TOO_BIG, "bad frame");
      return;
    }
    const att = ws.deserializeAttachment() as Attachment;
    if (att.closed) return;
    if (!att.authed) {
      await this.authenticate(ws, att, frame.kind === KIND_CONTROL ? parseControl(frame.payload) : null);
      return;
    }
    if (att.expires !== undefined && Date.now() > att.expires) {
      this.expire(ws, "pairing timeout");
      return;
    }
    const budget = att.role === "host" ? "host" : att.role === "device" ? `dev:${att.device}` : `peer:${att.peer}`;
    let bucket = this.buckets.get(budget);
    if (!bucket) {
      bucket = att.role === "host" ? new Bucket(HOST_RATE_FRAMES, HOST_RATE_BYTES) : new Bucket(RATE_FRAMES, RATE_BYTES);
      this.buckets.set(budget, bucket);
    }
    if (!bucket.take(message.byteLength)) {
      this.terminate(ws, CLOSE_RATE, "rate limit");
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

  /** Marks a connection as closed before closing it, so it stops counting at once. */
  private terminate(ws: WebSocket, code: number, reason: string): void {
    const att = ws.deserializeAttachment() as Attachment | null;
    if (att && !att.closed) {
      att.closed = true;
      ws.serializeAttachment(att);
    }
    close(ws, code, reason);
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
      if (att.closed) continue;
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
    this.terminate(ws, CLOSE_TIMEOUT, why);
  }

  private async scheduleSweep(at: number): Promise<void> {
    const current = await this.ctx.storage.getAlarm();
    if (current === null || current > at) await this.ctx.storage.setAlarm(at);
  }

  private authed(tag: string): WebSocket[] {
    return this.ctx.getWebSockets(tag).filter((ws) => {
      const a = ws.deserializeAttachment() as Attachment;
      return a.authed && !a.closed;
    });
  }

  private currentHost(): WebSocket | undefined {
    return this.authed("host")[0];
  }

  private devices(): WebSocket[] {
    return [...this.authed("device"), ...this.authed("pair")];
  }

  private reject(ws: WebSocket, message: string): void {
    send(ws, control({ t: "error", code: "unauthorized", message }));
    this.terminate(ws, CLOSE_UNAUTHORIZED, "unauthorized");
  }

  private async authenticate(ws: WebSocket, att: Attachment, msg: Record<string, unknown> | null): Promise<void> {
    if (Date.now() > att.deadline) {
      this.terminate(ws, CLOSE_TIMEOUT, "auth timeout");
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
        this.terminate(ws, CLOSE_POLICY, "busy");
        return;
      }
      // Single use: a dropped pairing connection needs a new ticket.
      await this.ctx.storage.delete("ticket");
      att.ticket = ticket.hash;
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
    // Re-read: the connection may have been closed while the checks awaited.
    const current = ws.deserializeAttachment() as Attachment;
    if (current.closed) return;
    // Pairing connections keep their expiry; the auth deadline no longer applies.
    att.authed = true;
    ws.serializeAttachment(att);
    if (att.role === "device") {
      const mine = this.authed(`dev:${att.device}`).sort(
        (a, b) => (a.deserializeAttachment() as Attachment).since - (b.deserializeAttachment() as Attachment).since,
      );
      for (const old of mine.slice(0, Math.max(0, mine.length - MAX_PER_DEVICE))) {
        this.terminate(old, CLOSE_REPLACED, "too many connections for this device");
      }
    }
    if (att.role === "host") {
      for (const other of this.authed("host")) {
        if (other !== ws) this.terminate(other, CLOSE_REPLACED, "replaced");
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
    if (att.ticket) msg.ticket = att.ticket;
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
        if (typeof result === "string") return fail("bad_request", result);
        // The list the relay holds now: the one sent, or one it kept that isn't older.
        const held = await this.ctx.storage.get<StoredDevices>("devices");
        send(ws, control({ t: "ack", what: "devices", version: result, digest: held ? b64(await sha256(utf8(held.list))) : undefined }));
        return;
      }
      case "pair_open": {
        const hash = typeof msg.hash === "string" ? unb64(msg.hash) : null;
        const ttl = typeof msg.ttl === "number" ? Math.min(Math.max(msg.ttl, 1), MAX_TICKET_TTL_S) : MAX_TICKET_TTL_S;
        if (!hash || hash.length !== 32) return fail("bad_request", "pair_open");
        // The same ticket announced again (after a daemon reconnect) changes nothing: its
        // connection, if one was admitted (which consumed the ticket), stays.
        const admitted = this.ctx
          .getWebSockets("pair")
          .some((p) => (p.deserializeAttachment() as Attachment | null)?.ticket === b64(hash));
        if (!admitted) {
          const old = await this.ctx.storage.get<StoredTicket>("ticket");
          await this.ctx.storage.put<StoredTicket>("ticket", { hash: b64(hash), expires: Date.now() + ttl * 1000 });
          if (old?.hash !== b64(hash)) this.closePairing();
        }
        send(ws, control({ t: "ack", what: "pair_open" }));
        return;
      }
      case "pair_close": {
        // With a hash, only that ticket (and its connection) ends: a newer one stays.
        if (msg.hash !== undefined && (typeof msg.hash !== "string" || unb64(msg.hash)?.length !== 32)) {
          return fail("bad_request", "pair_close");
        }
        const hash = msg.hash as string | undefined;
        const ticket = await this.ctx.storage.get<StoredTicket>("ticket");
        if (ticket && (hash === undefined || ticket.hash === hash)) await this.ctx.storage.delete("ticket");
        this.closePairing(hash);
        send(ws, control({ t: "ack", what: "pair_close" }));
        return;
      }
      case "kick": {
        const peer = typeof msg.peer === "string" ? msg.peer : "";
        for (const d of this.ctx.getWebSockets(`peer:${peer}`)) this.terminate(d, CLOSE_KICKED, "kicked");
        send(ws, control({ t: "ack", what: "kick" }));
        return;
      }
      default:
        fail("bad_request", "unknown control message");
    }
  }

  /** Checks and stores a signed device list; returns an error message or the version held. */
  private async updateDevices(att: Attachment, list: string, sigText: string): Promise<string | number> {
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
    // Versions are exact integers in both JavaScript and Rust.
    if (!Number.isSafeInteger(parsed.version) || (parsed.version as number) < 0 || parsed.host !== att.host || !Array.isArray(parsed.devices)) {
      return "malformed list";
    }
    const stored = await this.ctx.storage.get<StoredDevices>("devices");
    // Not newer: kept as is. The host learns the version held from the ack.
    if (stored && (parsed.version as number) <= stored.version) return stored.version;
    const keys: Record<string, string> = {};
    const seen = new Set<string>();
    for (const d of parsed.devices as { id?: unknown; key?: unknown; revoked?: unknown }[]) {
      if (typeof d?.id !== "string" || typeof d.key !== "string") return "malformed device";
      if (seen.has(d.id)) return "duplicate device";
      seen.add(d.id);
      const raw = unb64(d.key);
      if (!raw || !(await importKey(raw)) || encodeId(await idOf(raw)) !== d.id) return "device key does not match its id";
      if (d.revoked !== true) keys[d.id] = d.key;
    }
    await this.ctx.storage.put<StoredDevices>("devices", { version: parsed.version as number, list, sig: sigText, keys });
    // Close connections of devices that are no longer allowed.
    for (const ws of this.authed("device")) {
      const a = ws.deserializeAttachment() as Attachment;
      if (!keys[a.device!]) this.terminate(ws, CLOSE_UNAUTHORIZED, "revoked");
    }
    return parsed.version as number;
  }

  /** A new or closed ticket ends the pairing connection of the previous one. */
  private closePairing(hash?: string): void {
    for (const p of this.ctx.getWebSockets("pair")) {
      const a = p.deserializeAttachment() as Attachment | null;
      if (hash === undefined || a?.ticket === hash) this.terminate(p, CLOSE_KICKED, "pairing closed");
    }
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
