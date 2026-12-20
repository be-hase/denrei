// The deployment's configuration: its secret and bindings, declared in cloudflare.config.ts
// (docs/spec/04-transport.md#relay).

import { unb64url } from "./bytes";
import { hmacKey } from "./crypto";

export interface Env {
  /**
   * At least 32 random bytes, base64url: the key that names the client IPs' rate-limit
   * counters, so they hold no addresses. Secret.
   */
  LIMIT_KEY: string;
  /** Every POST per client IP, before its body is read. */
  CLIENT_IP_LIMITER: RateLimit;
}

export interface Config {
  /** `LIMIT_KEY` as an HMAC-SHA-256 key. */
  limitKey: CryptoKey;
}

let cached: { text: string; config: Promise<Config> } | undefined;

/** Reads and checks the configuration. Throws with a message naming what is wrong. */
export function loadConfig(env: Env): Promise<Config> {
  const text = typeof env.LIMIT_KEY === "string" ? env.LIMIT_KEY.trim() : "";
  if (text === "") return Promise.reject(new Error("missing configuration: LIMIT_KEY"));
  if (cached?.text !== text) {
    const raw = unb64url(text);
    const config =
      raw === null || raw.length < 32
        ? Promise.reject(new Error("LIMIT_KEY is not at least 32 bytes in base64url"))
        : hmacKey(raw).then((limitKey) => ({ limitKey }));
    cached = { text, config };
    config.catch(() => {
      if (cached?.config === config) cached = undefined;
    });
  }
  return cached.config;
}
