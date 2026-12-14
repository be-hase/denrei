# 05. Protocol

Related ADRs: [0005](../adr/0005-p256-identities-and-e2e.md), [0009](../adr/0009-direct-connections-only.md)

## Layers

```
application messages (JSON)       hello, events, commands, results, chunks
records                           encrypted with the channel keys, sequence-numbered, acknowledged
handshake                         see 06-security
frames                            length-prefixed on a local TCP connection, or WebRTC data channel messages
```

The protocol is defined once, in `protocol/`: JSON Schemas for the messages, and test vectors for the handshake, records and sealed messages. The Rust crate `rca-proto` and the Swift package `RCAKit` both test against these vectors.

Protocol version: `rca/1`. The handshake carries the version. A major mismatch fails the handshake with a message that names the newer side, so the user knows what to update.

## Records

After the handshake, each frame payload is one record:

```
u8   type        0x04
u64  seq         per direction, starting at 0. Also the AES-GCM nonce counter
u64  ack         the next seq expected from the peer: every seq below it was received
...  ciphertext  AES-256-GCM(key_dir, nonce = 4 zero bytes || seq, aad = "rca/1" || channel_id || seq || ack)
```

Integers are big-endian. `ack` is exclusive: `ack = 3` acknowledges seq 0, 1 and 2. A record whose `ack` is above the number of records the receiver has sent is invalid. A record with an empty plaintext carries only its `ack`. A side with nothing to send sends one 1 s after receiving records, or at once when 32 records or 1 MiB are unacknowledged. A channel carries at most 2^32 records and 64 GiB of plaintext per direction; after that a new handshake is required.

- Each side keeps sent records until the peer acknowledges them, up to 8 MiB. Above that it stops reading application input from the peer until acknowledgements come back. Like retransmission, this window arrives with channel resumption (M12); until then a record that can't be sent ends the channel.
- On a transport switch or reconnect with the same channel (channel resumption, see 06), the sender retransmits from the peer's `ack`, reusing the original record bytes. Duplicates (`seq` below the next expected) are dropped; a gap (`seq` above it) is an error that ends the channel. Retransmission arrives with channel resumption (M12); until then a reconnect makes a new channel.
- If the channel can't be resumed (the daemon restarted, or the device was away longer than the resumption window of 10 min), a new handshake creates a new channel. Application-level resume (`hello`) then fills the gap from the event log.
- Each plaintext is one application message (UTF-8 JSON), at most 256 KiB. Larger content uses chunks.

## Application messages

Every message has `t` (type) and optionally `id` (request id, for request–result pairing).

### hello

Device → daemon, first message on every channel:

```json
{
  "t": "hello",
  "app": {"version": "1.0.0", "build": 12},
  "clock": 1765700000123,
  "resume": {"host": 5021, "sessions": {"claude:6f1e...": 812, "codex:019b...": 40}},
  "want": {"history": 200}
}
```

Daemon → device:

```json
{
  "t": "welcome",
  "host": {"name": "my-mac", "version": "0.1.0", "agents": {"claude": "2.1.346", "codex": "0.177.4"},
           "push": {"body": "...", "sig": "..."}},
  "clock": 1765700000456,
  "sessions": [ { "...": "session summary, see session.updated" } ],
  "gaps": {"claude:6f1e...": "truncated"}
}
```

- The daemon computes the clock offset between the device and itself from `clock`, the receive time and the round trip. It uses the offset to correct `sent_at` of later commands for the staleness check ([03-session-lifecycle](03-session-lifecycle.md)).
- `host.push` is the Mac app's current push address for this device (absent while the Mac app has no APNs token). The device keeps the latest one.
- After `welcome`, the daemon sends the events after each `resume` cursor, then live events. For a session the device has no cursor for (a new one, or a fresh install), `want.history` asks for up to that many of its latest events (at most 1000; 0, the default, sends none). If a cursor is older than the retained log, `gaps` says so, and the app shows "earlier history is no longer available".

### Pairing messages

A channel made with the pairing handshake ([06-security](06-security.md#pairing)) carries one exchange instead of `hello`. Device → daemon:

```json
{
  "t": "pair",
  "name": "Alice's iPhone",
  "model": "iPhone18,1",
  "sign_key": "<P-256 public key, uncompressed SEC1, base64url>",
  "box_key": "<P-256 public key, uncompressed SEC1, base64url>",
  "proof": "<Sign(sign_key, \"rca-pair/1\" || TH3), base64url>",
  "push": {"ios": {"body": "...", "sig": "..."}, "ios-liveactivity": {"body": "...", "sig": "..."}}
}
```

`push` holds the device's push addresses ([04-transport](04-transport.md#push-addresses)), with the host signing key as `sender`: one for the app, and one for Live Activity push-to-start when the device has that token. It is empty while the app has no APNs token; the addresses then arrive later over a channel (`push.addresses`).

The daemon checks that the id of `sign_key` is the `device_id` of the handshake and verifies `proof`, then waits for the user to compare the fingerprint words at the Mac (up to 5 min). Daemon → device:

```json
{"t": "paired", "ok": true,
 "host": {"id": "<host_id>", "name": "my-mac", "box_key": "<base64url>",
          "discovery_key": "<32 bytes, base64url>", "push": {"body": "...", "sig": "..."}}}
```

or `{"t": "paired", "ok": false, "message": "…"}`. `discovery_key` lets the device recognize the host on the local network ([04-transport](04-transport.md#discovery)). `push` is the Mac app's push address with the device's signing key as `sender`; it is absent when the Mac app isn't running or has no APNs token, and then arrives later over a channel or as a sealed push. The daemon answers `ok` only after the new device is stored, so the device can connect in device mode at once. Either way the daemon then closes the ticket, which ends the pairing connection. If the daemon cannot send the `ok` answer, it takes the enrollment back (the device's earlier record returns, or the new one is revoked). An answer that was sent but never read leaves the device paired at the Mac; pairing it again replaces the record, and `rca devices revoke` removes it. Enrollments run one at a time. Names are 1 to 64 characters without control characters.

### Events (daemon → device)

All events have `t: "event"`, `s` (session id, or `""` for host-wide), `seq`, `at` (daemon time), `kind` and kind-specific fields.

| kind | Fields |
| --- | --- |
| `session.updated` | `agent`, `cwd`, `label`, `surface` (terminal, desktop, launched), `rc`, `status`, `turn` (idle, running, awaiting_approval, stopping), `synced`, `queue` (count), `launch?` (`attach_hint`: the `claude attach` or `codex resume` command) |
| `session.connected` / `session.disconnected` | `by` (pc or device), `reason`, `last_prompt?`, `last_reply?` |
| `message.user` | `origin` (pc or device), `device?`, `text`, `attachments?` (ids and thumbnails) |
| `message.assistant` | `final` (bool), `markdown` |
| `tool.started` | `tool_use_id?`, `name`, `summary`, `input` (masked; large values replaced), `diff?` (unified, per file), `subagent?` |
| `tool.finished` | `tool_use_id?`, `ok`, `excerpt?`, `image?` (attachment id) |
| `approval.requested` | `n` (seq), `tool`, `summary`, `input`, `diff?`, `command?` (full text for Bash), `options` (allow, allow_session (Claude only), deny), `wait_until`, `displayable` (false if the input was too large or omitted, in which case it must be answered at the PC) |
| `approval.resolved` | `n`, `decision` (allow, allow_session, deny, expired, pc, handed_back), `by?`. `handed_back`: devices can no longer answer it (timeout, rc off, lost hook); the PC decides |
| `turn.updated` | `state`, `gen`, `origin` (pc or device) |
| `prompt.state` | `command_id`, `state` (queued, delivered, discarded, rejected, unknown), `reason?`, `position?` |
| `notice` | `level` (info, warn, error), `code`, `text` |

Text fields are already masked by the daemon ([06-security](06-security.md#masking)).

### Commands (device → daemon)

Every command has `t: "cmd"`, `id`, `command_id` (UUIDv7, the same on every retry), `sent_at` and `op` (the command name from the table below), for example `{"t":"cmd","id":"7","command_id":"0193…","sent_at":1765700000123,"op":"turn.stop","s":"claude:6f1e…"}`. The daemon replies with `{"t":"result","id":..., "ok":true|false, "code"?:..., "data"?:...}`. A repeated `command_id` returns the stored result without running the command again.

| Command | Fields | Notes |
| --- | --- | --- |
| `prompt.send` | `s`, `text`, `attachments?` (ids) | Accepted or rejected per 03. Progress is reported with `prompt.state` |
| `approval.decide` | `s`, `n`, `decision`, `reason?` | Only the latest open approval |
| `turn.stop` | `s` | Two-phase stop |
| `session.rc_off` | `s` | |
| `session.end` | `s` | Launched sessions only: stop, rc off, `claude stop` |
| `session.rename` | `s`, `label` | |
| `launch.candidates` | `agent`, `query?`, `cursor?` | Recent directories: `name`, `path`, `last_used`, `git` (bool) |
| `launch.start` | `agent`, `path`, `worktree?`, `prompt?`, `attachments?` | `path` must be one of the candidates |
| `attach.begin` | `mime`, `bytes`, `sha256`, `name?` | Returns `attachment_id` |
| `attach.chunk` | `attachment_id`, `offset`, `data` (base64, ≤ 128 KiB) | |
| `attach.end` | `attachment_id` | The daemon verifies `sha256` |
| `vocab.get` | `s` or `path` | Words for speech recognition ([07-ios-app](07-ios-app.md#voice-input)) |
| `push.prefs` | per-kind on/off, quiet hours, Live Activity detail level | Stored per device |
| `push.addresses` | `addresses` (as in `pair`) | The device's current push addresses, sent after `welcome` when they changed since the last time this host got them |

### Sealed one-shot messages

Notification actions and Live Activity buttons often can't wait for a channel. They send one **sealed message** to the Mac app as a `sealed` push ([04-transport](04-transport.md#requests), [06-security](06-security.md#sealed-messages)). Its plaintext is `{"t": "cmd", ...}`: one command, as above, with `command_id` and `sent_at`. The daemon handles it like a channel command and reports the result in the event log, and to the device's next channel. Pushes are not acknowledged; the result shows in the app, and for approvals the daemon also replaces the notification ([08-notifications](08-notifications.md#actions)).

Allowed commands in sealed messages: `prompt.send` (without attachments, and at most 2,000 characters so the push fits), `approval.decide`, `turn.stop`.

### Signaling messages

Sealed messages that set up the internet path or carry push addresses, sent as `sealed` pushes ([04-transport](04-transport.md#signaling)):

| `t` | Direction | Fields |
| --- | --- | --- |
| `rtc.offer` | device → host | `attempt` (16 bytes, base64url), `expires` (Unix time), `sdp` (the complete offer, with candidates), `reply` (the device's push address for the answer) |
| `rtc.answer` | host → device | `attempt`, `expires`, `sdp` |
| `rtc.reject` | host → device | `attempt`, `code`: `busy` (too many attempts), `revoked`, `pairing_closed` |
| `pair.offer` | device → host, during pairing | As `rtc.offer`, plus `ticket` (`SHA-256(T)`) and `sign_key`. Sent with the pairing address from the QR code |
| `push.addresses` | device → host | The device's new push addresses, when its token changed |
| `host.address` | host → device | The Mac app's new push address for this device, when its token changed |

The daemon answers an `rtc.offer` only from a paired, non-revoked device, and a `pair.offer` only for the open ticket, at most one per ticket. Both sides drop messages whose `expires` has passed or whose `attempt` they have already seen. The SDP is kept short: one data channel, and at most 8 candidates, preferring host and server-reflexive candidates of the interfaces in use, so the push stays below 4 KB.

## Test vectors

`protocol/vectors/rca-1.json` is built from fixed keys and nonces (each secret is `SHA-256("rca-test-vector/" || label)`), by the `rca-proto` test `vectors`:

- handshake transcripts (device and pairing mode), the derived keys and the fingerprint words
- record encryption in both directions, with acknowledgements
- sealed messages (HPKE base mode, P-256), as ciphertexts to open
- the canonical byte strings that are signed (push addresses, push requests, the local discovery tags) and local frames

ECDSA signatures in the file happen to be deterministic, but implementations may sign with a random nonce: check signatures by verifying them, not by comparing bytes. HPKE encapsulation is randomized, so sealed vectors are opened, not recreated. `RCA_UPDATE_VECTORS=1 cargo test -p rca-proto --test vectors` rewrites the file after a deliberate change.
