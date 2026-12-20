// A host's Durable Object: it holds the WebSocket of the host's daemon and forwards the relay
// requests the Worker checked to it (docs/spec/04-transport.md#relay). It stores nothing:
// the socket survives hibernation with its attachment, and the rest lives in memory.

import { DurableObject } from "cloudflare:workers";
import { unb64url } from "./bytes";
import type { Env } from "./config";
import { type Relayed, REQUEST_WINDOW, checkHostAuth, randomId } from "./relay";

/** A connection must prove the host key within this time. */
export const AUTH_WITHIN = 10_000;
/** A host whose last ping is older than this counts as offline. */
export const STALE_AFTER = 75_000;
/** How long a request waits for the host's reply. */
export const REPLY_WITHIN = 10_000;
/** Requests waiting for a reply at once. */
export const MAX_WAITING = 16;
/** Requests of one sender waiting at once: a sender can't take every place. */
export const PER_SENDER_WAITING = 4;
/** Requests a sender may make a minute. */
export const PER_SENDER = 30;
/** Connections that haven't proved the key yet, at once. */
export const MAX_PENDING = 4;
/** Request ids remembered at once. */
export const MAX_SEEN = 2048;
/** How long a request id is remembered: past the end of its freshness window. */
const SEEN_FOR = 2 * REQUEST_WINDOW * 1000 + 10_000;

interface Attachment {
  state: "pending" | "ready";
  /** The challenge, base64url. */
  nonce: string;
  /** The host key the connection claims, base64url. */
  key: string;
  /** The gateway origin the proof covers. */
  origin: string;
  /** When the connection opened (pending) or proved the key (ready), ms. */
  since: number;
  /** Tells this connection's replies and waiters from another's. */
  conn: string;
}

/** What the Worker answers a relay request with. */
export interface RelayAnswer {
  status: number;
  body: { reply?: string | null; error?: string; retry_after?: number };
}

interface Waiter {
  conn: string;
  sender: string;
  done(answer: RelayAnswer): void;
}

const offline: RelayAnswer = { status: 503, body: { error: "offline" } };
/** A request sent to the host that got no reply: it may have reached the host. */
const noReply: RelayAnswer = { status: 504, body: { error: "no reply" } };

export class HostRoom extends DurableObject<Env> {
  private readonly waiting = new Map<string, Waiter>();
  private readonly seen = new Map<string, number>();
  private readonly budgets = new Map<string, { start: number; count: number }>();

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    // Answered by the runtime without waking the object; its time tells whether the host lives.
    ctx.setWebSocketAutoResponse(new WebSocketRequestResponsePair("ping", "pong"));
  }

  /** A WebSocket upgrade from the host's daemon. `key` was checked to be a P-256 key. */
  override async fetch(req: Request): Promise<Response> {
    if (req.headers.get("upgrade")?.toLowerCase() !== "websocket") {
      return new Response("expected a WebSocket", { status: 426 });
    }
    const url = new URL(req.url);
    const key = url.searchParams.get("key") ?? "";
    const now = Date.now();
    // Strangers may open connections they can't prove; only a few wait at once.
    const pending = this.sockets("pending").sort((a, b) => a[1].since - b[1].since);
    for (const [ws] of pending.slice(0, Math.max(0, pending.length - MAX_PENDING + 1))) ws.close(4008, "too many");
    const pair = new WebSocketPair();
    const client = pair[0];
    const server = pair[1];
    this.ctx.acceptWebSocket(server);
    const nonce = randomId(32);
    const a: Attachment = { state: "pending", nonce, key, origin: url.host, since: now, conn: randomId(8) };
    server.serializeAttachment(a);
    server.send(JSON.stringify({ t: "challenge", nonce }));
    return new Response(null, { status: 101, webSocket: client });
  }

  override async webSocketMessage(ws: WebSocket, data: string | ArrayBuffer): Promise<void> {
    const a = ws.deserializeAttachment() as Attachment | null;
    if (a === null || typeof data !== "string" || data.length > 16 * 1024) {
      ws.close(4000, "malformed");
      return;
    }
    let m: Record<string, unknown>;
    try {
      const v: unknown = JSON.parse(data);
      if (typeof v !== "object" || v === null || Array.isArray(v)) throw new Error();
      m = v as Record<string, unknown>;
    } catch {
      ws.close(4000, "malformed");
      return;
    }
    if (a.state === "pending") {
      const nonce = unb64url(a.nonce);
      const fresh = Date.now() - a.since <= AUTH_WITHIN;
      const ok =
        m.t === "auth" &&
        typeof m.sig === "string" &&
        nonce !== null &&
        fresh &&
        (await checkHostAuth(a.key, a.origin, nonce, m.sig));
      if (!ok) {
        ws.close(4003, "not proved");
        return;
      }
      // The newest proved connection is the host's: any other is replaced.
      for (const [other, o] of this.sockets("ready")) {
        this.fail(o.conn);
        other.close(4001, "replaced");
      }
      ws.serializeAttachment({ ...a, state: "ready", since: Date.now() } satisfies Attachment);
      ws.send(JSON.stringify({ t: "ready" }));
      return;
    }
    if (m.t === "reply" && typeof m.id === "string") {
      const w = this.waiting.get(m.id);
      if (w === undefined || w.conn !== a.conn) return;
      const message = typeof m.message === "string" ? m.message : null;
      w.done({ status: 200, body: { reply: message } });
    }
  }

  override async webSocketClose(ws: WebSocket): Promise<void> {
    const a = ws.deserializeAttachment() as Attachment | null;
    if (a !== null) this.fail(a.conn);
  }

  override async webSocketError(ws: WebSocket): Promise<void> {
    await this.webSocketClose(ws);
  }

  /** Forwards a checked request to the host and waits for its reply. */
  async relay(r: Relayed): Promise<RelayAnswer> {
    const now = Date.now();
    for (const [ws, a] of this.sockets("pending")) if (now - a.since > AUTH_WITHIN) ws.close(4003, "not proved");
    for (const [id, until] of this.seen) if (until <= now) this.seen.delete(id);
    if (this.seen.has(r.id)) return { status: 409, body: { error: "replayed" } };
    if (this.seen.size >= MAX_SEEN || this.waiting.size >= MAX_WAITING) return busy(5);
    let mine = 0;
    for (const w of this.waiting.values()) if (w.sender === r.sender) mine += 1;
    if (mine >= PER_SENDER_WAITING) return busy(1);
    if (!this.take(r.sender, now)) return busy(60);
    const host = this.current(now);
    if (host === undefined) return offline;
    const [ws, a] = host;
    this.seen.set(r.id, now + SEEN_FOR);
    const answer = new Promise<RelayAnswer>((resolve) => {
      const timer = setTimeout(() => finish(noReply), REPLY_WITHIN);
      const finish = (x: RelayAnswer) => {
        clearTimeout(timer);
        if (this.waiting.get(r.id)?.conn === a.conn) this.waiting.delete(r.id);
        resolve(x);
      };
      this.waiting.set(r.id, { conn: a.conn, sender: r.sender, done: finish });
    });
    try {
      ws.send(JSON.stringify({ t: "message", id: r.id, purpose: r.purpose, sender: r.sender, message: r.message }));
    } catch {
      this.waiting.get(r.id)?.done(offline);
    }
    return answer;
  }

  /** The proved connection, if its daemon pinged lately. */
  private current(now: number): [WebSocket, Attachment] | undefined {
    const ready = this.sockets("ready").sort((x, y) => y[1].since - x[1].since)[0];
    if (ready === undefined) return undefined;
    const [ws, a] = ready;
    const pinged = this.ctx.getWebSocketAutoResponseTimestamp(ws)?.getTime() ?? 0;
    if (now - Math.max(a.since, pinged) > STALE_AFTER) return undefined;
    return ready;
  }

  private sockets(state: Attachment["state"]): [WebSocket, Attachment][] {
    const out: [WebSocket, Attachment][] = [];
    for (const ws of this.ctx.getWebSockets()) {
      const a = ws.deserializeAttachment() as Attachment | null;
      if (a?.state === state) out.push([ws, a]);
    }
    return out;
  }

  /**
   * Ends the waits on a connection that went away. Their requests were sent on it and may
   * have reached the host, so they end as unanswered, not as offline.
   */
  private fail(conn: string): void {
    for (const w of [...this.waiting.values()]) if (w.conn === conn) w.done(noReply);
  }

  /** Counts one request of `sender` in its minute; false when the minute's budget is spent. */
  private take(sender: string, now: number): boolean {
    for (const [s, b] of this.budgets) if (now - b.start >= 60_000) this.budgets.delete(s);
    const b = this.budgets.get(sender) ?? { start: now, count: 0 };
    if (b.count >= PER_SENDER) return false;
    b.count += 1;
    this.budgets.set(sender, b);
    return true;
  }
}

function busy(retryAfter: number): RelayAnswer {
  return { status: 429, body: { error: "rate limited", retry_after: retryAfter } };
}
