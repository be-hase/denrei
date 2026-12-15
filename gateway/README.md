# rca push gateway

A Cloudflare Worker that forwards APNs pushes for rca: the signaling of the internet path and the notifications. It never carries channel content, stores no messages, has no accounts, and keeps no state beyond rate-limit counters. The design is in [docs/spec/04-transport.md](../docs/spec/04-transport.md#push-gateway) and [ADR-0011](../docs/adr/0011-official-builds-and-push-gateway.md). The spec is authoritative; this file describes the implementation and how to run it.

The official builds use the project's gateway. A self-built app has its own bundle IDs and APNs key, so it needs its own deployment of this Worker ([09-setup-and-operations](../docs/spec/09-setup-and-operations.md#building-it-yourself)).

## Endpoints

| Endpoint | Does |
| --- | --- |
| `POST /v1/bind` | `{"token", "app", "owner"}`, optionally with `renew`. Pushes a challenge to the token as a quiet background push and answers `202 {"ok": true}`. Only `ios` and `mac` tokens can receive a challenge |
| `POST /v1/bind/confirm` | `{"token", "app", "owner", "t", "c", "sig"}`. Checks the challenge and the owner's signature and answers `200 {"binding": {...}}`, signed with `GATEWAY_KEY` |
| `POST /v1/push` | `{"address", "request"}`. Checks the binding, the address and the request, builds the APNs request for the kind and sends it |
| `GET /v1/healthz` | Answers `ok` |

Child bindings for Live Activity tokens (`ios-liveactivity`, `ios-start`), from `POST /v1/bind/child`, come with M11. `/v1/push` already accepts such bindings.

Responses: `200`/`202` with `{"ok": true}`; `400` malformed; `403` a signature, an expiry or a combination doesn't check out; `410 {"error": "Unregistered"}` when APNs reports the token as gone (a `410`, or a `400` with `BadDeviceToken`); `413` a request body over 8 KiB or an APNs payload over 4096 bytes; `429` with `Retry-After`; `502` when APNs fails otherwise. Error bodies are `{"error": "<reason>"}`.

### Checks

`/v1/push` checks, in this order: the binding's signature and that it is valid for this deployment (environment, topic, not expired); the address's signature against the binding's owner, and its expiry; the request's signature against the address's `sender`; the request's `address_sig`; the request's expiry (not past, at most 600 s ahead); and that the binding's `app`, the address's `purpose` and the request's `kind` fit together:

| Binding `app` | Kinds |
| --- | --- |
| `mac` | `sealed` |
| `ios` | `sealed`, `alert`, `background` |
| `ios-start` | `liveactivity` with the event `start` |
| `ios-liveactivity` | `liveactivity` with the events `update` and `end` |

A pairing address (`purpose: "pair"`) allows only `sealed`. Then the payload's size is checked, and the push counts against the token's rate limit.

Times that should have just passed (a challenge's `t`, a renewal's `t`) and a request's `expires` tolerate 60 s of clock difference between the gateway and the apps.

### APNs requests

The payload builders are pure functions in [src/payloads.ts](src/payloads.ts); [test/payloads.test.ts](test/payloads.test.ts) fixes the exact payload of each kind. `sealed` and `alert` carry `"rca": {"v": 1, "f": from, "s": payload}`, and their visible texts are fixed by the gateway.

For `liveactivity`, the request's `payload` is an object whose fields the gateway copies into `aps`:

| Request field | APNs field | Notes |
| --- | --- | --- |
| `event` | `event` | `start`, `update` or `end` |
| `timestamp` | `timestamp` | Unix time; required |
| `content-state` | `content-state` | An object; required |
| `attributes-type`, `attributes` | the same | Required for `start`, refused otherwise |
| `alert` | `alert` | `{"title", "body"}`. Required for `start`, optional for `update` |
| `stale` | `stale-date` | Optional, not for `end` |
| `dismiss` | `dismissal-date` | Optional, `end` only |
| `input-push-token` | `input-push-token: 1` | Optional `true`, `start` only |
| `priority` | `apns-priority` | 5 (default) or 10 |

The topic is `<TOPIC_IOS>.push-type.liveactivity`.

### Authentication with APNs

The gateway signs a provider token (an ES256 JWT with the Key ID and the Team ID) with `APNS_KEY_P8`, and reuses it for 50 minutes: APNs refuses tokens older than an hour and refreshes that come too often. A token APNs reports as expired or invalid is dropped and made again on the next request. Requests go to `api.sandbox.push.apple.com` or `api.push.apple.com`, by `APNS_ENVIRONMENT`.

### Rate limits

| What | Limit | Where |
| --- | --- | --- |
| Pushes | 30 per minute per token | The Workers rate-limit binding `PUSH_LIMITER`. It counts per Cloudflare location, so the limit is approximate |
| Unauthenticated challenges | 3 per token and 20 per client IP (`CF-Connecting-IP`; for IPv6, its /64) per hour | The Durable Object `BindLimiter` |
| Renewals signed by the binding's owner | 6 per token per hour, separate from the above | The Durable Object `BindLimiter` |

The counters are named by an HMAC of the environment, topic and token, or of the client address, under a key derived from `GATEWAY_KEY`, so they hold no tokens or addresses. Each counter object deletes its data once its window has passed. A request counts only after its checks pass.

### Logs

One JSON line per request, with the path, the status, the reason of a refusal, and for pushes the request `id` and `kind` and the APNs status and reason. Never tokens, keys or payloads.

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
| `BIND_LIMITER` | Binding | Durable Object `BindLimiter` (SQLite-backed, so it works on the free plan) |

The variables and bindings are in [wrangler.jsonc](wrangler.jsonc). Its bundle IDs (`com.example.rca`, `com.example.rca.mac`) are examples: put in your own. One deployment serves one APNs environment, so the file has two environments: `sandbox`, for development builds, and `production`, for release builds. Each needs its own secrets. Keep `GATEWAY_KEY` safe and stable: replacing it makes every binding it signed invalid, and the apps have to bind again.

## Deploy

Requires Node.js (the version is in `mise.toml`) and a Cloudflare account.

```sh
cd gateway
npm ci
npm test
npx wrangler login
# Set TOPIC_IOS and TOPIC_MAC in wrangler.jsonc, for both environments.
npx wrangler deploy --env sandbox
npx wrangler secret put APNS_KEY_P8 --env sandbox < ~/secure/AuthKey_XXXXXXXXXX.p8
npx wrangler secret put APNS_KEY_ID --env sandbox
npx wrangler secret put APNS_TEAM_ID --env sandbox
npm run --silent gen-key | npx wrangler secret put GATEWAY_KEY --env sandbox
curl https://rca-gateway-sandbox.<your-subdomain>.workers.dev/v1/healthz   # ok
```

For release builds, repeat with `--env production`. Then put the gateway's URL in your builds' `Local.xcconfig` files.

## Develop

```sh
npm test              # vitest, inside the Workers runtime, with a fake APNs
npm run typecheck     # tsc --noEmit
npm run dev           # wrangler dev; put the secrets in .dev.vars (ignored by git)
```

APNs accepts only HTTP/2. A deployed Worker's `fetch` reaches it over HTTP/2, but the local runtime behind `wrangler dev` has no HTTP/2 client, so pushes from `npm run dev` fail at APNs. Check real delivery against a deployed sandbox gateway.

The tests check the gateway against the protocol's vectors ([protocol/vectors/rca-1.json](../protocol/vectors/rca-1.json), the `push` section): they derive `K_bind` and recompute the challenge from the gateway seed, reproduce the binding's Ed25519 signature byte for byte, verify the P-256 signatures in both forms of `s`, issue the vectors' binding from `/v1/bind/confirm`, and accept the vectors' push.
