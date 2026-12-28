// scripts/secrets-file.mjs, run in Node.

import { execFileSync, spawnSync } from "node:child_process";
import { generateKeyPairSync } from "node:crypto";
import { chmodSync, mkdtempSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { beforeEach, describe, expect, it } from "vitest";
import { SecretsError, USAGE, publicKey, writeSecrets } from "../scripts/secrets-file.mjs";

const script = new URL("../scripts/secrets-file.mjs", import.meta.url).pathname;
let dir;
const file = () => join(dir, "secrets.sandbox.json");
const read = () => JSON.parse(readFileSync(file(), "utf8"));
const mode = () => statSync(file()).mode & 0o777;

beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), "denrei-secrets-"));
});

describe("secrets file", () => {
  it("makes both keys, and writes the file 0600", () => {
    const r = writeSecrets({ mode: "sandbox", dir });
    expect(r.newKeys).toEqual(["LIMIT_KEY", "NOTIFY_KEY"]);
    expect(r.missing).toEqual(["APNS_KEY", "APNS_KEY_ID", "APNS_TEAM_ID", "FCM_KEY", "NOTIFY_APPS"]);
    const s = read();
    // Every declared secret: `cf deploy` refuses a file without one.
    expect(s).toEqual({ ...s, APNS_KEY: "unset", APNS_KEY_ID: "unset", APNS_TEAM_ID: "unset", FCM_KEY: "unset", NOTIFY_APPS: "unset" });
    for (const key of [s.LIMIT_KEY, s.NOTIFY_KEY]) expect(key).toMatch(/^[A-Za-z0-9_-]{43}$/);
    expect(r.notifyPublic).toBe(publicKey(s.NOTIFY_KEY));
    expect(Buffer.from(r.notifyPublic, "base64url")).toHaveLength(65);
    expect(mode()).toBe(0o600);
  });

  it("keeps the keys of an existing file, and makes the file 0600 again", () => {
    writeSecrets({ mode: "sandbox", dir });
    const before = read();
    chmodSync(file(), 0o644);
    expect(writeSecrets({ mode: "sandbox", dir }).newKeys).toEqual([]);
    expect(read()).toEqual(before);
    expect(mode()).toBe(0o600);
    expect(readdirSync(dir).filter((f) => f.endsWith(".tmp"))).toEqual([]);
  });

  it("replaces a LIMIT_KEY the Worker wouldn't take", () => {
    for (const bad of ["c2hvcnQ", `${Buffer.alloc(32, 1).toString("base64")}`, "not base64url!"]) {
      writeFileSync(file(), JSON.stringify({ LIMIT_KEY: bad }));
      expect(writeSecrets({ mode: "sandbox", dir }).newKeys).toContain("LIMIT_KEY");
      expect(read().LIMIT_KEY).not.toBe(bad);
      expect(Buffer.from(read().LIMIT_KEY, "base64url").length).toBe(32);
    }
  });

  it("stops at a NOTIFY_KEY the Worker wouldn't take, and leaves the file as it is", () => {
    for (const bad of ["", 1, null, "c2hvcnQ", Buffer.alloc(32).toString("base64url"), `${"A".repeat(42)}F`]) {
      const text = JSON.stringify({ NOTIFY_KEY: bad });
      writeFileSync(file(), text);
      expect(() => writeSecrets({ mode: "sandbox", dir })).toThrow(/NOTIFY_KEY .* isn't one the Worker takes/);
      expect(readFileSync(file(), "utf8")).toBe(text);
    }
  });

  it("takes what APNs needs from the options, and keeps it", () => {
    const { privateKey } = generateKeyPairSync("ec", { namedCurve: "prime256v1" });
    const pem = privateKey.export({ type: "pkcs8", format: "pem" });
    const apnsKey = join(dir, "AuthKey_ABCDE12345.p8");
    writeFileSync(apnsKey, pem);
    expect(writeSecrets({ mode: "sandbox", dir, apnsKey, team: "TEAM123456", apps: "app.example" }).missing).toEqual(["FCM_KEY"]);
    const all = read();
    expect(all).toMatchObject({ APNS_KEY: pem, APNS_KEY_ID: "ABCDE12345", APNS_TEAM_ID: "TEAM123456", NOTIFY_APPS: "app.example" });
    expect(writeSecrets({ mode: "sandbox", dir }).missing).toEqual(["FCM_KEY"]);
    expect(read()).toEqual(all);
    // Another form of the key is written as the Worker takes it.
    writeFileSync(apnsKey, privateKey.export({ type: "sec1", format: "pem" }));
    writeSecrets({ mode: "sandbox", dir, apnsKey });
    expect(read()).toEqual(all);
    // Another name, no key, or a key of another curve.
    const other = join(dir, "key.p8");
    writeFileSync(other, pem);
    expect(() => writeSecrets({ mode: "sandbox", dir, apnsKey: other })).toThrow(/the file's name/);
    for (const text of ["secret", generateKeyPairSync("ec", { namedCurve: "secp384r1" }).privateKey.export({ type: "pkcs8", format: "pem" })]) {
      writeFileSync(apnsKey, text);
      expect(() => writeSecrets({ mode: "sandbox", dir, apnsKey })).toThrow("--apns-key: not a P-256 key that can be read");
    }
    expect(read()).toEqual(all);
  });

  it("takes a service account's key for FCM, and only what the Worker reads of it", () => {
    const pem = (type, options) => generateKeyPairSync(type, options).privateKey.export({ type: "pkcs8", format: "pem" });
    const account = { type: "service_account", project_id: "app-1", client_email: "a@app-1.example", private_key: pem("rsa", { modulusLength: 2048 }) };
    const fcmKey = join(dir, "account.json");
    writeFileSync(fcmKey, JSON.stringify(account));
    expect(writeSecrets({ mode: "sandbox", dir, fcmKey }).missing).not.toContain("FCM_KEY");
    const { type: _, ...kept } = account;
    expect(JSON.parse(read().FCM_KEY)).toEqual(kept);
    const all = read();
    writeSecrets({ mode: "sandbox", dir });
    expect(read()).toEqual(all);
    for (const bad of ["secret", "{}", JSON.stringify({ ...account, private_key: pem("ec", { namedCurve: "prime256v1" }) }), JSON.stringify({ ...account, project_id: "a/b" })]) {
      writeFileSync(fcmKey, bad);
      expect(() => writeSecrets({ mode: "sandbox", dir, fcmKey })).toThrow("--fcm-key: not a service account's key file that can be read");
    }
    expect(read()).toEqual(all);
  });

  it("refuses an unknown mode", () => {
    expect(() => writeSecrets({ mode: "staging", dir })).toThrow(SecretsError);
  });

  it("never prints the contents of a malformed file", () => {
    const secret = "SECRET-VALUE-1234567890";
    writeFileSync(file(), `{"LIMIT_KEY": "${secret}", oops}`);
    let message = "";
    try {
      writeSecrets({ mode: "sandbox", dir });
    } catch (e) {
      message = e.message;
    }
    expect(message).toBe(`${file()} is not valid JSON`);
    const run = spawnSync(process.execPath, [script, "sandbox"], { cwd: dir, encoding: "utf8" });
    expect(run.status).toBe(1);
    expect(run.stderr + run.stdout).not.toContain(secret);
    expect(run.stderr).toContain("is not valid JSON");
  });

  it("runs from the command line", () => {
    const out = execFileSync(process.execPath, [script, "sandbox"], {
      cwd: dir,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    });
    expect(out).toBe("");
    expect(typeof read().LIMIT_KEY).toBe("string");
    const { LIMIT_KEY, NOTIFY_KEY } = read();
    const again = spawnSync(process.execPath, [script, "sandbox", "--team", "TEAM123456"], { cwd: dir, encoding: "utf8" });
    expect(again.stderr).toContain(`the public notification key: ${publicKey(NOTIFY_KEY)}\n`);
    expect(again.stderr).toContain("notifications also need: APNS_KEY, APNS_KEY_ID, FCM_KEY, NOTIFY_APPS\n");
    for (const secret of [LIMIT_KEY, NOTIFY_KEY]) expect(again.stderr).not.toContain(secret);
    for (const args of [["staging"], [], ["sandbox", "--nope"], ["sandbox", "production"]]) {
      const bad = spawnSync(process.execPath, [script, ...args], { cwd: dir, encoding: "utf8" });
      expect(bad.status).toBe(2);
      expect(bad.stderr.trim()).toBe(USAGE);
    }
  });
});
