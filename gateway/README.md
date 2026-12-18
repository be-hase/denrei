# denrei push gateway

A Cloudflare Worker that forwards APNs pushes for denrei: the signaling of the internet path and the notifications. It never carries channel content, stores no messages, has no accounts, and keeps no state beyond rate-limit counters. The design is in [docs/spec/04-transport.md](../docs/spec/04-transport.md#push-gateway) and [ADR-0011](../docs/adr/0011-official-builds-and-push-gateway.md). The spec is authoritative; this file describes the implementation and how to run it.

The official builds use the project's gateway. A self-built app has its own bundle IDs and APNs key, so it needs its own deployment of this Worker ([09-setup-and-operations](../docs/spec/09-setup-and-operations.md#building-it-yourself)).

## Endpoints

| Endpoint | Does |
| --- | --- |
| `POST /v1/bind` | `{"token", "app", "owner"}`, optionally with `renew`. Pushes a challenge to the token as a quiet background push with `apns-expiration: 0` and answers `202 {"ok": true}`. Only `ios` and `mac` tokens can receive a challenge |
| `POST /v1/bind/confirm` | `{"token", "app", "owner", "t", "c", "sig"}`. Checks the challenge and the owner's signature and answers `200 {"binding": {...}}`, signed with `GATEWAY_KEY` and valid for 400 days |
| `POST /v1/bind/child` | `{"token", "app", "parent", "t", "sig"}`. A binding for a Live Activity token (`ios-liveactivity`, `ios-start`), which can't receive a challenge: `parent` is the app's own `ios` binding, and `sig` its owner's signature. Answers `200 {"binding": {...}}` for the same owner, expiring no later than the parent. Nothing is sent to the token |
| `POST /v1/push` | `{"address", "request"}`. Checks the binding, the address and the request, builds the APNs request for the kind and sends it |
| `GET /v1/healthz` | Answers `ok` (also to `HEAD`) |

The request bodies and the signed objects are defined in [04-transport](../docs/spec/04-transport.md#bindings) ([requests](../docs/spec/04-transport.md#requests), [canonical forms](../docs/spec/04-transport.md#canonical-forms)).

| Status | When |
| --- | --- |
| `200`, `202` | Done, with the bodies above |
| `400` | Malformed: not JSON, a field missing or of the wrong type, a `collapse` that isn't 1 to 64 printable ASCII bytes |
| `403` | A signature, an expiry or a combination doesn't check out, or a renewal was already used |
| `404`, `405` | Another path, or another method than `POST` (`GET` or `HEAD` for `/v1/healthz`) |
| `410 {"error": "Unregistered"}` | APNs reports the token as gone: a `410`, or a `400` with `BadDeviceToken` |
| `413` | A request body over 8 KiB, or an APNs payload over 4096 bytes |
| `429` | A rate limit ([below](#rate-limits)), with `Retry-After` in seconds |
| `500` | `misconfigured` (a secret or variable missing, or `APNS_ENVIRONMENT` neither `sandbox` nor `production`), or `internal` |
| `502` | APNs failed otherwise. For `/v1/push` and renewals the body also has APNs's `reason`; for an unauthenticated bind it doesn't (below) |

Error bodies are `{"error": "<reason>"}`.

An unauthenticated `/v1/bind` answers `202` whatever APNs says about the token (`410 Unregistered`, `400 BadDeviceToken` or `DeviceTokenNotForTopic`, `429 TooManyRequests`), so it can't be used to learn whether a token is valid; the reason goes to the logs. Any other answer is about the gateway, not the token, and gives `502`: no answer, a `5xx`, a `403` refusing the gateway's authentication, or a `429` `TooManyProviderTokenUpdates`. A renewal, which only the binding's owner can send, gets APNs's real answer.

### Bind challenges

A challenge goes out with `apns-expiration: 0`: APNs delivers it now or never, and doesn't store it. APNs keeps only one notification per app for a device that is offline, so a stored challenge could otherwise displace a real notification waiting there. A device that misses the challenge gets none; the app retries binding with backoff.

### Checks

Every `POST` to the four endpoints above first counts against its client IP's limit ([below](#rate-limits)); a request over it gets `429` before its body is read or any signature checked. Then `/v1/push` checks, in this order: the binding's signature and that it is valid for this deployment (environment, topic, not expired); the address's signature against the binding's owner, and its expiry; the request's signature against the address's `sender`; the request's `address_sig`; the request's expiry (after the gateway's current time, and at most 600 s ahead, with the clock tolerance below); and that the binding's `app`, the address's `purpose` and the request's `kind` fit together:

| Binding `app` | Kinds |
| --- | --- |
| `mac` | `sealed` |
| `ios` | `sealed`, `alert`, `background` |
| `ios-start` | `liveactivity` with the event `start` |
| `ios-liveactivity` | `liveactivity` with the events `update` and `end` |

A pairing address (`purpose: "pair"`) allows only `sealed`. Then the payload's size is checked, and the push counts against the token's rate limit.

Times that should have just passed (a challenge's `t`, a renewal's or a child binding request's `t`) and a request's `expires` tolerate 60 s of clock difference between the gateway and the apps. The APNs expiration is the request's `expires`, but at most 600 s ahead and no later than the address's or the binding's expiry.

### Replays

- **Renewals.** The gateway remembers each renewal it has counted (by the message the owner signed, so either form of the signature is the same renewal) until a little after its `t` is no longer fresh, and refuses it again with `403` without counting it. The counter checks the freshness of `t` again by its own clock, so a renewal can't be counted once more after its record is gone. A captured renewal can't use up the owner's renewals.
- **Child bindings.** The same request gives the same binding, so sending it again gains nothing; it counts against the parent token's budget.
- **Pushes.** A captured push request can be sent again until it expires. Capturing one takes access to the TLS connection between the sender and the gateway. The gateway keeps no state per push for this: receivers drop repeats by the id inside the sealed message, and the token's rate limit bounds the rest.

### APNs requests

The APNs request of each kind (push type, priority, fixed texts) is specified in [04-transport](../docs/spec/04-transport.md#requests). The payload builders are pure functions in [src/payloads.ts](src/payloads.ts); [test/payloads.test.ts](test/payloads.test.ts) fixes the exact payload of each kind. `sealed` and `alert` carry `"denrei": {"v": 1, "f": from, "s": payload}`, and their visible texts are fixed by the gateway: the title "denrei", and "A device is connecting" (urgent `sealed` to the Mac app), "Your Mac answered" (urgent `sealed` to the iOS app) or "New activity" (`alert`). A bind challenge is a `background` push, priority 5, with `"denrei": {"v": 1, "bind": {"c", "t"}}`. The request's `id` becomes the `apns-id` (as a UUID) and its `collapse` the `apns-collapse-id`.

For `liveactivity`, the request's `payload` is an object whose fields the gateway copies into `aps`:

| Request field | APNs field | Notes |
| --- | --- | --- |
| `event` | `event` | `start`, `update` or `end` |
| `timestamp` | `timestamp` | Unix time; required |
| `content-state` | `content-state` | An object; required |
| `attributes-type`, `attributes` | the same | Required for `start`, refused otherwise |
| `alert` | `alert` | `{"title", "body"}`. Required for `start`, optional for `update` |
| `stale` | `stale-date` | Optional, not for `end` |
| `relevance` | `relevance-score` | Optional integer from 0 to 100, not for `end` |
| `dismiss` | `dismissal-date` | Optional, `end` only |
| `input-push-token` | `input-push-token: 1` | Optional `true`, `start` only |
| `priority` | `apns-priority` | 5 (default) or 10 |

The topic is `<TOPIC_IOS>.push-type.liveactivity`.

### Authentication with APNs

The gateway signs a provider token (an ES256 JWT with the Key ID and the Team ID) with `APNS_KEY_P8`, and reuses it for 50 minutes: APNs refuses tokens older than an hour and refreshes that come too often. Requests that need a new token at the same time share one refresh. A token APNs reports as expired or invalid is dropped, if it is still the cached one, and made again on the next request. Requests go to `api.sandbox.push.apple.com` or `api.push.apple.com`, by `APNS_ENVIRONMENT`.

### Rate limits

| What | Limit | Where |
| --- | --- | --- |
| Every `POST` to an endpoint, first | 600 per minute per client IP (`CF-Connecting-IP`; for IPv6, its /64) | The rate-limit binding `CLIENT_IP_LIMITER`, before the body is read or any signature checked. It counts per Cloudflare location. `Retry-After` is 60 |
| Pushes | 30 per minute per token | The Workers rate-limit binding `PUSH_LIMITER`. It counts per Cloudflare location, so the limit is approximate. `Retry-After` is 60 |
| Unauthenticated binds, first | 5 per minute per client IP (`CF-Connecting-IP`; for IPv6, its /64) | The rate-limit binding `BIND_IP_LIMITER`, before any Durable Object is reached |
| Unauthenticated challenges | 20 per client IP and 3 per token per hour | The Durable Object `BindLimiter`, in one call from the Worker: the IP's object counts its budget and, if it has some left, asks the token's |
| Renewals signed by the binding's owner | 6 per token per hour, separate from the above | The Durable Object `BindLimiter` |
| Child bindings | 60 per parent token per hour | The Durable Object `BindLimiter`, on the parent token's object |

The Durable Object limits are sliding windows; their `Retry-After` is the time until the oldest hit in the window passes.

- **Names.** The counters are named by an HMAC of the environment, topic and token, or of the client address, under a key derived from `GATEWAY_KEY`, so they hold no tokens or addresses.
- **Storage.** An object:
  - stores only the times of its recent hits (and, for renewals, a short hash of each one);
  - writes nothing when its own bucket refuses a hit (an unauthenticated bind is counted on the IP's object before the token's, so one the token's refuses has still used IP budget);
  - schedules a cleanup alarm only when none is pending;
  - deletes everything once its window has passed.
- **When a request counts.** A request counts against the Durable Object limits only after its checks pass.

**The client IP limit.** A request to `/v1/push` can cost the Worker an Ed25519 verification and two P-256 ones before it is refused, and one to `/v1/bind/child` or a renewal an Ed25519 and a P-256 one, so the first thing the Worker does with a `POST` to one of them (after loading its configuration) is count it against its client address, named by the same HMAC as the bind counters.

- **What counts.** Every request counts, also those a later check or limit refuses.
- **Headroom.** 600 a minute leaves wide headroom for one household. Behind one address there is typically a Mac and a few phones, and ordinary use stays far below 100 a minute:
  - two pushes per internet connection plus resends;
  - at most 4 offers a minute per device;
  - alerts coalesced to at most one per session every 10 s;
  - Live Activity updates at most every 15 s per activity besides its state changes.
- **Per-token cap.** The Mac's pushes to each token also stop at 30 a minute (`PUSH_LIMITER`), after which the daemon holds them until `Retry-After`. A Mac sending to 4 phones with 4 tokens each (the app, push-to-start and two Live Activities) stays under 600 even with every token at that limit.
- **Precision.** The binding counts per Cloudflare location, so the limit is approximate. One client address is held to about 600 requests a minute in each Cloudflare location (a burst can use the minute's budget at once), so it can no longer make the Worker verify signatures at will.
- **Shared addresses.** A phone on a carrier network that shares one IPv4 address among many subscribers (CGNAT) shares this budget with every denrei user behind it. With IPv6, which those networks usually also give, each phone has its own /64.

**What remains.** These limits stop one client, or one /64. Traffic spread over many addresses still reaches the signature checks, up to about 600 requests a minute from each, and the bind counters: each fresh, well-formed token costs a Durable Object write and an APNs request, and pushes a silent challenge to that token. That costs the deployment's quota and the challenged apps nothing visible. If it happens, Cloudflare's WAF rate-limiting rules in front of the `POST` endpoints are the next step.

### Logs

One JSON line per request to a `POST` endpoint (health checks and unknown paths or methods aren't logged), with the path, the status, the reason of a refusal, whether a bind is a renewal, for pushes the request `id` and `kind`, and, when APNs refused, its status and reason. Never tokens, keys or payloads. Whether Cloudflare keeps these lines depends on the mode ([below](#modes)).

## Configuration

| Name | Kind | Value |
| --- | --- | --- |
| `APNS_KEY_P8` | Secret | The APNs authentication key, the `.p8` file as it is |
| `APNS_KEY_ID` | Secret | Its Key ID |
| `APNS_TEAM_ID` | Secret | Your Team ID |
| `GATEWAY_KEY` | Secret | An Ed25519 private key in PKCS#8, base64 DER (or PEM), that signs bindings. `npm run --silent gen-key` makes one |
| `TOPIC_IOS` | Variable | The iOS app's bundle ID |
| `TOPIC_MAC` | Variable | The Mac app's bundle ID |
| `APNS_ENVIRONMENT` | Variable | `sandbox` or `production` |
| `PUSH_LIMITER` | Binding | Rate limit, 30 per 60 s |
| `BIND_IP_LIMITER` | Binding | Rate limit, 5 per 60 s |
| `CLIENT_IP_LIMITER` | Binding | Rate limit, 600 per 60 s |
| `BindLimiter` | Export | Durable Object with SQLite storage (so it works on the free plan), reached through `ctx.exports` |

All of them are declared in [cloudflare.config.ts](cloudflare.config.ts), the configuration of the `cf` CLI. [src/config.ts](src/config.ts) has the `Env` the Worker reads, and the type check fails if it differs from what the config declares ([test/config-types.ts](test/config-types.ts)). A missing secret or variable makes every request but `/v1/healthz` fail with `500 misconfigured`, and the log names what is missing.

### Modes

One deployment serves one APNs environment, so each mode of the config is a Worker of its own. The values of each mode are in [modes.ts](modes.ts):

| Mode | Worker | APNs | Used for |
| --- | --- | --- | --- |
| `sandbox` | `denrei-gateway-sandbox` | sandbox | Development builds (Debug) |
| `production` | `denrei-gateway-production` | production | Release builds |
| `test` | `denrei-gateway-dev`, local | sandbox | `npm test` |
| `development` | `denrei-gateway-dev`, local | sandbox | `npm run dev` (`cf dev`) and [scripts/local-worker.mjs](scripts/local-worker.mjs) |

For each mode, modes.ts holds:

- `topicIos` and `topicMac`, the bundle IDs of the iOS app and the Mac app, which are the APNs topics. For `sandbox` and `production` they are the official apps' (`io.github.be-hase.denrei` and `io.github.be-hase.denrei.mac`); a self-built app puts its own there. The local modes use `com.example.denrei` and send nothing to APNs.
- `pushNamespace`, `bindNamespace` and `clientNamespace`, the IDs of the three rate limiters: any integers unique among your account's rate limiters.
- `logs`: whether Workers Logs keep the Worker's logs. On for `sandbox`; off for `production`, which keeps no request logs ([09-setup-and-operations](../docs/spec/09-setup-and-operations.md#privacy)).

The config refuses any other mode, so a misspelled one fails instead of picking a Worker. Always pass `--mode`, to every `cf` command here, `cf auth login` included: the CLI loads the config, which needs a mode. `cf build` and `cf deploy` without one would use Vite's default mode, `production`, which the config can't tell from an explicit one. The package scripts always pass it.

Each mode needs its own secrets.

> **`GATEWAY_KEY` is long-lived.** Every binding the gateway has issued is signed with it. Changing it makes all of them invalid, and every app has to bind again. Make it once per deployment, keep its secrets file, and back that file up somewhere safe. Cloudflare doesn't give secrets back, so the file is the only copy.

## Deploy

Requires a Cloudflare account and Node.js 22.23 or a later 22.x, 24.22 or a later 24.x, or 26.12 or a later 26.x (the `cf` CLI's requirement; `mise install` at the repository root provides Node.js 26). Everything runs through the project's own `cf`, from `npm ci`.

```sh
cd gateway
npm ci
npm test
npx cf auth login --mode sandbox   # every cf command here needs a mode
# Your bundle IDs, if not the official apps', are topicIos and topicMac in modes.ts.
# The secrets, as a file that git ignores. --new-gateway-key makes the GATEWAY_KEY, for a new gateway only.
npm run secrets -- sandbox --p8 ~/secure/AuthKey_ABCDE12345.p8 --key-id ABCDE12345 --team-id ABCDE12345 --new-gateway-key
# Back up secrets.sandbox.json now.
npx cf deploy --mode sandbox --secrets-file secrets.sandbox.json
curl https://denrei-gateway-sandbox.<your-subdomain>.workers.dev/v1/healthz   # ok
```

A Worker on a `workers.dev` subdomain that is new can take a few minutes before its TLS certificate works: until then, `curl` and the apps fail with a TLS error. Wait, and try again.

`npm run secrets -- <sandbox|production> --p8 <file> --key-id <id> --team-id <id> [--new-gateway-key]` writes `secrets.<mode>.json` (JSON with `APNS_KEY_P8`, `APNS_KEY_ID`, `APNS_TEAM_ID` and `GATEWAY_KEY`) with mode `0600`, through a temporary file renamed over the old one. It never prints the file's contents. For `GATEWAY_KEY`:

- To change the APNs values later, run it again without `--new-gateway-key`: it keeps the file's `GATEWAY_KEY`.
- It never makes a key on its own. Without a secrets file, or with one that has no `GATEWAY_KEY`, it stops unless you pass `--new-gateway-key`, because a new key would make every app bind again.
- With `--new-gateway-key`, it refuses to replace a key that is already in the file.
- If you've lost the file of a running gateway, restore it from your backup; there's no way to read the key back from Cloudflare.

For release builds, repeat with `production` for `sandbox`. Pass `--secrets-file` on the first deploy and whenever the secrets change; later deploys keep them (`npm run deploy:sandbox`, `npm run deploy:production`). Then put the gateway's URL in your builds' `Local.xcconfig` files (`DENREI_GATEWAY_URL_SANDBOX` and `DENREI_GATEWAY_URL_PRODUCTION`; see [mac/README.md](../mac/README.md#signing-for-push) and [09-setup-and-operations](../docs/spec/09-setup-and-operations.md#building-it-yourself)).

`npx cf observability tail --worker denrei-gateway-sandbox --mode sandbox` follows the sandbox gateway's logs. The production gateway has no Workers Logs: use the dashboard's live view, which keeps nothing.

`npm run --silent gen-key` prints a new `GATEWAY_KEY` on its own, for a secrets file you write yourself (JSON or `.env` format, with only these four keys).

## Develop

```sh
npm test                      # vitest: test/ inside the Workers runtime with a fake APNs, test-node/ for the scripts
npm run typecheck             # tsc --noEmit, including cloudflare.config.ts
npx cf build --mode sandbox   # the build output is in .cloudflare/
npm run dev                   # cf dev --mode development; the secrets go in .env.development (ignored by git)
```

APNs accepts only HTTP/2. A deployed Worker's `fetch` reaches it over HTTP/2, but the local runtime behind `cf dev` has no HTTP/2 client, so pushes from `npm run dev` fail at APNs. Check real delivery against a deployed sandbox gateway.

[scripts/local-worker.mjs](scripts/local-worker.mjs) runs the Worker locally with APNs replaced, for the end-to-end scripts: it builds it as `cf build --mode development` does and runs the bundle in workerd through Miniflare (a dev dependency, pinned to the version the Cloudflare packages use), with secrets made for the run and every request to APNs sent to a URL you give it. `python3 scripts/push-e2e.py … --real-gateway` and `python3 scripts/liveactivity-e2e.py … --real-gateway` (from the repository root) use it in place of their fake gateway, and check the APNs requests the Worker makes.

The tests check the gateway against the protocol's vectors ([protocol/vectors/denrei-1.json](../protocol/vectors/denrei-1.json), the `push` section): they derive `K_bind` and recompute the challenge from the gateway seed, reproduce the binding's Ed25519 signature byte for byte, verify the P-256 signatures in both forms of `s`, issue the vectors' binding from `/v1/bind/confirm`, and accept the vectors' push.
