// scripts/secrets-file.mjs, run in Node.

import { execFileSync, spawnSync } from "node:child_process";
import { chmodSync, mkdtempSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { beforeEach, describe, expect, it } from "vitest";
import { SecretsError, USAGE, writeSecrets } from "../scripts/secrets-file.mjs";

const script = new URL("../scripts/secrets-file.mjs", import.meta.url).pathname;
let dir;
const file = () => join(dir, "secrets.sandbox.json");
const read = () => JSON.parse(readFileSync(file(), "utf8"));
const mode = () => statSync(file()).mode & 0o777;

beforeEach(() => {
  dir = mkdtempSync(join(tmpdir(), "denrei-secrets-"));
});

describe("secrets file", () => {
  it("makes a LIMIT_KEY of 32 random bytes, and writes the file 0600", () => {
    expect(writeSecrets({ mode: "sandbox", dir }).newKey).toBe(true);
    const s = read();
    expect(Object.keys(s)).toEqual(["LIMIT_KEY"]);
    expect(Buffer.from(s.LIMIT_KEY, "base64url").length).toBe(32);
    expect(s.LIMIT_KEY).toMatch(/^[A-Za-z0-9_-]{43}$/);
    expect(mode()).toBe(0o600);
  });

  it("keeps the LIMIT_KEY of an existing file, and makes the file 0600 again", () => {
    writeSecrets({ mode: "sandbox", dir });
    const key = read().LIMIT_KEY;
    chmodSync(file(), 0o644);
    expect(writeSecrets({ mode: "sandbox", dir }).newKey).toBe(false);
    expect(read()).toEqual({ LIMIT_KEY: key });
    expect(mode()).toBe(0o600);
    expect(readdirSync(dir).filter((f) => f.endsWith(".tmp"))).toEqual([]);
  });

  it("replaces a LIMIT_KEY the Worker wouldn't take", () => {
    for (const bad of ["c2hvcnQ", `${Buffer.alloc(32, 1).toString("base64")}`, "not base64url!"]) {
      writeFileSync(file(), JSON.stringify({ LIMIT_KEY: bad }));
      expect(writeSecrets({ mode: "sandbox", dir }).newKey).toBe(true);
      expect(read().LIMIT_KEY).not.toBe(bad);
      expect(Buffer.from(read().LIMIT_KEY, "base64url").length).toBe(32);
    }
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
    const bad = spawnSync(process.execPath, [script, "staging"], { cwd: dir, encoding: "utf8" });
    expect(bad.status).toBe(2);
    expect(bad.stderr.trim()).toBe(USAGE);
  });
});
