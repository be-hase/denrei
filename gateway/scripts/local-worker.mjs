// Runs the gateway Worker locally, in workerd through Miniflare, for the end-to-end scripts.
// Not for deployment.
//
//   node scripts/local-worker.mjs [--no-build]
//
// It builds the Worker as `cf build --mode development` does, and runs that bundle with the
// bindings cloudflare.config.ts declares for the mode (the rate limit and the HostRoom
// Durable Object, in memory) and a LIMIT_KEY made for the run. The Worker makes no outbound
// requests; any it tried would be refused.
//
// Once ready it prints one JSON line: {"url"}. It runs until stdin closes or it gets SIGTERM
// or SIGINT.

import { spawnSync } from "node:child_process";
import { randomBytes } from "node:crypto";
import { readFileSync, readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { Miniflare } from "miniflare";

const ROOT = join(dirname(fileURLToPath(import.meta.url)), "..");
const OUTPUT = join(ROOT, ".cloudflare", "output", "v1", "workers", "default");
const MODE = "development";
const DEADLINE = 120_000; // ms, for the build and for the Worker to come up

function fail(message) {
  process.stderr.write(`local-worker: ${message}\n`);
  process.exit(1);
}

const { values } = parseArgs({ options: { "no-build": { type: "boolean", default: false } } });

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

// The run's secret.
const secrets = { LIMIT_KEY: randomBytes(32).toString("base64url") };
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

/** Every outbound request: the Worker makes none. */
async function outbound(request) {
  return new Response(`local-worker: no outbound requests (${new URL(request.url).hostname})`, { status: 599 });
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
process.stdout.write(`${JSON.stringify({ url: url.origin })}\n`);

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
