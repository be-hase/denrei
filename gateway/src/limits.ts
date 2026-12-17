// Rate limits: pushes per token with a Workers rate-limit binding, and bind challenges per
// token and per client IP in a Durable Object, the gateway's only state.

import { DurableObject } from "cloudflare:workers";
import { concat, hex, utf8 } from "./bytes";
import { lp } from "./canonical";
import { hmac } from "./crypto";

export interface Verdict {
  ok: boolean;
  /** Seconds until another attempt can succeed, when `ok` is false. */
  retryAfter: number;
}

export interface RenewalVerdict extends Verdict {
  /** The same renewal was already counted: it is refused without counting again. */
  replay: boolean;
  /** The renewal's `t` isn't fresh by the counter's own clock: refused, not counted. */
  stale: boolean;
}

/**
 * When a renewal's `t` is fresh: less than `lifetime` seconds old, and at most `skew` seconds
 * ahead. The counter remembers a renewal for `keep` seconds beyond that, so it can't be
 * counted twice around the deadline.
 */
export const RENEWAL_FRESHNESS = { lifetime: 600, skew: 60, keep: 120 };

interface Window {
  limit: number;
  /** Seconds. */
  window: number;
}

/** Pushes: 30 per minute per token (cloudflare.config.ts holds the binding's numbers). */
export const PUSH_LIMIT = { limit: 30, period: 60 };
/**
 * Unauthenticated binds per client IP, per minute, counted by a rate-limit binding before
 * any Durable Object is reached (cloudflare.config.ts holds the binding's numbers).
 */
export const BIND_PREFILTER = { limit: 5, period: 60 };
/** Unauthenticated bind challenges per token, per hour. */
export const CHALLENGES_PER_TOKEN: Window = { limit: 3, window: 3600 };
/** Unauthenticated bind challenges per client IP, per hour. */
export const CHALLENGES_PER_IP: Window = { limit: 20, window: 3600 };
/** Renewals signed by the binding's owner, per token, per hour: a budget of their own. */
export const RENEWALS_PER_TOKEN: Window = { limit: 6, window: 3600 };
/** Child bindings for Live Activity tokens, per parent token, per hour. */
export const CHILDREN_PER_TOKEN: Window = { limit: 60, window: 3600 };

export interface PushLimits {
  take(tokenKey: string): Promise<Verdict>;
}

export interface BindLimits {
  /**
   * Counts an unauthenticated challenge: first the client IP's rate-limit binding, then one
   * Durable Object call that counts the IP's hourly budget and the token's.
   */
  challenge(tokenKey: string, ipKey: string, now: number): Promise<Verdict>;
  /**
   * Counts a renewal with the time `t` it was signed for against the token's renewal budget.
   * `renewalKey` names the renewal. The counter checks that `t` is fresh by its own clock.
   */
  renewal(tokenKey: string, renewalKey: string, t: number): Promise<RenewalVerdict>;
  /** Counts a child binding against its parent token's budget. */
  child(parentKey: string): Promise<Verdict>;
}

/** The rate-limit binding counts per Cloudflare location, so the push limit is approximate. */
export function pushLimits(binding: RateLimit): PushLimits {
  return {
    async take(tokenKey) {
      const { success } = await binding.limit({ key: tokenKey });
      return { ok: success, retryAfter: success ? 0 : PUSH_LIMIT.period };
    },
  };
}

export function bindLimits(ns: DurableObjectNamespace<BindLimiter>, prefilter: RateLimit): BindLimits {
  const stub = (name: string) => ns.get(ns.idFromName(name));
  return {
    async challenge(tokenKey, ipKey, now) {
      const { success } = await prefilter.limit({ key: ipKey });
      if (!success) return { ok: false, retryAfter: BIND_PREFILTER.period };
      return stub(`ip:${ipKey}`).challengeFromIp(tokenKey, now);
    },
    async renewal(tokenKey, renewalKey, t) {
      return stub(`token:${tokenKey}`).renewal(renewalKey, t);
    },
    async child(parentKey) {
      return stub(`token:${parentKey}`).child();
    },
  };
}

/**
 * The name of a token's counters: an HMAC of the environment, topic and token, so the
 * counters hold no tokens.
 */
export async function tokenKey(
  limitKey: CryptoKey,
  env: string,
  topic: string,
  token: string,
): Promise<string> {
  const mac = await hmac(limitKey, concat(utf8("denrei-limit-token/1"), lp(env), lp(topic), lp(token)));
  return hex(mac);
}

/** The name of a client IP's counters: an HMAC of the address, or of its /64 for IPv6. */
export async function ipKey(limitKey: CryptoKey, ip: string): Promise<string> {
  const mac = await hmac(limitKey, concat(utf8("denrei-limit-ip/1"), lp(ipPrefix(ip))));
  return hex(mac);
}

/** The name of one renewal, for refusing it when it comes again. */
export async function renewalKey(limitKey: CryptoKey, message: Uint8Array): Promise<string> {
  const mac = await hmac(limitKey, concat(utf8("denrei-limit-renewal/1"), message));
  return hex(mac.subarray(0, 16));
}

/**
 * The part of a client address that is counted. An IPv6 client usually holds a whole /64,
 * so its first 64 bits are counted; IPv4 addresses are counted as they are.
 */
export function ipPrefix(ip: string): string {
  if (!ip.includes(":")) return ip;
  const [head, tail, ...rest] = ip.toLowerCase().split("::");
  if (rest.length > 0) return ip;
  const left = head ? head.split(":") : [];
  const right = tail === undefined ? [] : tail ? tail.split(":") : [];
  if (tail === undefined && left.length !== 8) return ip;
  const groups = [...left, ...Array<string>(8 - left.length - right.length).fill("0"), ...right];
  if (groups.length !== 8 || !groups.every((g) => /^[0-9a-f]{1,4}$/.test(g))) return ip;
  return `${groups
    .slice(0, 4)
    .map((g) => parseInt(g, 16).toString(16))
    .join(":")}::/64`;
}

/** Stored keys: hit times per bucket, and the renewals seen with the time they go stale. */
const CHALLENGES = "c";
const RENEWALS = "r";
const CHILDREN = "k";
const SEEN = "s";
const WINDOWS: Record<string, Window> = {
  // An object is either an IP's or a token's, so one window per key is enough: both
  // challenge windows are an hour.
  [CHALLENGES]: CHALLENGES_PER_TOKEN,
  [RENEWALS]: RENEWALS_PER_TOKEN,
  [CHILDREN]: CHILDREN_PER_TOKEN,
};

/**
 * Sliding-window counters for one client IP (`ip:<key>`) or one token (`token:<key>`). Each
 * object stores at most a few times per bucket, and deletes everything once they have
 * passed.
 */
export class BindLimiter extends DurableObject {
  private kv(): SyncKvStorage {
    return this.ctx.storage.kv;
  }

  /** Counts a hit unless the bucket is full. Writes only when it counts. */
  private take(bucket: string, w: Window, now: number): Verdict {
    const hits = (this.kv().get<number[]>(bucket) ?? []).filter((t) => t > now - w.window);
    if (hits.length >= w.limit) {
      return { ok: false, retryAfter: Math.max(1, hits[0]! + w.window - now) };
    }
    hits.push(now);
    this.kv().put(bucket, hits);
    return { ok: true, retryAfter: 0 };
  }

  /** Schedules the cleanup, unless one is already scheduled. */
  private async cleanupIn(seconds: number): Promise<void> {
    if ((await this.ctx.storage.getAlarm()) === null) {
      await this.ctx.storage.setAlarm(Date.now() + seconds * 1000);
    }
  }

  /**
   * On an IP's object: counts the IP's hourly budget, then the token's on the token's
   * object. A request the IP's budget refuses goes no further.
   */
  async challengeFromIp(tokenKey: string, now: number): Promise<Verdict> {
    const ip = this.take(CHALLENGES, CHALLENGES_PER_IP, now);
    if (!ip.ok) return ip;
    await this.cleanupIn(CHALLENGES_PER_IP.window);
    const ns = this.ctx.exports.BindLimiter;
    return ns.get(ns.idFromName(`token:${tokenKey}`)).challenge(now);
  }

  /** On a token's object: counts an unauthenticated challenge. */
  async challenge(now: number): Promise<Verdict> {
    const v = this.take(CHALLENGES, CHALLENGES_PER_TOKEN, now);
    if (v.ok) await this.cleanupIn(CHALLENGES_PER_TOKEN.window);
    return v;
  }

  /** The object's own clock, in Unix seconds. */
  protected clock(): number {
    return Math.floor(Date.now() / 1000);
  }

  /**
   * On a token's object: counts a renewal signed for `t`, once. Freshness and the markers of
   * renewals already counted both go by this object's clock, and a marker outlives the
   * window in which `t` is fresh, so a renewal can't be counted again near its deadline.
   */
  async renewal(key: string, t: number): Promise<RenewalVerdict> {
    const now = this.clock();
    const f = RENEWAL_FRESHNESS;
    if (t > now + f.skew || now - t >= f.lifetime) {
      return { ok: false, retryAfter: 0, replay: false, stale: true };
    }
    const seen = (this.kv().get<[string, number][]>(SEEN) ?? []).filter(([, u]) => u > now);
    if (seen.some(([k]) => k === key)) return { ok: false, retryAfter: 0, replay: true, stale: false };
    const v = this.take(RENEWALS, RENEWALS_PER_TOKEN, now);
    if (!v.ok) return { ...v, replay: false, stale: false };
    seen.push([key, t + f.lifetime + f.keep]);
    this.kv().put(SEEN, seen);
    await this.cleanupIn(RENEWALS_PER_TOKEN.window);
    return { ...v, replay: false, stale: false };
  }

  /** On a parent token's object: counts a child binding, by this object's clock. */
  async child(): Promise<Verdict> {
    const v = this.take(CHILDREN, CHILDREN_PER_TOKEN, this.clock());
    if (v.ok) await this.cleanupIn(CHILDREN_PER_TOKEN.window);
    return v;
  }

  /** Drops what has passed; deletes everything, or runs again when the rest passes. */
  async alarm(): Promise<void> {
    const now = this.clock();
    let next = Infinity;
    for (const [bucket, w] of Object.entries(WINDOWS)) {
      const hits = (this.kv().get<number[]>(bucket) ?? []).filter((t) => t > now - w.window);
      if (hits.length === 0) this.kv().delete(bucket);
      else {
        this.kv().put(bucket, hits);
        next = Math.min(next, hits[0]! + w.window);
      }
    }
    const seen = (this.kv().get<[string, number][]>(SEEN) ?? []).filter(([, u]) => u > now);
    if (seen.length === 0) this.kv().delete(SEEN);
    else {
      this.kv().put(SEEN, seen);
      next = Math.min(next, ...seen.map(([, u]) => u));
    }
    if (next === Infinity) await this.ctx.storage.deleteAll();
    else await this.ctx.storage.setAlarm(Math.ceil(next * 1000));
  }
}
