// Runs the gateway Worker locally, in workerd through Miniflare, with APNs replaced by a
// sink of your own. For the end-to-end scripts (`--real-gateway`); not for deployment.
//
//   node scripts/local-worker.mjs --apns http://127.0.0.1:PORT
//
// It builds the Worker as `cf build --mode development` does, and runs that bundle with the
// bindings cloudflare.config.ts declares for the mode (the rate limits and the BindLimiter
// Durable Object, in memory). The secrets are made for the run: a P-256 APNs key, a Key ID,
// a Team ID and a GATEWAY_KEY. Every request the Worker makes to APNs goes to the sink
// instead, as `POST <sink>/apns` with the JSON {"url", "method", "headers", "body"}; the
// sink's answer (status and body) is APNs's answer. Any other outbound request is refused.
//
// Once ready it prints one JSON line: {"url", "apns_key", "key_id", "team_id",
// "gateway_key"}, with the APNs key's public point and the GATEWAY_KEY's Ed25519 public key
// as base64url. It runs until stdin closes or it gets SIGTERM or SIGINT.

import { spawnSync } from "node:child_process";
import { generateKeyPairSync } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { Miniflare } from "miniflare";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
const OUTPUT = join(ROOT, ".cloudflare", "output", "v1", "workers", "default");
const APNS_HOSTS = new Set(["api.sandbox.push.apple.com", "api.push.apple.com"]);
const MODE = "development";
const DEADLINE = 120_000; // ms, for the build and for the Worker to come up

function fail(message) {
  process.stderr.write(`local-worker: ${message}\n`);
  process.exit(1);
}

const { values } = parseArgs({
  options: {
    apns: { type: "string" },
    "no-build": { type: "boolean", default: false },
  },
});
if (values.apns === undefined) {
  process.stderr.write("usage: node scripts/local-worker.mjs --apns <sink url> [--no-build]\n");
  process.exit(2);
}
const sink = new URL("/apns", values.apns);

if (!values["no-build"]) {
  const cf = join(ROOT, "node_modules", ".bin", "cf");
  // The build replaces .cloudflare/output: don't run two of these at once.
  const r = spawnSync(cf, ["build", "--mode", MODE], { cwd: ROOT, encoding: "utf8", timeout: DEADLINE });
  if (r.status !== 0) fail(`${r.stdout ?? ""}${r.stderr ?? ""}cf build --mode ${MODE} failed`);
}

// The build output, read at once: what was built, for which mode, and every module.
const built = JSON.parse(readFileSync(join(ROOT, ".cloudflare", "output", "v1", "config.json"), "utf8"));
if (built.buildContext?.mode !== MODE) fail(`the build output is for the mode ${built.buildContext?.mode}, not ${MODE}`);
const config = JSON.parse(readFileSync(join(OUTPUT, "worker.config.json"), "utf8"));
const mainModule = config.manifest?.mainModule;
if (typeof mainModule !== "string") fail("the build output names no main module");
const modules = {};
for (const name of readdirSync(join(OUTPUT, "bundle"), { recursive: true })) {
  if (!/\.m?js$/.test(name)) continue;
  modules[name] = { type: "esm", contents: readFileSync(join(OUTPUT, "bundle", name), "utf8") };
}
if (!(mainModule in modules)) fail(`the bundle has no ${mainModule}`);

// The run's secrets.
const apns = generateKeyPairSync("ec", { namedCurve: "P-256" });
const gateway = generateKeyPairSync("ed25519");
const apnsPoint = apns.publicKey.export({ format: "jwk" });
const point = Buffer.concat([
  Buffer.from([4]),
  Buffer.from(apnsPoint.x, "base64url"),
  Buffer.from(apnsPoint.y, "base64url"),
]);
const secrets = {
  APNS_KEY_P8: apns.privateKey.export({ format: "pem", type: "pkcs8" }),
  APNS_KEY_ID: "E2EKEY0001",
  APNS_TEAM_ID: "E2ETEAM001",
  GATEWAY_KEY: gateway.privateKey.export({ format: "der", type: "pkcs8" }).toString("base64"),
};
const env = {};
for (const [name, binding] of Object.entries(config.env ?? {})) {
  if (binding.type === "secret") {
    if (!(name in secrets)) fail(`no value for the secret ${name}`);
    env[name] = { type: "text", value: secrets[name] };
  } else {
    env[name] = binding;
  }
}
for (const name of Object.keys(secrets)) {
  if (config.env?.[name]?.type !== "secret") fail(`the Worker's config doesn't declare the secret ${name}`);
}

/** APNs, as the sink answers it. */
async function outbound(request) {
  const url = new URL(request.url);
  if (!APNS_HOSTS.has(url.hostname)) {
    return new Response(`local-worker: no outbound requests but to APNs (${url.hostname})`, { status: 599 });
  }
  const headers = {};
  for (const [k, v] of request.headers) headers[k] = v;
  const res = await fetch(sink, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ url: request.url, method: request.method, headers, body: await request.text() }),
  });
  return new Response(await res.arrayBuffer(), {
    status: res.status,
    headers: { "content-type": res.headers.get("content-type") ?? "application/json" },
  });
}

const mf = new Miniflare({
  host: "127.0.0.1",
  port: 0,
  workers: [
    {
      config: {
        ...config,
        env,
        manifest: {
          mainModule,
          modulesRoot: join(OUTPUT, "bundle"),
          modules,
        },
      },
      dev: { rootPath: ROOT, outboundService: { type: "fetcher", handler: outbound } },
    },
  ],
});

let timer;
const url = await Promise.race([
  mf.ready,
  new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error("the Worker didn't come up in time")), DEADLINE);
  }),
]).catch(async (e) => {
  await mf.dispose().catch(() => {});
  fail(String(e?.message ?? e));
});
clearTimeout(timer);
process.stdout.write(
  `${JSON.stringify({
    url: url.origin,
    apns_key: point.toString("base64url"),
    key_id: secrets.APNS_KEY_ID,
    team_id: secrets.APNS_TEAM_ID,
    gateway_key: gateway.publicKey.export({ format: "jwk" }).x,
  })}\n`,
);

let stopping = false;
async function stop() {
  if (stopping) return;
  stopping = true;
  await mf.dispose();
  process.exit(0);
}
process.stdin.resume();
process.stdin.on("end", stop);
process.on("SIGTERM", stop);
process.on("SIGINT", stop);
