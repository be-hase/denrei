// Writes secrets.<mode>.json, the gateway's secrets for `cf deploy --secrets-file`:
//   npm run secrets -- <sandbox|production> --p8 <AuthKey_XXXXXXXXXX.p8> --key-id <id> --team-id <id> [--new-gateway-key]
//
// GATEWAY_KEY is long-lived: it signs every binding, and replacing it makes every app bind
// again. So the script keeps the key of an existing secrets file, and makes a new one only
// for a new gateway, when asked with --new-gateway-key. The file is ignored by git and
// written with mode 0600; keep it safe and keep a backup: Cloudflare doesn't show a secret's
// value again.
import { randomBytes, generateKeyPairSync } from "node:crypto";
import { chmodSync, closeSync, existsSync, fsyncSync, openSync, readFileSync, renameSync, rmSync, writeSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { parseArgs } from "node:util";

export const USAGE =
  "usage: npm run secrets -- <sandbox|production> --p8 <file> --key-id <id> --team-id <id> [--new-gateway-key]";

/** A failure whose message is safe to print: it never holds secret values. */
export class SecretsError extends Error {}

function newGatewayKey() {
  return generateKeyPairSync("ed25519").privateKey.export({ format: "der", type: "pkcs8" }).toString("base64");
}

/** Reads the GATEWAY_KEY of an existing secrets file, without ever printing its contents. */
function existingGatewayKey(path) {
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
  const key = value !== null && typeof value === "object" ? value.GATEWAY_KEY : undefined;
  return typeof key === "string" && key.trim() !== "" ? key : undefined;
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
 * Writes the secrets file of `mode` in `dir`. Returns its path and whether its GATEWAY_KEY
 * is new.
 */
export function writeSecrets({ mode, p8, keyId, teamId, newKey = false, dir = "." }) {
  if ((mode !== "sandbox" && mode !== "production") || !p8 || !keyId || !teamId) {
    throw new SecretsError(USAGE);
  }
  const path = join(resolve(dir), `secrets.${mode}.json`);
  const existing = existsSync(path) ? existingGatewayKey(path) : undefined;
  if (existing !== undefined && newKey) {
    throw new SecretsError(
      `${path} already has a GATEWAY_KEY. Replacing it makes every app bind again; ` +
        "if you really mean to, move the file away first, then run with --new-gateway-key.",
    );
  }
  if (existing === undefined && !newKey) {
    throw new SecretsError(
      `${path} has no GATEWAY_KEY to keep. GATEWAY_KEY signs every binding: a new one makes ` +
        "every app bind again. If this gateway is already deployed, put back the secrets file " +
        "you deployed it with (from your backup; Cloudflare doesn't show secret values). " +
        "For a new gateway, run again with --new-gateway-key.",
    );
  }
  let apnsKey;
  try {
    apnsKey = readFileSync(p8, "utf8");
  } catch {
    throw new SecretsError(`${p8} can't be read`);
  }
  const secrets = {
    APNS_KEY_P8: apnsKey,
    APNS_KEY_ID: keyId,
    APNS_TEAM_ID: teamId,
    GATEWAY_KEY: existing ?? newGatewayKey(),
  };
  writePrivate(path, `${JSON.stringify(secrets, null, 2)}\n`);
  return { path, newKey: existing === undefined };
}

function main(argv) {
  let parsed;
  try {
    parsed = parseArgs({
      args: argv,
      allowPositionals: true,
      options: {
        p8: { type: "string" },
        "key-id": { type: "string" },
        "team-id": { type: "string" },
        "new-gateway-key": { type: "boolean", default: false },
      },
    });
  } catch {
    throw new SecretsError(USAGE);
  }
  const { values, positionals } = parsed;
  const { path, newKey } = writeSecrets({
    mode: positionals[0],
    p8: values.p8,
    keyId: values["key-id"],
    teamId: values["team-id"],
    newKey: values["new-gateway-key"],
  });
  console.error(
    newKey
      ? `wrote ${path} with a new GATEWAY_KEY. Back the file up: losing the key makes every app bind again.`
      : `wrote ${path} (kept its GATEWAY_KEY)`,
  );
}

if (process.argv[1] !== undefined && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    main(process.argv.slice(2));
  } catch (e) {
    console.error(e instanceof SecretsError ? e.message : "secrets-file failed");
    process.exit(e instanceof SecretsError && e.message === USAGE ? 2 : 1);
  }
}
