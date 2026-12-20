// Writes secrets.<mode>.json, the gateway's secrets for `cf deploy --secrets-file`:
//   npm run secrets -- <sandbox|production>
//
// The one secret is LIMIT_KEY, 32 random bytes that name the client IPs' rate-limit counters.
// The script keeps the key of an existing file and makes one otherwise, or in place of one the
// Worker wouldn't take. Replacing it costs nothing: the counters last a minute. The file is ignored by git and written with mode 0600.
import { randomBytes } from "node:crypto";
import { chmodSync, closeSync, existsSync, fsyncSync, openSync, readFileSync, renameSync, rmSync, writeSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

export const USAGE = "usage: npm run secrets -- <sandbox|production>";

/** A failure whose message is safe to print: it never holds secret values. */
export class SecretsError extends Error {}

/** Whether `key` is a LIMIT_KEY the Worker takes: at least 32 bytes in base64url, unpadded. */
export function validKey(key) {
  return /^[A-Za-z0-9_-]+$/.test(key) && key.length % 4 !== 1 && Buffer.from(key, "base64url").length >= 32;
}

/**
 * Reads the LIMIT_KEY of an existing secrets file, without ever printing its contents;
 * `undefined` for none, or for one the Worker wouldn't take.
 */
function existingKey(path) {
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
  const key = value !== null && typeof value === "object" ? value.LIMIT_KEY : undefined;
  return typeof key === "string" && validKey(key.trim()) ? key.trim() : undefined;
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

/** Writes the secrets file of `mode` in `dir`. Returns its path and whether its key is new. */
export function writeSecrets({ mode, dir = "." }) {
  if (mode !== "sandbox" && mode !== "production") throw new SecretsError(USAGE);
  const path = join(resolve(dir), `secrets.${mode}.json`);
  const existing = existsSync(path) ? existingKey(path) : undefined;
  const secrets = { LIMIT_KEY: existing ?? randomBytes(32).toString("base64url") };
  writePrivate(path, `${JSON.stringify(secrets, null, 2)}\n`);
  return { path, newKey: existing === undefined };
}

function main(argv) {
  if (argv.length !== 1) throw new SecretsError(USAGE);
  const { path, newKey } = writeSecrets({ mode: argv[0] });
  console.error(newKey ? `wrote ${path} with a new LIMIT_KEY` : `wrote ${path} (kept its LIMIT_KEY)`);
}

if (process.argv[1] !== undefined && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    main(process.argv.slice(2));
  } catch (e) {
    console.error(e instanceof SecretsError ? e.message : "secrets-file failed");
    process.exit(e instanceof SecretsError && e.message === USAGE ? 2 : 1);
  }
}
