// The deployment's configuration: its secrets, variables and bindings, declared in cloudflare.config.ts
// (docs/spec/04-transport.md#relay).

import { unb64url } from "./bytes";
import { hmacKey, hpkePrivateKey, p256SigningKey, rsaSigningKey } from "./crypto";
import type { ApnsKey } from "./apns";
import type { FcmKey } from "./fcm";
import { type NotifyConfig, NotSetUp } from "./notify";

export interface Env {
  /**
   * At least 32 random bytes, base64url: the key that names the rate-limit counters of client
   * IPs, hosts and tokens, so they hold none of these. Secret.
   */
  LIMIT_KEY: string;
  /** A P-256 private key, 32 bytes, base64url: devices seal their tokens to it. Secret. */
  NOTIFY_KEY: string;
  /** The APNs signing key, Apple's `.p8` file as it is, and its id and the team's. Secret. */
  APNS_KEY: string;
  APNS_KEY_ID: string;
  APNS_TEAM_ID: string;
  /** The key of the Google service account that sends through FCM: its JSON file as it is. Secret. */
  FCM_KEY: string;
  /** The bundle identifiers and package names of the deployment's apps, separated by commas. */
  NOTIFY_APPS: string;
  /** Every POST per client IP, before its body is read. */
  CLIENT_IP_LIMITER: RateLimit;
  /** Notifications per host, and per token. */
  NOTIFY_LIMITER: RateLimit;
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

let cachedNotify: { text: string; config: Promise<NotifyConfig> } | undefined;

/** The names among `names` that have no value. */
function missing(env: Env, names: readonly (keyof Env)[]): string[] {
  // "unset": scripts/secrets-file.mjs writes it for a value not given yet.
  return names.filter((n) => {
    const value: unknown = env[n];
    return typeof value !== "string" || ["", "unset"].includes(value.trim());
  });
}

const none = (names: string[]) => `missing configuration: ${names.join(", ")}`;

async function readApns(env: Env): Promise<ApnsKey | NotSetUp> {
  const without = missing(env, ["APNS_KEY", "APNS_KEY_ID", "APNS_TEAM_ID"]);
  if (without.length > 0) return new NotSetUp(none(without));
  try {
    return { key: await p256SigningKey(env.APNS_KEY), keyId: env.APNS_KEY_ID.trim(), teamId: env.APNS_TEAM_ID.trim() };
  } catch {
    // An error of the key's own says nothing of what the key is.
    return new NotSetUp("APNS_KEY is not a PKCS#8 key");
  }
}

async function readFcm(env: Env): Promise<FcmKey | NotSetUp> {
  if (missing(env, ["FCM_KEY"]).length > 0) return new NotSetUp(none(["FCM_KEY"]));
  try {
    const { client_email: email, project_id: project, private_key: pem } = JSON.parse(env.FCM_KEY) as Record<string, unknown>;
    if (typeof email !== "string" || typeof pem !== "string") throw new Error();
    if (typeof project !== "string" || !/^[a-z0-9-]+$/.test(project)) throw new Error();
    return { key: await rsaSigningKey(pem), email, project };
  } catch {
    return new NotSetUp("FCM_KEY is not a service account's key");
  }
}

async function readNotify(env: Env): Promise<NotifyConfig> {
  const without = missing(env, ["NOTIFY_KEY", "NOTIFY_APPS"]);
  if (without.length > 0) throw new Error(none(without));
  const raw = unb64url(env.NOTIFY_KEY.trim());
  if (raw === null || raw.length !== 32) throw new Error("NOTIFY_KEY is not 32 bytes in base64url");
  const key = await hpkePrivateKey(raw).catch(() => Promise.reject(new Error("NOTIFY_KEY is not a P-256 private key")));
  return {
    key,
    apns: await readApns(env),
    fcm: await readFcm(env),
    apps: env.NOTIFY_APPS.split(",").map((a) => a.trim()).filter((a) => a !== ""),
  };
}

/**
 * What sending notifications needs. The relay works without it, and each service without the
 * other. Throws as `loadConfig` does.
 */
export function loadNotify(env: Env): Promise<NotifyConfig> {
  const text = JSON.stringify([env.NOTIFY_KEY, env.APNS_KEY, env.APNS_KEY_ID, env.APNS_TEAM_ID, env.FCM_KEY, env.NOTIFY_APPS]);
  if (cachedNotify?.text !== text) {
    const config = readNotify(env);
    cachedNotify = { text, config };
    config.catch(() => {
      if (cachedNotify?.config === config) cachedNotify = undefined;
    });
  }
  return cachedNotify.config;
}
