# Denrei gateway

A Cloudflare Worker that relays for Denrei. Each Mac's daemon keeps a WebSocket open to it, and devices send sealed requests to the Mac under grants the Mac signed: the internet path's offers, pairing offers, and unpairing (the daemon also takes sealed commands this way). It never carries channel content, stores nothing, has no accounts, and keeps no state beyond what it holds in memory for a minute or so. The design is in [docs/spec/04-transport.md](../docs/spec/04-transport.md#relay) and [ADR-0011](../docs/adr/0011-official-builds-and-push-gateway.md). The spec is authoritative; this file describes the implementation and how to run it.

The official builds use the project's gateway. A self-built app can use its own deployment of this Worker ([08-setup-and-operations](../docs/spec/08-setup-and-operations.md#building-it-yourself)).

## Endpoints

| Endpoint | Does |
| --- | --- |
| `GET /v1/host?key=<host key>` | The daemon's WebSocket, to the host's Durable Object (`HostRoom`, one per host key). The object sends a challenge, and the daemon proves the key by signing it |
| `POST /v1/relay` | `{"grant", "request"}`. Checks the grant and the request, forwards the sealed message to the host's connection, and answers with the host's reply |
| `GET /v1/healthz` | Answers `ok` (also to `HEAD`) |

The signed objects are defined in [04-transport](../docs/spec/04-transport.md#relay); [protocol/vectors/denrei-1.json](../protocol/vectors/denrei-1.json) has an example of each (the `relay` section).

- **A grant** is the body `{v, host, sender, purpose, expires}` with the host's P-256 signature, under the context `denrei-relay-grant/1`. `sender` is the key allowed to send, and `purpose` is `peer` (a paired device) or `pair` (the pairing relay key of a pairing link).
- **A request** is the body `{v, id, t, grant, message}` with the sender's signature, under `denrei-relay-request/1`. `id` is 16 random bytes, `t` the sender's clock, `grant` the `sig` of the grant it uses, and `message` the sealed message, at most 6 KiB of base64url text.
- **The host's proof** is a signature with the host key over `denrei-relay-host/1`, the gateway's host name and the challenge's 32 bytes.

### The host connection

[src/room.ts](src/room.ts) holds it.

- **Proving the key.** A connection must answer the challenge within 10 s. A connection still unproved after that is closed (`4003`) when it next sends or a request reaches the object. At most 4 unproved connections wait at once; a newer one closes the oldest.
- **One per host.** The newest proved connection is the host's. It replaces any other, which is closed with `4001`, and the requests waiting on that one end without a reply.
- **Liveness.** The daemon pings every 30 s, and the runtime answers `pong` without waking the object. A host whose last ping (or, before the first, its proof) is more than 75 s old counts as offline.
- **Hibernation.** The socket survives the object's hibernation with its attachment (the claimed key, the challenge, its state). Everything else (the requests waiting, the ids seen, the senders' budgets) lives in memory, and the object writes nothing to storage.

### Answers

| Status | When |
| --- | --- |
| `200 {"reply": <sealed or null>}` | The host replied, with a sealed message or with nothing |
| `400` | Malformed: not JSON, a field missing or of the wrong type, a key that isn't a P-256 point, a message over 6 KiB |
| `403` | A signature doesn't check out, the grant has expired, the request names another grant, or its `t` is more than 60 s from the gateway's clock |
| `404`, `405` | Another path, or another method |
| `409 {"error": "replayed"}` | The request's `id` was seen already |
| `413` | A request body over 12 KiB |
| `429` | A rate limit ([below](#rate-limits)), with `Retry-After` in seconds. The host's object also puts `retry_after` in the body (`{"error": "rate limited", "retry_after": s}`) |
| `500` | `misconfigured` (`LIMIT_KEY` missing or shorter than 32 bytes), or `internal` |
| `503 {"error": "offline"}` | The host has no live connection. Nothing was forwarded |
| `504 {"error": "no reply"}` | The host didn't reply within 10 s, or its connection closed after the request was forwarded: the request may have reached it |

Other error bodies are `{"error": "<reason>"}`.

### Checks

Every `POST /v1/relay` first counts against its client IP's limit; a request over it gets `429` before its body is read or any signature checked. Then the Worker checks, in this order: the body's size and form; the grant's signature against its `host` and its expiry; the request's signature against the grant's `sender`; that the request names this grant; and the request's freshness. These need no state. The host's object then checks what does: whether the id was seen, the waiting places and the sender's budget, and whether the host is connected.

### Replays

The host's object remembers each request id it took for a little longer than the freshness window (2 × 60 s + 10 s), at most 2048 at once, and answers a repeat with `409`. A request older than the window is refused by the Worker. The ids live in memory, so an object evicted meanwhile forgets them, and a captured request still fresh could then be forwarded again; the daemon drops repeats itself, a signaling message by the id inside it and a command by its `command_id`.

### Rate limits

| What | Limit | Where |
| --- | --- | --- |
| Every `POST /v1/relay` | 600 per minute per client IP (`CF-Connecting-IP`; for IPv6, its /64) | The rate-limit binding `CLIENT_IP_LIMITER`, before the body is read or any signature checked. It counts per Cloudflare location, so the limit is approximate. `Retry-After` is 60 |
| Requests of one sender | 30 per minute | The host's object, in memory. `Retry-After` is 60 |
| Requests of one sender waiting for a reply | 4 at once | The host's object. `Retry-After` is 1 |
| Requests waiting for a reply | 16 at once per host, and 2048 ids remembered | The host's object. `Retry-After` is 5 |

- **Names.** The client IP's counter is named by an HMAC of the address (or its /64) under `LIMIT_KEY`, so it holds no addresses. A sender's budget is under its public key, in the host's object only.
- **Headroom.** Behind one address there is typically a Mac and a few phones, and ordinary use stays far below 100 a minute: an internet connection is one request and its reply, and retries back off.
- **Shared addresses.** A phone on a carrier network that shares one IPv4 address among many subscribers (CGNAT) shares the client IP budget with every Denrei user behind it. With IPv6, which those networks usually also give, each phone has its own /64.
- **What remains.** These limits stop one client, or one /64. Traffic spread over many addresses still reaches the signature checks, up to about 600 requests a minute from each, but never a host without a grant it signed. If it happens, Cloudflare's WAF rate-limiting rules in front of `/v1/relay` are the next step.

### Logs

One JSON line per `POST /v1/relay` and per request to `/v1/host` (health checks, other paths and other methods on `/v1/relay` aren't logged), with the path and the status, and the reason when the Worker itself refuses a request; the host object's answers (`409`, `429`, `503`, `504`) log only their status. Never keys, grants, addresses or messages. Whether Cloudflare keeps these lines depends on the mode ([below](#modes)).

## Configuration

| Name | Kind | Value |
| --- | --- | --- |
| `LIMIT_KEY` | Secret | At least 32 random bytes, base64url: the HMAC key that names the client IPs' counters |
| `CLIENT_IP_LIMITER` | Binding | Rate limit, 600 per 60 s |
| `HostRoom` | Export | Durable Object with SQLite storage (so it works on the free plan), reached through `ctx.exports`. It stores nothing |
| `BindLimiter` | Export | Declared with `state: "deleted"`, so a deployment that has the class drops its namespace and data |

All of them are declared in [cloudflare.config.ts](cloudflare.config.ts), the configuration of the `cf` CLI. [src/config.ts](src/config.ts) has the `Env` the Worker reads, and the type check fails if it differs from what the config declares ([test/config-types.ts](test/config-types.ts)). Without a valid `LIMIT_KEY`, every `POST /v1/relay` fails with `500 misconfigured`, and the log says why.

**`LIMIT_KEY` needs no backup.** It only names counters that last a minute, so replacing it costs nothing: the counters start again under new names. A lost secrets file is made again with `npm run secrets -- <sandbox|production>`.

### Modes

Each mode of the config is a Worker of its own. The values of each mode are in [modes.ts](modes.ts):

| Mode | Worker | Logs | Used for |
| --- | --- | --- | --- |
| `sandbox` | `denrei-gateway-sandbox` | Workers Logs | Development builds (Debug) |
| `production` | `denrei-gateway` | none | Release builds |
| `test` | `denrei-gateway-dev`, local | none | `npm test` |
| `development` | `denrei-gateway-dev`, local | none | `npm run dev` (`cf dev`) and [scripts/local-worker.mjs](scripts/local-worker.mjs) |

For each mode, modes.ts holds:

- `clientNamespace`, the ID of the rate limiter: any integer unique among your account's rate limiters.
- `logs`: whether Workers Logs keep the Worker's logs. On for `sandbox`; off for `production`, which keeps no request logs ([08-setup-and-operations](../docs/spec/08-setup-and-operations.md#privacy)). The config sets Workers Logs, traces and Logpush on every deploy, so the dashboard can't leave them otherwise.

The config refuses any other mode, so a misspelled one fails instead of picking a Worker. Always pass `--mode`, to every `cf` command here, `cf auth login` included: the CLI loads the config, which needs a mode. `cf build` and `cf deploy` without one would use Vite's default mode, `production`, which the config can't tell from an explicit one. The package scripts always pass it.

## Deploy

Requires a Cloudflare account and Node.js 22.23 or a later 22.x, 24.22 or a later 24.x, or 26.12 or a later 26.x (the `cf` CLI's requirement; `mise install` at the repository root provides Node.js 26). Everything runs through the project's own `cf`, from `npm ci`.

```sh
cd gateway
npm ci
npm test
npx cf auth login --mode sandbox   # every cf command here needs a mode
npm run secrets -- sandbox         # secrets.sandbox.json, with a new LIMIT_KEY
npx cf deploy --mode sandbox --secrets-file secrets.sandbox.json
curl https://denrei-gateway-sandbox.<your-subdomain>.workers.dev/v1/healthz   # ok
```

A Worker on a `workers.dev` subdomain that is new can take a few minutes before its TLS certificate works: until then, `curl` and the apps fail with a TLS error. Wait, and try again.

`npm run secrets -- <sandbox|production>` writes `secrets.<mode>.json` (JSON with `LIMIT_KEY`) with mode `0600`, through a temporary file renamed over the old one. It keeps the key of an existing file, makes one otherwise or in place of one the Worker wouldn't take, and never prints the file's contents. The file is ignored by git.

For release builds, repeat with `production` for `sandbox`. Pass `--secrets-file` on the first deploy and whenever the secret changes; later deploys keep it (`npm run deploy:sandbox`, `npm run deploy:production`). Then put the gateway's URL in your builds' `Local.xcconfig` files (`DENREI_GATEWAY_URL_DEVELOPMENT` and `DENREI_GATEWAY_URL_PRODUCTION`; see [08-setup-and-operations](../docs/spec/08-setup-and-operations.md#local-settings)).

`npx cf observability tail --worker denrei-gateway-sandbox --mode sandbox` follows the sandbox gateway's logs. The production gateway has no Workers Logs: use the dashboard's live view, which keeps nothing.

## Develop

```sh
npm test                      # vitest: test/ inside the Workers runtime, test-node/ for the scripts
npm run typecheck             # tsc --noEmit, including cloudflare.config.ts
npx cf build --mode sandbox   # the build output is in .cloudflare/
npm run dev                   # cf dev --mode development; LIMIT_KEY goes in .env.development (ignored by git)
```

[scripts/local-worker.mjs](scripts/local-worker.mjs) runs the Worker locally for the end-to-end scripts: it builds it as `cf build --mode development` does (`--no-build` skips that) and runs the bundle in workerd through Miniflare (a dev dependency, pinned to the version the Cloudflare packages use), with the bindings the config declares, in memory, and a `LIMIT_KEY` made for the run. Once ready it prints one JSON line, `{"url"}`, and runs until its standard input closes or it gets `SIGTERM` or `SIGINT`. [scripts/real_gateway.py](../scripts/real_gateway.py) starts it for `scripts/internet-e2e.py`.

The tests check the gateway against the protocol's vectors (the `relay` section): they verify the grants' and the request's P-256 signatures, accept the vectors' request while it is fresh and refuse it once its grant has expired, and recompute the host's proof of its key.
