# 04. Transport

Related ADRs: [0005](../adr/0005-p256-identities-and-e2e.md), [0009](../adr/0009-direct-connections-only.md), [0010](../adr/0010-mac-app-runs-the-daemon.md), [0011](../adr/0011-official-builds-and-push-gateway.md)

Devices and the daemon exchange **frames**. A frame carries either a channel handshake message or an encrypted record ([05-protocol](05-protocol.md), [06-security](06-security.md)). Frames travel only over direct paths between the device and the Mac:

1. **Local**: a TCP connection on the same network. The device finds the daemon with Bonjour. This covers Personal Hotspot and a shared Wi-Fi.
2. **Internet**: a WebRTC data channel, set up with ICE and STUN. The two sides exchange their connection details as push notifications through the push gateway.

No server carries frames. There is no relay and no TURN. When neither path works, the device can't reach the Mac, and the app says so ([Choosing a path](#choosing-a-path)).

The channel's encryption doesn't depend on the path. Every path carries the same handshake and records.

## Local path

### Discovery

- The daemon listens on TCP, on all interfaces, on a port the system chooses (configurable). It registers the Bonjour service `_rca._tcp` with the system's mDNS responder.
- The service instance name is a **tag** that only paired devices can recognize:
  - Paired devices: `tag = base32(HMAC-SHA-256(discovery_key, "rca-local/1" || day)[0..10])`, where `day` is the number of days since 1970-01-01 in UTC, as a decimal string. `discovery_key` is a random 32-byte secret of the host, which devices receive at pairing and in `welcome` ([05-protocol](05-protocol.md#hello)). The daemon announces today's tag, and also yesterday's for the first hour of the day, so devices with a slightly wrong clock still find it. A device looks for today's and yesterday's tags.
  - While a pairing ticket is open: `tag = base32(HMAC-SHA-256(T, "rca-local-pair/1")[0..10])`. It is announced until the ticket closes.
- The TXT record is `v=1`, nothing else.
- The tag hides only which rca host this is. The Mac's host name in the service's target record and its IP address are visible on the network as for any Bonjour service. Anyone on the network can copy a tag and announce it.
- **Discovery is a hint.** A device treats a discovered service as a candidate: when the TCP connection or the handshake fails, it tries the next candidate and then the internet path. Only the handshake authenticates the host.
- When a device is revoked, the daemon replaces `discovery_key`. Other devices get the new key in their next `welcome`; until then they find the host over the internet path, or after their next connection.
- On iOS, the app declares `_rca._tcp` in `NSBonjourServices` and a purpose string in `NSLocalNetworkUsageDescription`, and asks for local network access the first time it looks for a host. On macOS, the Mac app may need the same permission to advertise and accept connections; it asks at first start, and `rca doctor` reports a refusal.
- With Personal Hotspot, the Mac joins the iPhone's network and Bonjour usually works on it as on any Wi-Fi ([Q16](../open-questions.md)). Some Wi-Fi networks (public ones, many offices) isolate their clients; there the local path fails and the internet path is used.

### Framing

Each frame is `u32 length (big-endian) || payload`, with a payload of at most 512 KiB. A connection carries one channel. The first frame from the device is the handshake's `m1` ([06-security](06-security.md#channel-handshake)).

### Limits

- At most 16 connections that haven't finished the handshake, each with 5 s to do so. Further connections are closed at once.
- A pairing handshake is accepted only while a ticket is open. The ticket is used up only when a handshake proves knowledge of `T` (a valid `m3`), so a connection that fails before that doesn't block the real device.
- Keepalive: when a side has sent nothing for 20 s, it sends an empty record (an acknowledgement). A side that hears nothing for 45 s closes the connection.

## Internet path

### ICE

- Each attempt is one `RTCPeerConnection` on each side, with one reliable, ordered data channel named `rca/1`. The device is the ICE controlling side and the DTLS client.
- ICE servers: `stun:stun.cloudflare.com:3478` by default, configurable on both sides (an empty list leaves only host candidates). There is no TURN.
- Candidates are not trickled: each side gathers for at most 2 s, then sends all of them in one push. This keeps an attempt at two pushes.
- Both ends are rca, so the signaling messages don't carry SDP. They carry only what differs between attempts: the ICE username fragment and password, the DTLS certificate fingerprint (SHA-256) and the candidates, in a compact form ([05-protocol](05-protocol.md#signaling-messages)). Each side builds the SDP for its WebRTC stack from them. The fingerprints are inside the signed, sealed messages, so the data channel is bound to the identities of both sides. The channel handshake runs on top as usual.
- **Messages.** A data channel message is at most 64 KiB, the size every WebRTC stack accepts without negotiation. A frame is split into messages of `u8 flags || bytes`, where flag bit 0 means more messages of this frame follow. The receiver reassembles them and rejects frames above 512 KiB.
- Port mapping on the Mac's router (NAT-PMP, PCP, UPnP) is a later improvement ([Q15](../open-questions.md)).

### Signaling

```
device                         gateway               Mac app ─ daemon
  │ gather candidates (≤ 2 s)
  │ rtc.offer, sealed to the host ──▶ push "sealed" ──▶ hands it to the daemon
  │                                                     the daemon checks it, gathers (≤ 2 s)
  │ ◀── push "sealed" ◀── rtc.answer, sealed to the device
  │ ICE checks, DTLS, data channel "rca/1" opens
  │ channel handshake (m1, m2, m3) on the data channel ──────────────▶
```

- The offer and the answer are sealed messages ([06-security](06-security.md#sealed-messages)), with the contents described in [05-protocol](05-protocol.md#signaling-messages). Each attempt has a random 16-byte `attempt` id and an expiry 60 s ahead. The daemon ignores offers that are expired, already seen, or from a device that isn't paired.
- The daemon answers at most 4 offers per device per minute, and keeps at most 8 attempts open at once. An attempt whose data channel hasn't opened within 60 s is closed.
- **Push delivery is best effort.** APNs may delay or drop a push, so the internet path is best effort too. The timeouts below are starting values, to be tuned from measurements ([Q14](../open-questions.md)).
- While the device has no answer, it shows "Connecting…". After 15 s without an answer, it reports that the Mac didn't answer (the Mac app isn't running, the Mac is asleep or offline, or a push was delayed) and retries with backoff; a late answer to an earlier attempt that is still open is used. After an answer, if ICE fails within 10 s, it reports that this network can't connect directly, and suggests Personal Hotspot or the same Wi-Fi.

## Choosing a path

When the app comes to the foreground or needs to reconnect:

1. It browses for the host's tags. If a candidate is found within 1 s, it connects locally.
2. Otherwise, or when no local candidate connects, it starts an internet attempt, and keeps browsing. If the host appears locally before the internet attempt finishes its handshake, the local connection is used and the attempt is closed.
3. The first channel to finish its handshake is used. Once connected, the app doesn't switch paths. A network change or a broken connection starts over at step 1.

The daemon accepts channels from both paths at any time. A device may have several channels at once (the app and an extension).

## Connection lifecycle (device)

```
app foreground ─▶ choose a path ─▶ handshake ─▶ hello/resume ─▶ live
                                                                   │
app background ─▶ keep alive while iOS allows (beginBackgroundTask) ─▶ close cleanly
```

- **Fast resume.** The app keeps its last sequence numbers per session. After the handshake it sends `hello` with them, and the daemon replies with the missing events, then streams live ([05-protocol](05-protocol.md#hello)).
- **Device outbox.** Commands created while offline (typed instructions, decisions from notifications) are stored in the App Group container and sent in order after reconnecting. Each has a `command_id` and a creation time. A command sent as a push stays in the outbox as "sent, unconfirmed" until a channel shows its result. The app shows commands that are older than `staleThreshold` as "not sent" and lets the user send them again or discard them.
- **Host unreachable.** The app shows the host as unreachable, with the time it was last connected and the reason of the last attempt. Sending is disabled; queueing locally is allowed.
- **Backoff.** Retries use exponential backoff with jitter: 0.5 s to 30 s for the local path, 5 s to 60 s for internet attempts, because each costs two pushes. In the foreground, a network change (`NWPathMonitor`) triggers an immediate retry.

## Push gateway

A Cloudflare Worker ([ADR-0011](../adr/0011-official-builds-and-push-gateway.md)). It keeps no state except rate-limit counters, and signs what it needs to remember. The official builds use the project's gateway, whose URL is built into the apps. Self-built apps use their own deployment of `gateway/`.

One deployment serves one APNs environment. The project runs a production gateway for release builds and a sandbox gateway for development builds; each build knows which one it uses.

Configuration: the secrets `APNS_KEY_P8`, `APNS_KEY_ID`, `APNS_TEAM_ID` and `GATEWAY_KEY` (an Ed25519 private key that signs bindings); the variables `TOPIC_IOS` (the iOS app's bundle ID), `TOPIC_MAC` (the Mac app's bundle ID) and `APNS_ENVIRONMENT` (`sandbox` or `production`); and a rate-limit binding.

### Bindings

Before anyone can push to an APNs token, the app that owns the token proves it receives pushes there, and gets a **binding** from the gateway:

1. The app sends `POST /v1/bind` with its token, `app` (`ios`, `ios-liveactivity`, `ios-start`, `mac`) and its owner key: the host signing key for the Mac app (the daemon signs for it), the device signing key for the iOS app.
2. The gateway pushes a challenge to that token: `HMAC(GATEWAY_KEY-derived secret, token || app || owner || time)`, as an alert push with priority 10 that the app hides (on iOS the app is in the foreground at this point). For Live Activity tokens, which can't receive such a push, the app's own binding (`ios`) vouches for them: the request for an `ios-liveactivity` or `ios-start` binding is signed by the owner and names the app binding.
3. The app sends `POST /v1/bind/confirm` with the challenge, signed by the owner key. The gateway returns the binding: `{"token", "app", "env", "owner", "issued"}`, signed with `GATEWAY_KEY`.

A binding is valid for 400 days and is renewed when an app starts with less than 30 days left. A new token needs a new binding.

### Push addresses

A recipient lets one peer push to it by giving that peer a **push address**, signed by the recipient:

```json
{
  "v": 1,
  "binding": {"body": "...", "sig": "<gateway signature>"},
  "sender": "<the peer's signing public key, base64url>",
  "purpose": "peer | pair",
  "gen": 7,
  "expires": 1768300000
}
```

The address travels as `{"body": "<base64url of the JSON text>", "sig": "<base64url>"}`, with `sig = Sign(owner, "rca-push-address/1" || body)`, where `owner` is the binding's owner.

- `gen` counts the addresses an owner has issued for its current and earlier tokens. A receiver keeps the address with the highest `gen` and ignores older ones, so a replayed update can't roll it back.
- The Mac app's addresses for devices expire after 30 days and are renewed in `welcome` and by `host.address` pushes ([05-protocol](05-protocol.md#signaling-messages)). The expiry bounds how long a revoked device can still make the Mac app receive pushes. A device's addresses for a host expire after 400 days, and are renewed when the device connects.
- When a token changes, its owner gets a new binding and new addresses. The device sends them in its next channel, and as a `push.addresses` push with the host's current address. The daemon sends new addresses in `welcome`, and as a `host.address` push to every device it has a valid address for. A peer acknowledges a new address by using it; until one of the paths works for both sides, a stale pair of addresses leaves only the local path, or pairing again ([09-setup-and-operations](09-setup-and-operations.md#failure-behavior)).
- A pairing address (`purpose: "pair"`) lets the device push before it is paired. Its `sender` is a key derived from the ticket secret ([06-security](06-security.md#pairing)), it expires with the ticket, and the gateway allows only `sealed` pushes with it.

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
| `id` | A random 16-byte id. Recipients drop ids they have seen |
| `kind` | `sealed`, `alert`, `background` or `liveactivity` (below) |
| `urgent` | For `sealed`: true for signaling and commands, which someone is waiting for; false for address updates |
| `from` | For `sealed` and `alert`: the sender's id (`host_id` or `device_id`), which the recipient needs to open the sealed message |
| `expires` | Unix time, at most 600 s ahead. Also the APNs expiration |
| `collapse` | Optional APNs collapse id, at most 64 bytes |
| `alert` | For `alert`: `thread`, `level` (`passive`, `active` or `time-sensitive`), `priority` (5 or 10) |
| `payload` | For `sealed` and `alert`: a sealed message, base64url. For `liveactivity`: `event` (`start`, `update` or `end`), the content state, the attributes for `start`, and `stale` and `dismiss` dates |

The gateway checks, in order: the binding's signature (its own key) and validity; the address signature against the binding's owner, and its expiry; the request signature against the address's `sender`; `address_sig`; the request's expiry; and that the binding's `app`, the address's `purpose` and `kind` fit together. Then it builds the APNs request itself:

| `kind` | To | APNs request |
| --- | --- | --- |
| `sealed`, urgent | Mac app | `alert` push, priority 10, with `content-available: 1` and a fixed text ("A device is connecting"). The app handles it in `application(_:didReceiveRemoteNotification:)` and tells the notification center not to present it; the text is seen only if the app isn't running ([Q14](../open-questions.md)) |
| `sealed`, urgent | iOS app | `alert` push, priority 10, `mutable-content`, with a fixed text ("Your Mac answered"). The app in the foreground doesn't present it. If the app went to the background meanwhile, the Notification Service Extension replaces the text with "Open rca to connect" |
| `sealed`, not urgent | Mac app or iOS app | `background` push, priority 5, `content-available: 1` |
| `alert` | iOS app | `alert` push with a fixed generic text ("New activity"), `mutable-content`, and the given thread, level and priority. No category: the Notification Service Extension sets it after it has verified the content ([08-notifications](08-notifications.md#actions)) |
| `background` | iOS app | `background` push, priority 5, `content-available: 1` and no other payload (refresh). The app has the Remote notifications background mode |
| `liveactivity` | iOS app's Live Activity tokens | `liveactivity` push to the topic `<TOPIC_IOS>.push-type.liveactivity`, priority 5 or 10 |

The APNs payload carries `"rca": {"v": 1, "f": from, "s": payload}` for `sealed` and `alert`. The sender checks the size of the final APNs payload, which the gateway builds the same way for every request of a kind, before sending: it must fit 4 KB. The gateway refuses larger ones with `413`.

Responses: `200 {"ok": true}`; `400` malformed; `403` a signature or a combination doesn't check out; `410 {"error": "Unregistered"}` when APNs reports the token as no longer valid (the sender drops the address; see the address renewal above); `413`; `429` with `Retry-After` when the recipient's limit is reached; `502` when APNs fails.

The rate limit is 30 pushes per minute per token. Cloudflare's rate-limit binding counts per location, so the limit is approximate; APNs throttles excessive pushes to one device on its own as well.

`GET /v1/healthz` answers `ok`.

### What the gateway checks, and what it can do

- A push needs a binding, which only the token's app can get, and an address its owner signed for the sender. Knowing a token isn't enough to push to it, and a leaked address is useless without the sender's key.
- The gateway holds the APNs key. Whoever controls it can push anything to any token it has seen, including visible alerts with its own text and Live Activity states, without a binding. It can't read sealed payloads or forge them: they are signed inside by the sender's identity key, and the apps act only on verified content. It can drop, delay or replay pushes. Receivers reject replays by request `id`, `attempt` id and `command_id`, and by time windows ([06-security](06-security.md#sealed-messages)).

## Limits and costs

- Conversations take only direct paths, so their volume costs nothing beyond the owner's own network.
- The gateway handles two pushes per internet connection, and one per notification or Live Activity update, plus a binding now and then. With the daemon's coalescing and limits ([08-notifications](08-notifications.md#rate-limits)), one active user causes at most a few hundred requests a day.
- If the gateway or APNs is down, internet connections and notifications don't work. Local connections do.
