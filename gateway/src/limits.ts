// Rate limits, with Workers rate-limit bindings: every POST and host connection per client IP, and notifications
// per host and per token. The relay's per-sender budgets are the host objects' (src/room.ts).

import { concat, hex, lp, utf8 } from "./bytes";
import { hmac } from "./crypto";

export interface Verdict {
  ok: boolean;
  /** Seconds until another attempt can succeed, when `ok` is false. */
  retryAfter: number;
}

/**
 * Every POST and host connection per client IP (/64 for IPv6), per minute, counted by a rate-limit binding before
 * the body is read, so no request beyond it costs a signature check (cloudflare.config.ts
 * holds the binding's numbers). It sits above what a few phones behind one address send
 * before the host objects' per-sender budgets stop them, and the few connections a minute that a
 * host makes while it can't connect.
 */
export const CLIENT_IP_LIMIT = { limit: 600, period: 60 };

export interface ClientLimits {
  /** Counts a request from the client IP named by `ipKey`. */
  take(ipKey: string): Promise<Verdict>;
}

/** The rate-limit binding counts per Cloudflare location, so the client limit is approximate. */
export function clientLimits(binding: RateLimit): ClientLimits {
  return {
    async take(ipKey) {
      const { success } = await binding.limit({ key: ipKey });
      return { ok: success, retryAfter: success ? 0 : CLIENT_IP_LIMIT.period };
    },
  };
}

/** The name of a client IP's counters: an HMAC of the address, or of its /64 for IPv6. */
export async function ipKey(limitKey: CryptoKey, ip: string): Promise<string> {
  const mac = await hmac(limitKey, concat(utf8("denrei-limit-ip/1"), lp(ipPrefix(ip))));
  return hex(mac);
}

/**
 * The part of a client address that is counted. An IPv6 client usually holds a whole /64,
 * so its first 64 bits are counted; IPv4 addresses are counted as they are. An IPv6 address
 * written with a dotted IPv4 tail (`::ffff:192.0.2.1`) is read as the same 128 bits.
 */
export function ipPrefix(ip: string): string {
  if (!ip.includes(":")) return ip;
  const text = dottedTailToHex(ip.toLowerCase());
  if (text === null) return ip;
  const [head, tail, ...rest] = text.split("::");
  if (rest.length > 0) return ip;
  const left = head ? head.split(":") : [];
  const right = tail === undefined ? [] : tail ? tail.split(":") : [];
  // Without `::` there are 8 groups; `::` stands for at least one.
  if (tail === undefined ? left.length !== 8 : left.length + right.length > 7) return ip;
  const groups = [...left, ...Array<string>(8 - left.length - right.length).fill("0"), ...right];
  if (groups.length !== 8 || !groups.every((g) => /^[0-9a-f]{1,4}$/.test(g))) return ip;
  return `${groups
    .slice(0, 4)
    .map((g) => parseInt(g, 16).toString(16))
    .join(":")}::/64`;
}

/**
 * Rewrites a dotted IPv4 tail of an IPv6 address as two hex groups; null when the tail
 * isn't a dotted IPv4 address. Addresses without a dot come back as they are.
 */
function dottedTailToHex(ip: string): string | null {
  const at = ip.lastIndexOf(":");
  const tail = ip.slice(at + 1);
  if (!tail.includes(".")) return ip;
  const parts = tail.split(".");
  if (parts.length !== 4 || !parts.every((p) => /^(0|[1-9][0-9]{0,2})$/.test(p) && Number(p) <= 255)) {
    return null;
  }
  const [a, b, c, d] = parts.map(Number) as [number, number, number, number];
  return `${ip.slice(0, at + 1)}${((a << 8) | b).toString(16)}:${((c << 8) | d).toString(16)}`;
}

/** Notifications per host, and per token, a minute (cloudflare.config.ts holds the binding's numbers). */
export const NOTIFY_LIMIT = { limit: 60, period: 60 };

/** The name of a host's or a token's counter: an HMAC, so that it holds neither. */
export async function counterName(limitKey: CryptoKey, what: "host" | "token", value: string): Promise<string> {
  return hex(await hmac(limitKey, concat(utf8(`denrei-limit-${what}/1`), lp(value))));
}
