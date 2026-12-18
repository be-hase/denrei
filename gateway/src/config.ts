// The deployment's configuration: secrets, variables and bindings, declared in
// cloudflare.config.ts (docs/spec/04-transport.md#push-gateway).

import type { ApnsCredentials } from "./apns";
import { type GatewayKey, loadGatewayKey } from "./crypto";
import type { Environment } from "./objects";
import type { Topics } from "./payloads";

export interface Env {
  /** The APNs authentication key (.p8, PEM). Secret. */
  APNS_KEY_P8: string;
  /** The APNs key's Key ID. Secret. */
  APNS_KEY_ID: string;
  /** The Apple Developer Team ID. Secret. */
  APNS_TEAM_ID: string;
  /** An Ed25519 private key in PKCS#8 (base64 DER or PEM) that signs bindings. Secret. */
  GATEWAY_KEY: string;
  /** The iOS app's bundle ID. */
  TOPIC_IOS: string;
  /** The Mac app's bundle ID. */
  TOPIC_MAC: string;
  /** `sandbox` or `production`: one deployment serves one APNs environment. */
  APNS_ENVIRONMENT: string;
  /** 30 pushes per minute per token. */
  PUSH_LIMITER: RateLimit;
  /** Unauthenticated binds per client IP, in front of the bind counters. */
  BIND_IP_LIMITER: RateLimit;
  /** Every POST per client IP, before its body is read. */
  CLIENT_IP_LIMITER: RateLimit;
}

export interface Config {
  environment: Environment;
  topics: Topics;
  gateway: GatewayKey;
  apns: ApnsCredentials;
}

let cached: { text: string; key: Promise<GatewayKey> } | undefined;

function gatewayKey(text: string): Promise<GatewayKey> {
  if (cached?.text !== text) {
    const key = loadGatewayKey(text);
    cached = { text, key };
    key.catch(() => {
      if (cached?.key === key) cached = undefined;
    });
  }
  return cached.key;
}

/** Reads and checks the configuration. Throws with a message naming what is missing. */
export async function loadConfig(env: Env): Promise<Config> {
  const missing = (
    ["APNS_KEY_P8", "APNS_KEY_ID", "APNS_TEAM_ID", "GATEWAY_KEY", "TOPIC_IOS", "TOPIC_MAC"] as const
  ).filter((k) => typeof env[k] !== "string" || env[k].trim() === "");
  if (missing.length > 0) throw new Error(`missing configuration: ${missing.join(", ")}`);
  const environment = env.APNS_ENVIRONMENT;
  if (environment !== "sandbox" && environment !== "production") {
    throw new Error("APNS_ENVIRONMENT must be sandbox or production");
  }
  return {
    environment,
    topics: { ios: env.TOPIC_IOS, mac: env.TOPIC_MAC },
    gateway: await gatewayKey(env.GATEWAY_KEY),
    apns: {
      keyP8: env.APNS_KEY_P8,
      keyId: env.APNS_KEY_ID.trim(),
      teamId: env.APNS_TEAM_ID.trim(),
    },
  };
}
