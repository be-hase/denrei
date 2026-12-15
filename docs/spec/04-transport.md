# 04. Transport

Related ADRs: [0005](../adr/0005-p256-identities-and-e2e.md), [0009](../adr/0009-direct-connections-only.md), [0010](../adr/0010-mac-app-runs-the-daemon.md), [0011](../adr/0011-official-builds-and-push-gateway.md), [0012](../adr/0012-webrtc-with-str0m.md)

Devices and the daemon exchange **frames**. A frame carries either a channel handshake message or an encrypted record ([05-protocol](05-protocol.md), [06-security](06-security.md)). Frames travel only over direct paths between the device and the Mac:

1. **Local**: a TCP connection on the same network. The device finds the daemon with Bonjour. This covers Personal Hotspot and a shared Wi-Fi.
2. **Internet**: a WebRTC data channel, set up with ICE and STUN. The two sides exchange their connection details as push notifications through the push gateway.

No server carries frames. There is no relay and no TURN. When neither path works, the device can't reach the Mac, and the app says so ([Choosing a path](#choosing-a-path)).

The channel's encryption doesn't depend on the path. Every path carries the same handshake and records.

## Local path

### Discovery

- The daemon listens on TCP, on all interfaces, on a port the system chooses (configurable). It listens on the same port again after a restart when that port is free. It registers the Bonjour service `_rca._tcp` with the system's mDNS responder.
- The service instance name is a **tag** that only paired devices can recognize:
  - Paired devices: `tag = base32(HMAC-SHA-256(discovery_key, "rca-local/1" || day)[0..10])`, where `day` is the number of days since 1970-01-01 in UTC, as a decimal string. `discovery_key` is a random 32-byte secret of the host, which devices receive at pairing and in `welcome` ([05-protocol](05-protocol.md#hello)). The daemon announces today's tag, and also yesterday's for the first hour of the day, so devices with a slightly wrong clock still find it. A device looks for today's and yesterday's tags.
  - While a pairing ticket is open: `tag = base32(HMAC-SHA-256(T, "rca-local-pair/1")[0..10])`. It is announced until the ticket closes.
- The TXT record is `v=1`, nothing else.
- A tag that another service already uses is not renamed (a renamed tag is no tag): the daemon drops it, logs it, and tries again a minute later. Devices then find the host over the internet path.
- The tag hides only which rca host this is. The Mac's host name in the service's target record and its IP address are visible on the network as for any Bonjour service. Anyone on the network can copy a tag and announce it.
- **Discovery is a hint.** A device treats a discovered service as a candidate: when the TCP connection or the handshake fails, it tries the next candidate and then the internet path. Only the handshake authenticates the host.
- When a device is revoked, the daemon replaces `discovery_key`, with a higher epoch. Connected devices get the new key at once (`host`, [05-protocol](05-protocol.md#hello)); others as a quiet `host.address` push and in their next `welcome`. A device keeps the key with the highest epoch it has received, whatever order the messages arrive in, and the one each `welcome` states ([05-protocol](05-protocol.md#hello)). Until then they find the host at its last known address (below) or over the internet path.
- A device remembers the last address (IP address and port) at which it reached the host, and tries it when no tag answers. Only the handshake authenticates the host there too.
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

- Each attempt is one str0m session on each side, set up through str0m's direct API, with no SDP ([ADR-0012](../adr/0012-webrtc-with-str0m.md)). Both sides run the same code, [`rca-rtc`](#rca-rtc).
  - The device is the ICE controlling side, and starts DTLS as the client (active) and SCTP as the client. The daemon is the ICE controlled side and the DTLS and SCTP server.
  - The session has one data channel, `rca/1`, negotiated out of band with SCTP stream id 0, reliable and ordered. Neither side opens it in band.
  - The SCTP maximum message size is 65536 bytes, on both sides and in both directions.
  - Each attempt generates a fresh, self-signed ECDSA P-256 certificate on each side. The SHA-256 fingerprint of the peer's certificate must equal the one in the peer's signaling message, or the attempt fails. The check is never turned off.
- ICE servers: `stun:stun.cloudflare.com:3478` by default, configurable on both sides (an empty list leaves only host candidates). There is no TURN.
- Candidates are not trickled: each side gathers for at most 2 s, then sends all of them in one push. This keeps an attempt at two pushes.
- Both ends are rca, so the signaling messages don't carry SDP. They carry only what differs between attempts: the ICE username fragment and password, the DTLS certificate fingerprint (SHA-256) and the candidates, in a compact form ([05-protocol](05-protocol.md#signaling-messages)). Each side applies the peer's values directly to its session. Candidates carry IP addresses; host candidates are never hidden behind mDNS names. The fingerprints are inside the signed, sealed messages, so the data channel is bound to the identities of both sides. The channel handshake runs on top as usual.
- **Messages.** The data channel carries frame payloads without the TCP length prefix. A frame is split into messages of `u8 flags || bytes`, where flag bit 0 means more messages of this frame follow; each message, the flags byte included, is at most 65536 bytes, the SCTP maximum message size. A sender sends the messages of one frame before starting the next. The receiver reassembles one frame at a time and rejects frames above 512 KiB; the data channel's send buffer is bounded like the local connection's.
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

### rca-rtc

The internet path is implemented once, in the Rust crate `rca-rtc` in the daemon workspace ([ADR-0012](../adr/0012-webrtc-with-str0m.md)). The daemon uses it as a crate. The iOS app links it as a static library behind a C ABI, and RCAKit wraps each open attempt as a `FrameTransport`. `rca-rtc` owns everything below frames: the UDP sockets, candidate gathering, str0m, fragmentation and the attempt timers. The callers own signaling (sealing, pushes, the limits in [Signaling](#signaling)) and the channel on top.

**API.** Its unit is an attempt, and it carries frames, not datagrams:

| Call | What it does |
| --- | --- |
| `begin(role, expires)` | Starts an attempt as `device` or `host`: binds its sockets and starts gathering. The attempt closes at `expires` (the attempt's expiry, 60 s ahead) unless its channel is open by then |
| `apply_remote(attempt, ice, open_within)` | Sets the peer's credentials, fingerprint and candidates, and starts ICE, DTLS and SCTP. The attempt closes if its channel isn't open within `open_within`. The daemon applies an offer's `ice` as soon as it begins the attempt, before its own gathering ends, with what is left of the 60 s. The device applies the answer's `ice` with 10 s |
| `send(attempt, frame)` | Queues one frame payload (at most 512 KiB) on an open attempt. A frame that doesn't fit the send queue closes the attempt, as on the local path |
| `close(attempt)` | Closes the attempt and its sockets |

| Event | Meaning |
| --- | --- |
| `gathered(ice)` | Gathering has ended. `ice` is the compact object for the offer or answer ([05-protocol](05-protocol.md#signaling-messages)), as JSON |
| `open(path)` | The data channel is open. `path` names the selected candidate pair (types and addresses), for status and diagnostics |
| `frame(bytes)` | One reassembled frame payload, in order |
| `written(n)` | The first `n` frames queued on the attempt have been handed to SCTP. The callers' `flush` waits on it |
| `closed(reason)` | The attempt ended. Nothing follows |

Reasons: `not_connected` (the deadline passed before the channel opened; the detail says whether any candidate pair answered, or a pair answered and DTLS or SCTP didn't finish), `fingerprint` (the peer's certificate doesn't match), `disconnected` (ICE lost the path after the channel opened and didn't get it back within 10 s), `peer_closed`, `protocol` (bad message flags, or a frame above 512 KiB), `send_queue_full`, `no_candidates` (no usable local address), `internal` (a socket error or a panic) and `local` (`close`).

**Thread.** One thread per `rca-rtc` instance runs every attempt. It waits on all the attempts' sockets and a wake-up handle (kqueue), and on the earliest timer. Calls are non-blocking and may come from any thread: each posts a command to the thread. Rust callers get events on a channel. C callers get them through a callback on the `rca-rtc` thread, which copies what it needs and returns at once.

**Sockets.** Each attempt binds one UDP socket per local address it uses, on a port the system chooses. The socket is bound to that address and to its interface (`IP_BOUND_IF`, `IPV6_BOUND_IF`), so its packets leave through that interface even when another interface has the default route. Its address is a host candidate and the base of the server-reflexive candidate found through it. str0m pairs a received datagram by its destination address and sends from a given source address. With one socket per address, the receiving socket names the destination, and the transmit's source names the socket. One wildcard socket would instead need the destination of every datagram (`IP_RECVDSTADDR`, `IPV6_RECVPKTINFO`) and a source address on every send, and it couldn't pick the interface. A few sockets per attempt are cheap: the daemon keeps at most 8 attempts open. Sockets live as long as their attempt. A network change starts a new attempt rather than rebinding.

**Interfaces.** Used: interfaces that are up, with IPv4 addresses other than loopback and link-local, and IPv6 global unicast and unique local addresses that aren't deprecated. IPv6 link-local addresses are left out, because they need a scope id. Left out by name: tunnels and VPNs (`utun*`, `ipsec*`, `gif*`, `stf*`), peer-to-peer Wi-Fi (`awdl*`, `llw*`), bridges (`bridge*`, for Internet Sharing and virtual machines) and `anpi*`. The configuration can name interfaces to use instead. Order: on iOS, the app passes the interface names in the order `NWPathMonitor` reports them, the one in use first. On the Mac, the interface of the default route comes first. At most 4 addresses are used, at most one per address family per interface, in that order.

**Gathering.** Host candidates are ready at once. STUN server names are resolved at the start of the attempt, on a helper thread because resolution blocks. Then every socket sends a Binding request to every configured server of its address family, all at once, and retransmits after 250 ms, 500 ms and 1 s. The first valid answer on a socket gives its server-reflexive candidate. A valid answer matches a transaction id the gatherer sent, comes from that server's address, and carries `XOR-MAPPED-ADDRESS`; a mapped address equal to the host address adds nothing. Gathering ends when every socket has an answer, or 2 s after `begin`, whichever comes first. Answers to the gatherer's transactions are consumed by it; every other datagram goes to str0m. `ice.c` lists the best server-reflexive candidate of each address family first, then the others by priority, highest first. A sender that must shrink the push therefore drops candidates from the end ([05-protocol](05-protocol.md#signaling-messages)).

**Driving str0m.** Each received datagram is passed to str0m with the receiving socket's address as its destination. Then str0m's output is drained (transmits sent, events handled) until it returns a timeout, before the next datagram or timer is handled. Several inputs without draining in between overflow str0m's DTLS receive queue. A transmit goes out of the socket whose address is its source. Time comes from the monotonic clock.

**Timers.** str0m has no "failed" ICE state, so `rca-rtc` enforces the deadlines itself. They are `open_within` and `expires` above, which implement the 10 s and 60 s rules of [Signaling](#signaling), and the 10 s for a lost path to come back after the channel opened. The channel's keepalive and silence limit run on top, as on the local path ([Limits](#limits)).

**Sending.** `rca-rtc` splits each frame into messages and reassembles received ones ([ICE](#ice)). The send queue holds frames that SCTP hasn't taken yet, and is bounded like the local connection's. SCTP's own buffer is capped too, and the queue moves on when SCTP reports room.

**C ABI.** `rca_rtc_new(config, callback, context)`, `rca_rtc_begin`, `rca_rtc_apply_remote`, `rca_rtc_send`, `rca_rtc_close`, `rca_rtc_set_interfaces` and `rca_rtc_free`, with the API above. `config` is JSON: the STUN servers and the interface settings. An event passed to the callback has the attempt, the kind, a reason code, and bytes that are valid only during the call. Every function catches panics, so a panic closes the attempt with `internal` and never unwinds into Swift. `rca_rtc_free` stops the thread and waits for it, so it must not be called from the callback.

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

A Cloudflare Worker ([ADR-0011](../adr/0011-official-builds-and-push-gateway.md)). It keeps no state except counters for rate limits, and signs what it needs to remember. The official builds use the project's gateway, whose URL is built into the apps. Self-built apps use their own deployment of `gateway/`.

One deployment serves one APNs environment. The project runs a production gateway for release builds and a sandbox gateway for development builds; each build knows which one it uses.

Configuration: the secrets `APNS_KEY_P8`, `APNS_KEY_ID`, `APNS_TEAM_ID` and `GATEWAY_KEY` (an Ed25519 private key that signs bindings); the variables `TOPIC_IOS` (the iOS app's bundle ID), `TOPIC_MAC` (the Mac app's bundle ID) and `APNS_ENVIRONMENT` (`sandbox` or `production`); two rate-limit bindings and a Durable Object for the limits below.

### Bindings

Before anyone can push to an APNs token, the app that owns the token proves it receives pushes there, and gets a **binding** from the gateway:

1. The app sends `POST /v1/bind` with its token, `app` (`ios`, `ios-liveactivity`, `ios-start`, `mac`) and its owner key: the host signing key for the Mac app (the daemon signs for it), the device signing key for the iOS app.
2. Before sending anything, the gateway applies its limits for binding, in a shared counter (a Durable Object keyed by a hash of the environment, topic and token, since Cloudflare's rate-limit binding counts per location and only over short windows): at most 3 unauthenticated challenges per token per hour, and 20 per client IP address (for IPv6, per /64). In front of the counter, a rate-limit binding refuses more than 5 unauthenticated requests a minute from one client address, so that traffic never reaches it. A renewal request signed by the owner of the token's current binding has its own budget, so strangers who know the token can't use up the owner's renewals; the gateway counts each renewal once and refuses it when it comes again while its `t` is fresh. The counter checks that freshness again by its own clock, and keeps its record of a renewal a little past it, so a renewal can't count twice at the end of its window. Then it pushes a challenge to the token as a `background` push (priority 5, nothing visible): `c = HMAC-SHA-256(K_bind, "rca-bind/1" || env || topic || token || app || owner || t)`, with `t` the current Unix time and `K_bind` a secret derived from `GATEWAY_KEY`. The push carries `c` and `t`. It has `apns-expiration: 0`: APNs delivers it now or never and doesn't store it, so a stranger's challenges can't displace a notification that APNs is holding for an offline device (it keeps one per app). The app retries a binding that hasn't completed (step 3).
3. The app sends `POST /v1/bind/confirm` with the same fields, `t`, `c`, and `Sign(owner, "rca-bind-confirm/1" || c)`. The gateway recomputes `c`, checks that `t` is less than 10 minutes old and checks the signature. It returns the binding `{"token", "app", "env", "topic", "owner", "issued", "expires"}`, signed with `GATEWAY_KEY`. Confirming the same challenge again returns an equal binding. Background pushes can be slow, so the app retries a binding that hasn't completed with backoff.

Live Activity tokens (`ios-liveactivity` for one activity, `ios-start` for push-to-start) can't receive a challenge. They are **bearer capabilities**: whoever knows such a token can address that app's Live Activities. The app gets their bindings by naming its own `ios` binding, with a request signed by the same owner; the gateway checks the parent binding and issues a child binding that expires no later than the parent, and that only `liveactivity` pushes of the matching kind (`start` for `ios-start`, `update` and `end` for `ios-liveactivity`) can use. Live Activity content is minimal by design ([ADR-0008](../adr/0008-minimal-live-activity-content.md)), and its buttons act only on data the app has verified ([08-notifications](08-notifications.md#live-activities)).

A binding is valid for 400 days. The Mac app and the iOS app renew it once fewer than 30 days remain: at start, and at least once a day while running. A new token needs a new binding.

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

- `gen` counts the addresses an owner has issued. A receiver keeps, per **slot** (the owner, the binding's `app`, and for Live Activities the activity id), the address with the highest `gen`, and ignores older ones, so a replayed or reordered update can't roll it back. Pairing again doesn't reset this: the host keeps each slot's highest `gen` and `410` marks, and a held address the pairing doesn't renew can't be used any more.
- An address expires no later than its binding. The Mac app's addresses for devices expire after 30 days, which bounds how long a revoked device can still make the Mac app receive pushes. A device's addresses for a host expire after 400 days.
- **Renewal.** An owner issues a new address when its token or binding changes, and when the current one has less than a third of its lifetime left (unless a new one wouldn't last longer, as when the binding ends first). The Mac app also issues new ones when the discovery key is replaced, so `host.address` carries the new key and its epoch to each device until it is acknowledged. It sends the address over a channel (`welcome` for the host, `push.addresses` for the device) or, without a channel, as a quiet sealed push (`host.address`, `push.addresses`). The receiver acknowledges each new address with `address.ack` naming the slot and `gen`, over a channel or as a sealed push, and acknowledges again when it receives a generation it already has, so a lost acknowledgement doesn't stall renewal. The owner keeps the latest generation pending and resends it with backoff over any route that still works (a channel, where it is offered again every 5 minutes, or a push with a valid address for the receiver) until it is acknowledged, also after the address it replaces has expired.
- A `410` from the gateway concerns only the address that request used. The sender stops using that address and waits for a newer one. It keeps the address's `gen`, so the same address arriving again doesn't revive it.
- If both sides' addresses have become unusable, the internet path can't recover by itself. One connection over the local path (Personal Hotspot) exchanges new ones; otherwise the device pairs again ([09-setup-and-operations](09-setup-and-operations.md#failure-behavior)).
- A pairing address (`purpose: "pair"`) lets the device push before it is paired. Its `sender` is a key derived from the ticket secret ([06-security](06-security.md#pairing)), it expires with the ticket, and the gateway allows only `sealed` pushes with it.

### Requests

`POST /v1/push` with a JSON body of at most 8 KiB:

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
| `id` | A random 16-byte id, for the gateway's logs and errors. Recipients rely on the ids inside sealed messages instead, which the gateway can't change |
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
| `sealed`, urgent | Mac app | `alert` push, priority 10, with `content-available: 1` and a fixed text ("A device is connecting"). The Mac app never asks for permission to show notifications, so macOS doesn't display it; the app receives it in `application(_:didReceiveRemoteNotification:)` while it runs. Whether this delivery is prompt and reliable for a menu bar app that isn't frontmost is checked in M5 with the exported app ([Q14](../open-questions.md)); if it isn't, these become `background` pushes |
| `sealed`, urgent | iOS app | `alert` push, priority 10, `mutable-content`, with a fixed text ("Your Mac answered"). The app in the foreground doesn't present it. If the app went to the background meanwhile, the Notification Service Extension replaces the text with "Open rca to connect" |
| `sealed`, not urgent | Mac app or iOS app | `background` push, priority 5, `content-available: 1` |
| `alert` | iOS app | `alert` push with a fixed generic text ("New activity"), `mutable-content`, and the given thread, level and priority. No category: the Notification Service Extension sets it after it has verified the content ([08-notifications](08-notifications.md#actions)) |
| `background` | iOS app | `background` push, priority 5, `content-available: 1` and no other payload (refresh). The app has the Remote notifications background mode |
| `liveactivity` | iOS app's Live Activity tokens | `liveactivity` push to the topic `<TOPIC_IOS>.push-type.liveactivity`, priority 5 or 10 |

The APNs payload carries `"rca": {"v": 1, "f": from, "s": payload}` for `sealed` and `alert`. The exact payloads of each kind, including the fields ActivityKit requires (`timestamp`, `event`, `attributes-type` and the `alert` for `start`, and `input-push-token` where the app wants a token for a remotely started activity), are fixed in the gateway's tests. The sender checks both budgets before sending: the final APNs payload, which the gateway builds the same way for every request of a kind, must fit 4 KB, and the request body 8 KiB. The gateway refuses larger ones with `413`. Messages that can't fit go over a channel instead ([05-protocol](05-protocol.md#signaling-messages)).

Responses: `200 {"ok": true}`; `400` malformed; `403` a signature or a combination doesn't check out; `410 {"error": "Unregistered"}` when APNs reports the token as no longer valid (the sender drops the address; see the address renewal above); `413`; `429` with `Retry-After` when the recipient's limit is reached; `502` when APNs fails.

The rate limit is 30 pushes per minute per token. Cloudflare's rate-limit binding counts per location, so the limit is approximate; APNs throttles excessive pushes to one device on its own as well.

`GET /v1/healthz` answers `ok`.

### Canonical forms

What is signed or MACed, byte for byte. The vectors cover each ([05-protocol](05-protocol.md#test-vectors)).

- **Signed objects.** Bindings, push addresses and push requests travel as `{"body": B, "sig": S}`, where `B` is the base64url text (no padding) of a UTF-8 JSON object and `S` the base64url signature. The signature covers the ASCII bytes of `B` as sent, after a context string: receivers verify before they decode `B`, and never re-encode it. Fields a reader doesn't know are ignored.
- **Keys and tokens in bodies.** Public keys are base64url of the 65-byte SEC1 uncompressed point. APNs tokens are lowercase hex. Times are Unix seconds.
- **Bindings.** `S = Ed25519(GATEWAY_KEY, "rca-binding/1" || B)`. The body is `{"v": 1, "token", "app", "env", "topic", "owner", "issued", "expires"}`, with `issued` the challenge's `t` and `expires = issued + 400 days`, so confirming the same challenge again returns the same bytes. Only the gateway checks this signature; the apps read the body for `expires` and pass the binding on as received.
- **Length-prefixed strings.** `lp(x)` is the length of the UTF-8 bytes of `x` as a 2-byte big-endian number, then the bytes; `u64(t)` is `t` as 8 bytes big-endian.
- **Challenges.** `K_bind = HKDF-SHA-256(salt = "rca-bind-key/1", ikm = the 32-byte Ed25519 seed of GATEWAY_KEY, info = "", 32)`, and `c = HMAC-SHA-256(K_bind, "rca-bind/1" || lp(env) || lp(topic) || lp(token) || lp(app) || lp(owner) || u64(t))`, with `owner` as the base64url text. The challenge push is `{"aps": {"content-available": 1}, "rca": {"v": 1, "bind": {"c": "<base64url>", "t": t}}}`.
- **Bind requests.** `POST /v1/bind` takes `{"token", "app", "owner"}` and answers `202 {"ok": true}` once the challenge is sent. Without a renewal, it answers `202` whatever APNs says about the token, so it can't be used to learn whether a token is valid; only an answer that isn't about the token (an APNs failure, or a refusal of the gateway's own credentials such as `TooManyProviderTokenUpdates`) gives `502`. A renewal adds `"renew": {"binding": {...}, "t": t, "sig": Sign(owner, "rca-bind-renew/1" || lp(binding.sig) || u64(t))}`, with the current binding for the same token, app and owner, and `t` less than 10 minutes old. `POST /v1/bind/confirm` takes `{"token", "app", "owner", "t", "c", "sig"}` with `sig = Sign(owner, "rca-bind-confirm/1" || c)` over the 32 raw bytes of `c`, and answers `200 {"binding": {...}}`.
- **Push addresses.** `S = Sign(owner, "rca-push-address/1" || B)`, with the body shown above (`binding` is the binding object as received).
- **Push requests.** `S = Sign(sender, "rca-push-request/1" || B)`, with the fields in the table above. Absent optional fields are left out, not `null`.
- `Sign` is P-256 ECDSA with SHA-256, 64 bytes `r || s` ([06-security](06-security.md#keys)).

### What the gateway checks, and what it can do

- A push needs a binding, which only the token's app can get, and an address its owner signed for the sender. Knowing a token isn't enough to push to it, and a leaked address is useless without the sender's key.
- The gateway holds the APNs key. Whoever controls it can push anything to any token it has seen, including visible alerts with its own text and Live Activity states, without a binding. It can't read sealed payloads or forge them: they are signed inside by the sender's identity key, and the apps act only on verified content. It can drop, delay or replay pushes. Receivers reject replays by the `id` inside sealed messages, the `attempt` id and `command_id`, and by time windows ([06-security](06-security.md#sealed-messages)).
- Whoever can read a request between a sender and the gateway (which takes access to its TLS connection) can send that push request again until it expires. The gateway keeps no state per push to stop this: receivers drop the repeats as above, and the token's rate limit bounds them. The APNs expiration is the request's `expires`, but at most 600 s ahead and no later than the address and the binding.

## Limits and costs

- Conversations take only direct paths, so their volume costs nothing beyond the owner's own network.
- The gateway handles two pushes per internet connection, and one per notification or Live Activity update, plus a binding now and then. With the daemon's coalescing and limits ([08-notifications](08-notifications.md#rate-limits)), one active user causes at most a few hundred requests a day.
- If the gateway or APNs is down, internet connections and notifications don't work. Local connections do.
- The bind limits stop one client address, not traffic spread over many. Such traffic can make the gateway create a counter, write it and send a silent challenge for each fresh, well-formed token, which costs the deployment's Durable Object and Worker quota (and the challenged apps nothing visible). The answer then is a rate-limiting rule in front of `/v1/bind` at Cloudflare's edge.
