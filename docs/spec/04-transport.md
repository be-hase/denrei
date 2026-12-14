# 04. Transport

Related ADRs: [0005](../adr/0005-p256-identities-and-e2e.md), [0009](../adr/0009-direct-connections-only.md), [0010](../adr/0010-mac-app-runs-the-daemon.md), [0011](../adr/0011-official-builds-and-push-gateway.md)

Devices and the daemon exchange **frames**. A frame carries either a channel handshake message or an encrypted record ([05-protocol](05-protocol.md), [06-security](06-security.md)). Frames travel only over direct paths between the device and the Mac:

1. **Local**: a TCP connection on the same network. The device finds the daemon with Bonjour. This covers Personal Hotspot and a shared Wi-Fi.
2. **Internet**: a WebRTC data channel, set up with ICE and STUN. The two sides exchange their offer and answer as push notifications through the push gateway.

No server carries frames. There is no relay and no TURN. When neither path works, the device can't reach the Mac, and the app says so ([Choosing a path](#choosing-a-path)).

The channel's encryption doesn't depend on the path. Every path carries the same handshake and records.

## Local path

### Discovery

- The daemon listens on TCP, on all interfaces, on a port the system chooses (configurable). It registers the Bonjour service `_rca._tcp` with the system's mDNS responder.
- The service name is a **tag** that only paired devices can recognize, so the network doesn't learn which host is there:
  - Paired devices: `tag = base32(HMAC-SHA-256(discovery_key, "rca-local/1" || day)[0..10])`, where `day` is the number of days since 1970-01-01 in UTC, as a decimal string. `discovery_key` is a random 32-byte secret of the host, which devices receive at pairing ([05-protocol](05-protocol.md#pairing-messages)). The daemon announces today's tag, and also yesterday's for the first hour of the day, so devices with a slightly wrong clock still find it. A device looks for today's and yesterday's tags.
  - While a pairing ticket is open: `tag = base32(HMAC-SHA-256(T, "rca-local-pair/1")[0..10])`. It is announced until the ticket closes.
- The TXT record is `v=1`, nothing else.
- On iOS, the app declares `_rca._tcp` in `NSBonjourServices` and asks for local network access the first time it looks for a host.
- When Personal Hotspot is used, the Mac joins the iPhone's network, and Bonjour works on it as on any Wi-Fi. Some Wi-Fi networks (public ones, many offices) isolate their clients; there the local path fails and the internet path is used.

### Framing

Each frame is `u32 length (big-endian) || payload`, with a payload of at most 512 KiB. A connection carries one channel. The first frame from the device is the handshake's `m1` ([06-security](06-security.md#channel-handshake)).

### Limits

- At most 16 connections that haven't finished the handshake, each with 5 s to do so. Further connections are closed at once.
- A pairing handshake is accepted only while a ticket is open, and only one at a time.
- Keepalive: when a side has sent nothing for 20 s, it sends an empty record (an acknowledgement). A side that hears nothing for 45 s closes the connection.

## Internet path

### ICE

- Each attempt is one `RTCPeerConnection` on each side, with one reliable, ordered data channel named `rca/1`. Each data channel message is one frame.
- ICE servers: `stun:stun.cloudflare.com:3478` by default, configurable on both sides (an empty list leaves only host candidates). There is no TURN.
- Candidates are not trickled: each side gathers for at most 2 s, then sends its complete description in one push. This keeps an attempt at two pushes.
- The DTLS fingerprints are inside the signed, sealed offer and answer, so the data channel is bound to the identities of both sides. The channel handshake runs on top as usual.
- Port mapping on the Mac's router (NAT-PMP, PCP, UPnP) is a later improvement ([Q15](../open-questions.md)).

### Signaling

```
device                         gateway              Mac app ─ daemon
  │ gather candidates (≤ 2 s)
  │ rtc.offer, sealed to the host ──▶ push "sealed" ──▶ hands it to the daemon
  │                                                     the daemon checks it, gathers (≤ 2 s)
  │ ◀── push "sealed" ◀── rtc.answer, sealed to the device
  │ ICE checks, DTLS, data channel "rca/1" opens
  │ channel handshake (m1, m2, m3) on the data channel ──────────────▶
```

- The offer and the answer are sealed messages ([06-security](06-security.md#sealed-messages)), with the contents described in [05-protocol](05-protocol.md#signaling-messages). Each attempt has a random 16-byte `attempt` id and an expiry 60 s ahead. The daemon ignores offers that are expired, already seen, or from a device that isn't paired.
- The offer carries the device's current push address for answers, so the answer always reaches the device's current APNs token.
- The daemon answers at most 4 offers per device per minute, and keeps at most 8 attempts open at once. An attempt whose data channel hasn't opened within 15 s is closed.
- While the device has no answer, it shows "Connecting…". After 10 s without an answer, it reports that the Mac isn't reachable (the Mac app isn't running, the Mac is asleep or offline, or the push was delayed) and retries with backoff. After an answer, if ICE fails within 10 s, it reports that this network can't connect directly, and suggests Personal Hotspot or the same Wi-Fi.

## Choosing a path

When the app comes to the foreground or needs to reconnect:

1. It browses for the host's tags. If the host is found within 1 s, it connects locally.
2. Otherwise it starts an internet attempt, and keeps browsing. If the host appears locally before the internet attempt finishes its handshake, the local connection is used and the attempt is closed.
3. The first channel to finish its handshake is used. Once connected, the app doesn't switch paths. A network change or a broken connection starts over at step 1.

The daemon accepts channels from both paths at any time. A device may have several channels at once (the app and an extension).

## Connection lifecycle (device)

```
app foreground ─▶ choose a path ─▶ handshake ─▶ hello/resume ─▶ live
                                                                   │
app background ─▶ keep alive while iOS allows (beginBackgroundTask) ─▶ close cleanly
```

- **Fast resume.** The app keeps its last sequence numbers per session. After the handshake it sends `hello` with them, and the daemon replies with the missing events, then streams live ([05-protocol](05-protocol.md#hello)).
- **Device outbox.** Commands created while offline (typed instructions, decisions from notifications) are stored in the App Group container and sent in order after reconnecting. Each has a `command_id` and a creation time. The app shows commands that are older than `staleThreshold` as "not sent" and lets the user send them again or discard them.
- **Host unreachable.** The app shows the host as unreachable, with the time it was last connected and the reason of the last attempt. Sending is disabled; queueing locally is allowed.
- **Backoff.** Retries use exponential backoff with jitter: 0.5 s to 30 s for the local path, 2 s to 60 s for internet attempts, because each costs two pushes. In the foreground, a network change (`NWPathMonitor`) triggers an immediate retry.

## Push gateway

A Cloudflare Worker, stateless except for rate-limit counters ([ADR-0011](../adr/0011-official-builds-and-push-gateway.md)). The official builds use the project's gateway, whose URL is built into the apps. Self-built apps use their own deployment of `gateway/`.

Configuration: the secrets `APNS_KEY_P8`, `APNS_KEY_ID` and `APNS_TEAM_ID`; the variables `TOPIC_IOS` (the iOS app's bundle ID), `TOPIC_MAC` (the Mac app's bundle ID) and `APNS_ENVIRONMENT` (`sandbox` or `production`); and a rate-limit binding.

### Push addresses

A recipient lets one peer push to it by giving that peer a **push address**:

```json
{
  "v": 1,
  "app": "ios | ios-liveactivity | mac",
  "env": "sandbox | production",
  "token": "<APNs token, hex>",
  "owner": "<recipient's signing public key, base64url>",
  "sender": "<the peer's signing public key, base64url>",
  "expires": 1765700300
}
```

The address travels as `{"body": "<base64url of the JSON text>", "sig": "<base64url>"}`, with `sig = Sign(owner, "rca-push-address/1" || body)`.

- The owner is the host signing key for the Mac app's token (the daemon signs, with the token the app handed it), and the device signing key for the device's tokens. `expires` is present only on pairing addresses.
- Addresses are exchanged at pairing and whenever a token changes: the device sends its current address for answers in every offer, and pushes new addresses to its hosts when its token changes. The daemon pushes a new address to every paired device when the Mac app's token changes, and sends it over open channels.
- A pairing address lets the device push before it is paired. Its `sender` is a key derived from the ticket secret: the P-256 private key `HKDF-SHA-256(ikm = T, info = "rca-pair-push/1" || counter, 32)`, with the first counter value from 0 that gives a valid scalar. It expires with the ticket.

### Requests

`POST /v1/push` with a JSON body of at most 6 KiB:

```json
{
  "address": {"body": "...", "sig": "..."},
  "request": {"body": "<base64url of the JSON text>", "sig": "<Sign(sender, \"rca-push-request/1\" || body)>"}
}
```

The request body:

| Field | Meaning |
| --- | --- |
| `address_sig` | The `sig` of the address it is used with, so a request can't be moved to another address |
| `kind` | `sealed`, `alert`, `background` or `liveactivity` (below) |
| `from` | For `sealed` and `alert`: the sender's id (`host_id` or `device_id`), which the recipient needs to open the sealed message |
| `expires` | Unix time, at most 600 s ahead. Also the APNs expiration |
| `collapse` | Optional APNs collapse id, at most 64 bytes |
| `alert` | For `alert`: `category`, `thread`, `level` (`active` or `time-sensitive`), `priority` (5 or 10) |
| `payload` | For `sealed` and `alert`: a sealed message, base64url. For `liveactivity`: the content state and the event (`update` or `end`), or the attributes for push-to-start |

The gateway checks the address signature against `owner`, the request signature against the address's `sender`, `address_sig`, the expiry of the request and of the address, and that `app`, `env` and `kind` fit together. Then it builds the APNs request itself:

| `kind` | To | APNs request |
| --- | --- | --- |
| `sealed` | Mac app | `alert` push, priority 10, a fixed text ("A device is connecting") and `content-available`. The app hides it when it handles it; it is seen only if the app isn't running |
| `sealed` | iOS app | `background` push, priority 5 |
| `alert` | iOS app | `alert` push with a fixed generic text, `mutable-content`, and the given category, thread, level and priority. The Notification Service Extension replaces the text ([08-notifications](08-notifications.md)) |
| `background` | iOS app | `background` push, priority 5, no payload (refresh) |
| `liveactivity` | iOS app's Live Activity token | `liveactivity` push, priority 5 or 10 |

The APNs payload carries `"rca": {"v": 1, "f": from, "s": payload}` for `sealed` and `alert`. The whole APNs payload must fit 4 KB; a larger one is refused with `413`.

Responses: `200 {"ok": true}`; `400` malformed; `403` a signature or a combination doesn't check out; `410 {"error": "Unregistered"}` when APNs reports the token as no longer valid (the sender drops the address and waits for a new one); `413`; `429` with `Retry-After` when the recipient's limit is reached (30 pushes per minute per token); `502` when APNs fails.

`GET /v1/healthz` answers `ok`.

### What an address proves, and what the gateway can do

- An address proves which key may push with it. It doesn't prove that the owner key belongs to the token's app: the gateway can't check that. Someone who knows an APNs token can sign an address for it with a key of their own and push to it. Tokens are known only to Apple, the app, its paired peers and the gateway. Such pushes can't carry anything the recipient accepts, because every payload must be sealed and signed by a paired key; they are ignored, except that an `alert` push shows its generic text ([06-security](06-security.md#threats-and-mitigations), T14).
- A leaked address is useless without the sender's key.
- The gateway holds the APNs key, so it could push anything to any token it has seen. Like anyone else, it can't read sealed payloads or forge them: they are signed inside by the sender's identity key. It can drop, delay or replay pushes. Receivers reject replays by `attempt` id and `command_id`, and by time windows ([06-security](06-security.md#sealed-messages)).

## Limits and costs

- Content takes only direct paths, so its volume costs nothing beyond the owner's own network.
- The gateway handles two pushes per internet connection, and one per notification or Live Activity update. With the daemon's coalescing and limits ([08-notifications](08-notifications.md#rate-limits)), one active user causes at most a few hundred requests a day.
- If the gateway or APNs is down, internet connections and notifications don't work. Local connections do.
