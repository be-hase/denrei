// scripts/secrets-file.mjs, run in Node.

import { execFileSync, spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdtempSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { beforeEach, describe, expect, it } from "vitest";
import { SecretsError, USAGE, writeSecrets } from "../scripts/secrets-file.mjs";

const script = new URL("../scripts/secrets-file.mjs", import.meta.url).pathname;
let dir;
let p8;
const file = () => join(dir, "secrets.sandbox.json");
const read = () => JSON.parse(readFileSync(file(), "utf8"));
const mode = () => statSync(file()).mode & 0o777;
const args = (extra = {}) => ({ mode: "sandbox", p8, keyId: "KEY1", teamId: "TEAM1", dir, ...extra });

beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), "denrei-secrets-"));
  p8 = join(dir, "AuthKey.p8");
  writeFileSync(p8, "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n");
});

describe("secrets file", () => {
  it("makes a GATEWAY_KEY only when asked, and writes the file 0600", () => {
    expect(writeSecrets(args({ newKey: true })).newKey).toBe(true);
    const s = read();
    expect(Object.keys(s).sort()).toEqual(["APNS_KEY_ID", "APNS_KEY_P8", "APNS_TEAM_ID", "GATEWAY_KEY"]);
    expect(s.APNS_KEY_P8).toBe(readFileSync(p8, "utf8"));
    const der = Buffer.from(s.GATEWAY_KEY, "base64");
    expect(der.length).toBe(48);
    expect(der.subarray(0, 16).toString("hex")).toBe("302e020100300506032b657004220420");
    expect(mode()).toBe(0o600);
  });

  it("keeps the GATEWAY_KEY of an existing file, and makes the file 0600 again", () => {
    writeSecrets(args({ newKey: true }));
    const key = read().GATEWAY_KEY;
    chmodSync(file(), 0o644);
    expect(writeSecrets(args({ keyId: "KEY2" })).newKey).toBe(false);
    expect(read()).toMatchObject({ GATEWAY_KEY: key, APNS_KEY_ID: "KEY2" });
    expect(mode()).toBe(0o600);
    expect(readdirSync(dir).filter((f) => f.endsWith(".tmp"))).toEqual([]);
  });

  it("refuses to make a GATEWAY_KEY implicitly", () => {
    expect(() => writeSecrets(args())).toThrow(SecretsError);
    expect(() => writeSecrets(args())).toThrow(/--new-gateway-key/);
    expect(() => writeSecrets(args())).toThrow(/every app bind again/);
    expect(existsSync(file())).toBe(false);
    // A file without a key is no better.
    writeFileSync(file(), JSON.stringify({ APNS_KEY_ID: "KEY1" }));
    expect(() => writeSecrets(args())).toThrow(/no GATEWAY_KEY/);
  });

  it("refuses to replace an existing GATEWAY_KEY", () => {
    writeSecrets(args({ newKey: true }));
    const before = readFileSync(file(), "utf8");
    expect(() => writeSecrets(args({ newKey: true }))).toThrow(/already has a GATEWAY_KEY/);
    expect(readFileSync(file(), "utf8")).toBe(before);
  });

  it("never prints the contents of a malformed file", () => {
    const secret = "SECRET-VALUE-1234567890";
    writeFileSync(file(), `{"GATEWAY_KEY": "${secret}", oops}`);
    let message = "";
    try {
      writeSecrets(args());
    } catch (e) {
      message = e.message;
    }
    expect(message).toBe(`${file()} is not valid JSON`);
    const run = spawnSync(process.execPath, [script, "sandbox", "--p8", p8, "--key-id", "K", "--team-id", "T"], {
      cwd: dir,
      encoding: "utf8",
    });
    expect(run.status).toBe(1);
    expect(run.stderr + run.stdout).not.toContain(secret);
    expect(run.stderr).toContain("is not valid JSON");
  });

  it("runs from the command line", () => {
    const out = execFileSync(
      process.execPath,
      [script, "sandbox", "--p8", p8, "--key-id", "K", "--team-id", "T", "--new-gateway-key"],
      { cwd: dir, encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] },
    );
    expect(out).toBe("");
    expect(read().APNS_KEY_ID).toBe("K");
    const bad = spawnSync(process.execPath, [script, "staging"], { cwd: dir, encoding: "utf8" });
    expect(bad.status).toBe(2);
    expect(bad.stderr.trim()).toBe(USAGE);
  });
});
