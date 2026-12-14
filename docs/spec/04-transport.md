# 04. Transport

Related ADRs: [0004](../adr/0004-relay-first-transport.md), [0005](../adr/0005-p256-identities-and-e2e.md)

Devices and the daemon exchange **frames**. A frame carries either the channel handshake or encrypted records ([05-protocol](05-protocol.md), [06-security](06-security.md)). Two transports can carry frames:

1. **Relay**: WebSockets from both sides to the host's Durable Object. It is always available and always tried first.
2. **Direct**: a WebRTC data channel between the device and the daemon. It is attempted in the background after the relay path is up, and used when ICE succeeds (a later milestone).

The channel's encryption doesn't depend on the transport, so a channel can move between transports without a new handshake.

## Relay

### Deployment

The owner deploys `relay/` to their own Cloudflare account with `wrangler`. It contains:

- A Worker, the HTTP entry point. It routes requests to `HostRoom` and handles requests that need no host state (`/v1/healthz`).
- A `HostRoom` Durable Object, one per host, addressed by `host_id`. It uses the WebSocket Hibernation API, so an idle host connection costs almost nothing.
- Secrets for APNs: `APNS_KEY_P8`, `APNS_KEY_ID`, `APNS_TEAM_ID`, and `APNS_TOPIC` (the app's bundle ID).

One relay can serve several hosts of the same owner.

### What the relay stores

| Key (in `HostRoom` storage) | Contents |
| --- | --- |
| `host` | The host's public signing key. `host_id` is derived from it, so it can't be replaced |
| `devices` | The device list signed by the host: for each device, its id, signing key and revocation state, plus a version number |
| `apns:<device id>` | The device's APNs token, environment (sandbox or production) and Live Activity push tokens. The device registers these itself with signed requests |
| `pairing` | At most one open pairing ticket: a hash of the ticket secret and an expiry time (5 min) |

The relay stores no messages. A frame for a peer that isn't connected is dropped, and the sender gets `peer_offline`.

### Endpoints

| Endpoint | Caller | Auth |
| --- | --- | --- |
| `GET /v1/hosts/{host_id}/connect` (WebSocket) | daemon | Challenge signed with the host key |
| `GET /v1/hosts/{host_id}/devices/{device_id}/connect` (WebSocket) | device | Challenge signed with the device key, which must be in the signed device list |
| `GET /v1/hosts/{host_id}/pair` (WebSocket) | device during pairing | Knowledge of the pairing ticket |
| `PUT /v1/hosts/{host_id}/devices` | daemon (over its WebSocket) | Host signature on the list |
| `PUT /v1/hosts/{host_id}/devices/{device_id}/push` | device | Device signature. Registers APNs and Live Activity tokens |
| `POST /v1/hosts/{host_id}/devices/{device_id}/deliver` | device (from extensions and background actions) | Device signature. Delivers one sealed message to the host ([06-security](06-security.md#sealed-messages)). Answers `202`, or `409 host_offline` |
| `POST /v1/hosts/{host_id}/push` | daemon (over its WebSocket) | Host signature. Asks the relay to push a sealed payload to a device |
| `GET /v1/healthz` | anyone | none |

Authentication of a WebSocket: the relay sends a random challenge right after the upgrade. The client answers within 5 s with a signature over `"rca-relay-auth-v1" || host_id || client id || challenge`. Connections that fail the check or stay silent are closed. Only one daemon connection per host is kept; a newer one replaces the older one, which is closed with `replaced`. A device may have several connections (the app and an extension).

### Framing over the relay

WebSocket binary messages:

```
u8  type          1 = data, 2 = control (relay ↔ endpoint only)
u8  flags
16B device_id     (on the daemon's connection: which device this frame is for or from)
... payload       (opaque: handshake or encrypted record)
```

- The maximum payload is 512 KiB, safely below the platform's message size limit. Larger application messages are split into chunks by the protocol layer.
- Control messages carry `peer_online` / `peer_offline`, the auth challenge, `replaced`, and errors.
- The relay enforces per-device rate limits (default 50 frames/s, 4 MiB/s) and closes misbehaving connections.

## Connection lifecycle (device)

```
app foreground ─▶ connect to relay ─▶ handshake ─▶ hello/resume ─▶ live
      │                                                │
      │                                       background attempt: WebRTC
      │                                                │ data channel open
      │                                                ▼
      │                                      move the channel to direct (make before break)
      ▼
app background ─▶ keep alive while iOS allows (beginBackgroundTask) ─▶ close cleanly
```

- **Fast resume.** The app keeps its last sequence numbers per session. After the handshake it sends `hello` with them, and the daemon replies with the missing events, then streams live ([05-protocol](05-protocol.md#hello)). Opening the app from the background usually shows current state within one round trip of the relay.
- **Device outbox.** Commands created while offline (typed instructions, decisions from notifications) are stored in the App Group container and sent in order after reconnecting. Each has a `command_id` and a creation time. The app shows commands that are older than `staleThreshold` as "not sent" and lets the user send them again or discard them.
- **Host offline.** The app shows the host as offline with the time it was last seen. Sending is disabled; queueing locally is allowed.
- **Backoff.** Reconnects use exponential backoff with jitter (0.5 s to 30 s). In the foreground, a network change (`NWPathMonitor`) triggers an immediate retry.

## Direct path (WebRTC)

Later milestone ([10-roadmap](10-roadmap.md)).

- The device creates the offer. SDP and ICE candidates are sent as application messages over the established channel (`rtc.offer`, `rtc.answer`, `rtc.candidate`), so signaling is end-to-end encrypted and authenticated. The DTLS fingerprints in the SDP are therefore bound to the channel's identities.
- ICE servers: STUN only by default (`stun:stun.cloudflare.com:3478`). The owner may add TURN, but the relay path already covers networks where direct connections fail, so TURN isn't required.
- One reliable, ordered data channel `rca-v1`. Over it, the existing channel continues: the same keys, the same record sequence numbers. The switch happens only after a probe record has made a round trip on the data channel. The relay WebSocket stays open as a fallback while the app is in the foreground.
- If the data channel fails, records continue over the relay from the last acknowledged sequence number ([05-protocol](05-protocol.md#records)).
- Personal Hotspot: when the Mac uses the iPhone's hotspot, ICE host candidates on the hotspot subnet usually connect directly. The relay path also works, because the Mac reaches the internet through the phone.
- Libraries: on the host, a Rust WebRTC stack for data channels only (`webrtc-rs` or `str0m`). On iOS, the WebRTC framework (`WebRTC.xcframework` through Swift Package Manager). The final choice is open ([Q7](../open-questions.md)).

## Limits and costs

- Each `HostRoom` holds one daemon connection and a few device connections. With hibernation, Durable Object duration is charged only while messages flow.
- Expected traffic is small: chat text, diffs, and images that are downscaled before upload.
- If the relay is down, nothing works except what is already on the device (history in the app's cache). The direct path also needs the relay for signaling.
