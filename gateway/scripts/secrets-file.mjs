// Writes secrets.<mode>.json, the gateway's secrets for `cf deploy --secrets-file`:
//   npm run secrets -- <sandbox|production> [--apns-key AuthKey_<id>.p8] [--team <id>] [--fcm-key <file>.json] [--apps <id>,<id>]
//
// LIMIT_KEY, 32 random bytes, names the rate-limit counters. Replacing it costs nothing: the
// counters last a minute. NOTIFY_KEY is the private key that the apps seal their push tokens
// to, and the apps have its public key built in: losing it takes new app builds, so back the
// file up. The rest is what sending through APNs and FCM needs, from the options. `cf deploy` refuses
// a file without a secret the configuration declares, so one not given yet is written as
// "unset", which the Worker reads as missing.
//
// The script keeps what an existing file has, and makes the two keys otherwise. A LIMIT_KEY the
// Worker wouldn't take is replaced; for a NOTIFY_KEY the script stops instead. It prints the
// public notification key, for the app's DENREI_NOTIFY_KEY settings, and no secret. The file is
// ignored by git and written with mode 0600.
import { createECDH, createPrivateKey, randomBytes } from "node:crypto";
import { chmodSync, closeSync, existsSync, fsyncSync, openSync, readFileSync, renameSync, rmSync, writeSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { parseArgs } from "node:util";

export const USAGE =
  "usage: npm run secrets -- <sandbox|production> [--apns-key AuthKey_<id>.p8] [--team <id>] [--fcm-key <file>.json] [--apps <id>,<id>]";

/** A failure whose message is safe to print: it never holds secret values. */
export class SecretsError extends Error {}

/** What stands for a value not given yet (src/config.ts). */
export const UNSET = "unset";

/** Whether `key` is a LIMIT_KEY the Worker takes: at least 32 bytes in base64url, unpadded. */
export function validKey(key) {
  const raw = Buffer.from(key, "base64url");
  return raw.length >= 32 && raw.toString("base64url") === key;
}

/** The public key of a NOTIFY_KEY, base64url of the SEC1 point; `undefined` for one the Worker wouldn't take. */
export function publicKey(key) {
  if (typeof key !== "string") return undefined;
  const raw = Buffer.from(key.trim(), "base64url");
  // As the Worker reads it: the one text for these 32 bytes.
  if (raw.length !== 32 || raw.toString("base64url") !== key.trim()) return undefined;
  try {
    const ecdh = createECDH("prime256v1");
    ecdh.setPrivateKey(raw);
    return ecdh.getPublicKey("base64url", "uncompressed");
  } catch {
    return undefined;
  }
}

function newNotifyKey() {
  const ecdh = createECDH("prime256v1");
  ecdh.generateKeys();
  // The scalar without the leading zeros that Node leaves out.
  return Buffer.concat([Buffer.alloc(32), ecdh.getPrivateKey()]).subarray(-32).toString("base64url");
}

/** Reads an existing secrets file, without ever printing its contents. */
function readSecrets(path) {
  let text;
  try {
    text = readFileSync(path, "utf8");
  } catch {
    throw new SecretsError(`${path} can't be read`);
  }
  let value;
  try {
    value = JSON.parse(text);
  } catch {
    // The parser's message quotes the text around the error, which may be a secret.
    throw new SecretsError(`${path} is not valid JSON`);
  }
  if (value === null || typeof value !== "object" || Array.isArray(value)) throw new SecretsError(`${path} isn't a JSON object`);
  return value;
}

/** Apple's `.p8` file, whose name has the key's id. */
function readApnsKey(path) {
  const id = /^AuthKey_([A-Z0-9]{10})\.p8$/.exec(basename(path))?.[1];
  if (id === undefined) throw new SecretsError("--apns-key: the file's name isn't AuthKey_<10 characters>.p8, as Apple gives it");
  try {
    const key = createPrivateKey(readFileSync(path, "utf8"));
    if (key.asymmetricKeyDetails?.namedCurve !== "prime256v1") throw new Error();
    // The Worker takes PKCS#8 only.
    return { APNS_KEY: key.export({ type: "pkcs8", format: "pem" }), APNS_KEY_ID: id };
  } catch {
    throw new SecretsError("--apns-key: not a P-256 key that can be read");
  }
}

/** The key file of a Google service account: what the Worker reads of it. */
function readFcmKey(path) {
  try {
    const { client_email, project_id, private_key } = JSON.parse(readFileSync(path, "utf8"));
    if (typeof client_email !== "string" || !/^[a-z0-9-]+$/.test(project_id)) throw new Error();
    if (createPrivateKey(private_key).asymmetricKeyType !== "rsa") throw new Error();
    return { FCM_KEY: JSON.stringify({ client_email, project_id, private_key }) };
  } catch {
    throw new SecretsError("--fcm-key: not a service account's key file that can be read");
  }
}

/** Writes `path` with mode 0600, through a temporary file renamed over it. */
function writePrivate(path, text) {
  const tmp = `${path}.${process.pid}.${randomBytes(6).toString("hex")}.tmp`;
  let fd;
  try {
    fd = openSync(tmp, "wx", 0o600);
    writeSync(fd, text);
    fsyncSync(fd);
    closeSync(fd);
    fd = undefined;
    chmodSync(tmp, 0o600);
    renameSync(tmp, path);
    chmodSync(path, 0o600);
  } catch (e) {
    if (fd !== undefined) closeSync(fd);
    rmSync(tmp, { force: true });
    throw new SecretsError(`can't write ${path}: ${e.code ?? "error"}`);
  }
}

/**
 * Writes the secrets file of `mode` in `dir`. Returns its path, which keys are new, the public
 * notification key, and what notifications still lack.
 */
export function writeSecrets({ mode, dir = ".", apnsKey, team, fcmKey, apps }) {
  if (mode !== "sandbox" && mode !== "production") throw new SecretsError(USAGE);
  const path = join(resolve(dir), `secrets.${mode}.json`);
  const old = existsSync(path) ? readSecrets(path) : {};
  const newKeys = [];
  let limitKey = typeof old.LIMIT_KEY === "string" ? old.LIMIT_KEY.trim() : "";
  if (!validKey(limitKey)) {
    limitKey = randomBytes(32).toString("base64url");
    newKeys.push("LIMIT_KEY");
  }
  let notifyKey = old.NOTIFY_KEY;
  if (notifyKey === undefined) {
    notifyKey = newNotifyKey();
    newKeys.push("NOTIFY_KEY");
  }
  const notifyPublic = publicKey(notifyKey);
  if (notifyPublic === undefined) {
    throw new SecretsError(`the NOTIFY_KEY in ${path} isn't one the Worker takes: put the right one back, or remove it to make a new one, which needs new app builds`);
  }
  const secrets = {
    LIMIT_KEY: limitKey,
    NOTIFY_KEY: notifyKey,
    APNS_KEY: old.APNS_KEY,
    APNS_KEY_ID: old.APNS_KEY_ID,
    ...(apnsKey === undefined ? {} : readApnsKey(apnsKey)),
    APNS_TEAM_ID: team ?? old.APNS_TEAM_ID,
    FCM_KEY: old.FCM_KEY,
    ...(fcmKey === undefined ? {} : readFcmKey(fcmKey)),
    NOTIFY_APPS: apps ?? old.NOTIFY_APPS,
  };
  const missing = Object.keys(secrets).filter((name) => typeof secrets[name] !== "string" || ["", UNSET].includes(secrets[name].trim()));
  for (const name of missing) secrets[name] = UNSET;
  writePrivate(path, `${JSON.stringify(secrets, null, 2)}\n`);
  return { path, newKeys, notifyPublic, missing };
}

function main(argv) {
  let parsed;
  try {
    const text = { type: "string" };
    parsed = parseArgs({ args: argv, allowPositionals: true, options: { "apns-key": text, team: text, "fcm-key": text, apps: text } });
  } catch {
    throw new SecretsError(USAGE);
  }
  const { values, positionals } = parsed;
  if (positionals.length !== 1) throw new SecretsError(USAGE);
  const r = writeSecrets({ mode: positionals[0], apnsKey: values["apns-key"], team: values.team, fcmKey: values["fcm-key"], apps: values.apps });
  console.error(`wrote ${r.path} ${r.newKeys.length > 0 ? `with a new ${r.newKeys.join(" and ")}` : "(kept its keys)"}`);
  console.error(`the public notification key: ${r.notifyPublic}`);
  if (r.missing.length > 0) console.error(`notifications also need: ${r.missing.join(", ")}`);
}

if (process.argv[1] !== undefined && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    main(process.argv.slice(2));
  } catch (e) {
    console.error(e instanceof SecretsError ? e.message : "secrets-file failed");
    process.exit(e instanceof SecretsError && e.message === USAGE ? 2 : 1);
  }
}
