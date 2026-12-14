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
| `devices` control message | daemon (over its WebSocket) | Host signature on the list |
| `PUT /v1/hosts/{host_id}/devices/{device_id}/push` (M8) | device | Device signature. Registers APNs and Live Activity tokens |
| `POST /v1/hosts/{host_id}/devices/{device_id}/deliver` (M8) | device (from extensions and background actions) | Device signature. Delivers one sealed message to the host ([06-security](06-security.md#sealed-messages)). Answers `202`, or `409 host_offline` |
| `push` control message (M8) | daemon (over its WebSocket) | Host signature. Asks the relay to push a sealed payload to a device |
| `GET /v1/healthz` | anyone | none |

Authentication of a WebSocket: the relay sends a random challenge right after the upgrade. The client answers within 5 s with a signature over `"rca-relay-auth-v1" || host_id || client id || challenge`, where the client id is the host id for the daemon and the device id for a device. The daemon also sends its public key, which must hash to `host_id`. A pairing connection gets no challenge: it sends `pair_auth` with `SHA-256(T)` instead. Connections that fail the check or stay silent are closed. Only one daemon connection per host is kept; a newer one replaces the older one, which is closed with `replaced`. A device may have several connections (the app and an extension).

### Framing over the relay

WebSocket binary messages:

```
u8  kind          1 = data, 2 = control (relay ↔ endpoint only)
u8  flags         bit 0: the peer is a pairing connection (set by the relay)
16B peer          on the daemon's connection: the device connection this frame is for or from
... payload       data: opaque handshake message or record; control: one JSON object
```

- The relay gives each device connection a random 16-byte peer id, because one device may have several connections (the app and an extension) and a pairing device has no id yet. The daemon addresses frames by peer id; on device connections the field is zero.
- The maximum payload is 512 KiB, safely below the platform's message size limit. Larger application messages are split into chunks by the protocol layer.
- The relay enforces rate limits per device (shared by its connections) and per pairing connection (50 frames/s, 4 MiB/s), and for the daemon, which carries every device's traffic (500 frames/s, 16 MiB/s). It closes connections that exceed them. The daemon paces its writes below its limit.
- Keepalive: an endpoint sends the text message `ping` every 30 s and the relay answers `pong` (without waking the room). The daemon reconnects when it hears nothing from the relay for 75 s, or when a write doesn't complete within 20 s.
- Per host, at most 64 connections are open and at most 16 are still authenticating; further upgrades get `429`. A device keeps at most 4 connections; a fifth replaces the oldest.
- A relay serves only the host ids listed in `RCA_HOSTS` and refuses everything until it is set (`*` allows any host, for local development).

Control messages (`t` is the type; binary values are base64url without padding, ids lowercase base32):

| `t` | Direction | Fields | Meaning |
| --- | --- | --- | --- |
| `challenge` | relay → endpoint | `c` | Sent right after the upgrade |
| `auth` | endpoint → relay | `sig`, `key` (daemon only) | Answer to the challenge |
| `pair_auth` | pairing device → relay | `hash` | `SHA-256(T)` of the open ticket |
| `ready` | relay → endpoint | `peer` (devices) | Authenticated |
| `peer` | relay → daemon | `peer`, `device`, `online`, `pairing`, `ticket` | A device connection came or went. Sent for every connection already open when the daemon connects. `ticket` is the hash of the ticket a pairing connection presented: the daemon pairs it only with that ticket, never a newer one |
| `host` | relay → device | `online` | Whether the daemon is connected |
| `devices` | daemon → relay | `list`, `sig` | Upload the signed device list ([06-security](06-security.md#relay-authorization)). Connections of devices no longer in it are closed. A list that isn't newer than the one held is ignored |
| `pair_open` | daemon → relay | `hash`, `ttl` | Open the pairing ticket (at most 300 s). A different ticket ends the current pairing connection; the same one only renews its expiry (after a daemon reconnect). The relay admits one connection per announcement; the daemon, which pairs at most one connection per ticket, is what makes a ticket single-use |
| `pair_close` | daemon → relay | `hash` (optional) | Drop the open ticket and close its pairing connection. With `hash`, only if it is that ticket's: a newer ticket and its connection stay |
| `kick` | daemon → relay | `peer` | Close one device connection |
| `ack` | relay → daemon | `what`, `version` and `digest` (for `devices`) | Request done. For `devices`, `version` and `digest` (SHA-256 of the list text) describe the list the relay holds now: the one sent, or one it kept that isn't older. A list the daemon didn't send means the relay holds one from an earlier database; the daemon moves its version past it and uploads again |
| `error` | relay → endpoint | `code`, `peer`, `message` | `unauthorized`, `peer_offline`, `host_offline`, `busy`, `bad_request`, `timeout` |

WebSocket close codes from the relay: 4001 replaced, 4003 unauthorized or revoked, 4008 rate limit, 4009 kicked, 4010 timeout.

Revocation takes effect twice: the relay closes the device's connections when it gets the new list, and the daemon stops sending to them at once, disconnects them, and checks before every command that the device is still paired.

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
