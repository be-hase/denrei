// Rate limits: pushes per token with the Workers rate-limit binding, and bind challenges
// per token and per client IP in a Durable Object, the gateway's only state.

import { DurableObject } from "cloudflare:workers";
import { concat, hex, utf8 } from "./bytes";
import { lp } from "./canonical";
import { hmac } from "./crypto";

export interface Verdict {
  ok: boolean;
  /** Seconds until another attempt can succeed, when `ok` is false. */
  retryAfter: number;
}

/** Pushes: 30 per minute per token (the binding in wrangler.jsonc holds the numbers). */
export const PUSH_LIMIT = { limit: 30, period: 60 };
/** Unauthenticated bind challenges per token, per hour. */
export const CHALLENGES_PER_TOKEN = { limit: 3, window: 3600 };
/** Unauthenticated bind challenges per client IP, per hour. */
export const CHALLENGES_PER_IP = { limit: 20, window: 3600 };
/** Renewals signed by the binding's owner, per token, per hour: a budget of their own. */
export const RENEWALS_PER_TOKEN = { limit: 6, window: 3600 };

export interface PushLimits {
  take(tokenKey: string): Promise<Verdict>;
}

export interface BindLimits {
  /** Counts an unauthenticated challenge against the client IP, then the token. */
  challenge(tokenKey: string, ipKey: string, now: number): Promise<Verdict>;
  /** Counts a renewal against the token's renewal budget. */
  renewal(tokenKey: string, now: number): Promise<Verdict>;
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

export function bindLimits(ns: DurableObjectNamespace<BindLimiter>): BindLimits {
  const stub = (name: string) => ns.get(ns.idFromName(name));
  return {
    async challenge(tokenKey, ipKey, now) {
      // The IP first: a client over its own budget doesn't use up the token's.
      const ip = await stub(`ip:${ipKey}`).take(
        "challenge",
        CHALLENGES_PER_IP.limit,
        CHALLENGES_PER_IP.window,
        now,
      );
      if (!ip.ok) return ip;
      return stub(`token:${tokenKey}`).take(
        "challenge",
        CHALLENGES_PER_TOKEN.limit,
        CHALLENGES_PER_TOKEN.window,
        now,
      );
    },
    async renewal(tokenKey, now) {
      return stub(`token:${tokenKey}`).take(
        "renewal",
        RENEWALS_PER_TOKEN.limit,
        RENEWALS_PER_TOKEN.window,
        now,
      );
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
  const mac = await hmac(limitKey, concat(utf8("rca-limit-token/1"), lp(env), lp(topic), lp(token)));
  return hex(mac);
}

/** The name of a client IP's counter: an HMAC of the address, or of its /64 for IPv6. */
export async function ipKey(limitKey: CryptoKey, ip: string): Promise<string> {
  const mac = await hmac(limitKey, concat(utf8("rca-limit-ip/1"), lp(ipPrefix(ip))));
  return hex(mac);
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

/**
 * Sliding-window counters for one token or one client IP. The object deletes everything
 * once its windows have passed.
 */
export class BindLimiter extends DurableObject {
  async take(bucket: string, limit: number, window: number, now: number): Promise<Verdict> {
    const key = `hits:${bucket}`;
    const hits = ((await this.ctx.storage.get<number[]>(key)) ?? []).filter(
      (t) => t > now - window,
    );
    if (hits.length >= limit) {
      return { ok: false, retryAfter: Math.max(1, hits[0]! + window - now) };
    }
    hits.push(now);
    await this.ctx.storage.put(key, hits);
    // Cleanup runs on the runtime's clock, a window after the latest hit.
    const end = Date.now() + window * 1000;
    const alarm = await this.ctx.storage.getAlarm();
    if (alarm === null || alarm < end) await this.ctx.storage.setAlarm(end);
    return { ok: true, retryAfter: 0 };
  }

  async alarm(): Promise<void> {
    await this.ctx.storage.deleteAll();
  }
}
