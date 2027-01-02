# 05. Protocol

Related ADRs: [0005](../adr/0005-p256-identities-and-e2e.md), [0009](../adr/0009-direct-connections-only.md), [0017](../adr/0017-signaling-through-a-relay.md), [0018](../adr/0018-reaching-a-mac-through-another-mac.md)

This document defines what the daemon and its devices say to each other: the record layer of a channel, the application messages a channel carries, and the sealed one-shot messages that travel through the relay. How bytes get between the two ends is in [04-transport](04-transport.md); the handshake, the keys and the sealed-message construction are in [06-security](06-security.md).

## Layers

| Layer | What it carries | Defined in |
| --- | --- | --- |
| Application messages | One UTF-8 JSON object per record: `hello`, `welcome`, events, commands, results | [Application messages](#application-messages) |
| Records | Application messages encrypted with the channel keys, sequence-numbered and acknowledged | [Records](#records) |
| Handshake | `denrei-hs/1`: creates a channel and its keys; resumption moves a channel to another transport | [06-security](06-security.md#channel-handshake) |
| Frames | On the local path, `u32` length-prefixed frames on a TCP connection; on the internet path, frames split into data channel messages | [04-transport](04-transport.md#framing), [04-transport](04-transport.md#ice) |

The message formats are defined here. The Rust types are in `denrei-proto` (`daemon/crates/denrei-proto/src/lib.rs`; the pairing messages are in `denrei-daemon/src/pairing.rs`), and the device's side of them in `denrei-device`, with the commands as the iPhone app writes them in DenreiKit (`Messages.swift`). What both sides must agree on byte for byte is in `protocol/`: the test vectors `protocol/vectors/denrei-1.json` ([Test vectors](#test-vectors)) and the 256 fingerprint words `protocol/fingerprint-words.txt`, one per byte value, from which both sides build the fingerprint words shown during pairing ([06-security](06-security.md#pairing)). `denrei-proto`, DenreiKit and the gateway's tests check their code against the vectors, and `denrei-app`, which reads for the apps what the Mac says of sessions and launches, does too. DenreiKit has the parts that the iPhone app reads and writes itself.

Protocol identifier: `denrei/1`.

- **Labels.** It labels the record AAD and the key derivation; the handshake transcript is labeled `denrei-hs/1` and resumption `denrei-resume/1`.
- **Version byte.** `m1` and `r1` also carry a version byte, `1`. The daemon refuses any other version with an `abort` whose reason names it and the side to update: "handshake version 2 is newer than this Mac's denrei; update denrei for Mac", or "handshake version 0 is too old for this Mac; update denrei on the device", for `m1`; "unsupported resumption version 2" for `r1`. After the latter the connection stays open for an `m1` ([06-security](06-security.md#channel-resumption)).
- **Revision.** The application messages have a revision of their own, which the two sides compare in `hello` and `welcome` ([Versions and compatibility](#versions-and-compatibility)).

## Records

After the handshake, each frame payload is one record. A record carries one application message, or none (an ack-only record):

```
u8   type        0x04
u64  seq         per direction, starting at 0. Also the AES-GCM nonce counter
u64  ack         the next seq expected from the peer: every seq below it was received
...  ciphertext  AES-256-GCM(key_dir, nonce = 4 zero bytes || seq, aad = "denrei/1" || channel_id || seq || ack)
```

Integers are big-endian. The 17-byte header (type, `seq`, `ack`) is followed by the ciphertext and its 16-byte tag.

| Rule | Value |
| --- | --- |
| `ack` | Exclusive: `ack = 3` acknowledges seq 0, 1 and 2. A record whose `ack` is above the number of records the receiver has sent is invalid |
| Plaintext | One application message (UTF-8 JSON), at most 256 KiB; empty for an ack-only record |
| Records per direction | At most 2^32, which keeps the nonce counter far from wrapping |
| Plaintext per direction | At most 64 GiB (2^32 AES blocks), which keeps AES-GCM's confidentiality bound around 2^-64 per key |
| After either limit | The channel ends; a new handshake is required |

### Acknowledgements

`ack` counts what a side received and opened.

- **Receive queue.** A message a side opens goes, in the same step, to a queue that belongs to the channel and not to the transport. Nothing else reads or changes the channel's receive count in between. So a message once acknowledged isn't lost while the channel lasts, whichever transport ends.
- **Reading.** Each side reads the peer's records off the transport as they arrive, whatever its application is doing. Neither the transport's buffers nor the peer's window wait on the application.
- **Ack-only records.** A side with nothing to send sends an ack-only record 1 s after receiving an application message, or at once when 32 messages or 1 MiB are unacknowledged.
- **Idle channels.** Ack-only records don't call for an acknowledgement themselves. On an idle channel, the keepalive (an empty record after 20 s without sending, [04-transport](04-transport.md#limits)) carries the `ack`.

### Window

The window bounds what a side keeps for retransmission and what it holds for its application.

- **Kept records.** Each side keeps every record it sent, ack-only ones included, until the peer's `ack` covers it.
- **Sending.** An application message is sent only while the kept records and the new one come to at most 8 MiB, counting whole records (17-byte header, plaintext and 16-byte tag). Otherwise the side waits for acknowledgements, reading the peer's records meanwhile.
- **Ack-only allowance.** Ack-only records and keepalives go out whatever the window, up to 64 KiB of them beyond it. A side that would go further isn't being acknowledged: it closes the transport, not the channel, since a resumption sends the kept records again.
- **Receiving.** A side whose received messages waiting for its application come to more than 8 MiB ends the channel.

### Retransmission

When a channel is resumed on another transport ([06-security](06-security.md#channel-resumption)), each side sends again what the peer doesn't have.

- The starting point is the peer's next expected sequence number from the resumption (`next_h` or `next_d`). Each side sends again, in order and byte for byte, the records it still keeps from that number on, then goes on with new ones.
- That number is also an acknowledgement. The side forgets the records below it, which makes room in its window and in the ack-only allowance.
- If its oldest kept record is above that number, the side starts there. The peer acknowledged the records in between on the old transport after it wrote the number, so it has them.
- A record is never sealed twice: a resent record has its original `seq`, `ack` and ciphertext.
- A next expected number above the next `seq` to be sent can't be served. The resumption is refused, and the channel ends.

### Duplicates and gaps

| Received record | What it is | Effect |
| --- | --- | --- |
| `seq` below the next expected | A duplicate: it came on both transports, or again after a resumption | Dropped unread |
| `seq` above the next expected, and it decrypts with that `seq` | A gap: records before it were lost with a transport | Closes the transport, not the channel |
| `seq` above the next expected, and it doesn't decrypt | A record that can't be authenticated | Closes the transport, not the channel |

A closed transport leaves the channel to be resumed, and the resumption sends the missing records again.

If the channel can't be resumed, a new handshake creates a new channel. That happens when the daemon restarted, when the device was away longer than the resumption window of 10 min, or when the device's app was terminated. Application-level resume (`hello`) then fills the gap from the event log.

### Messages too large for a record

No application message is split across records. When the daemon has a message whose JSON exceeds 256 KiB, it sends a stand-in or ends the channel:

| Message | What the daemon does |
| --- | --- |
| An event | Sends `event.omitted` in its place, with the same `s` and `seq`, so the device's sequence has no gap |
| A result | Sends a failed result with code `too_large`, with the same `id` and `command_id` |
| `welcome`, `caught_up` or `host` | Ends the channel: the device can't go on without it |

A received record longer than a 256 KiB plaintext allows is treated as a record that can't be authenticated: it closes the transport ([Duplicates and gaps](#duplicates-and-gaps)).

## Application messages

Every message is a JSON object with `t`, its type. The ones a channel carries:

| `t` | Direction | Purpose |
| --- | --- | --- |
| `hello` | device → daemon | First message of a device channel: the app, its clock, and where to resume ([hello](#hello)) |
| `welcome` | daemon → device | Answer to `hello`: host details, sessions, launches |
| `refused` | daemon → device | Answer to `hello` in place of `welcome`, when the two sides speak no revision in common ([Versions and compatibility](#versions-and-compatibility)) |
| `side.partial` | daemon → device | The answer to a side question so far ([Side chats](#side-chats)) |
| `caught_up` | daemon → device | The replay after `welcome` is complete |
| `host` | daemon → device | Host details that changed while the channel is open |
| `event` | daemon → device | One entry of a session's event log, or of the host-wide log ([Events](#events-daemon--device)) |
| `cmd` | device → daemon | A command ([Commands](#commands-device--daemon)) |
| `result` | daemon → device | The answer to a command ([Results](#results)) |
| `pair`, `pair.confirm` | device → daemon | The device's half of the one exchange on a pairing channel ([Pairing messages](#pairing-messages)) |
| `pair.host`, `paired` | daemon → device | The daemon's half |
| `unpaired`, `unpaired.ack` | both | A device unpairing itself, or told that the Mac removed it ([Unpairing](#unpairing)) |

Sealed messages, which travel through the relay, are in [Sealed one-shot messages](#sealed-one-shot-messages) and [Signaling messages](#signaling-messages).

Times are ms since the Unix epoch unless a field says otherwise. Binary values are base64url without padding, except attachment data and previews, which are standard base64 with padding.

### hello

`hello` is the device's first message on every device channel. It says which events the device already has, so the daemon can send only the rest.

```json
{
  "t": "hello",
  "app": {"version": "1.0.0", "build": 12},
  "clock": 1765700000123,
  "resume": {"host": 5021, "sessions": {"claude:6f1e...": 812, "codex:019b...": 40}},
  "want": {"history": 200},
  "rev": 1, "min_rev": 1
}
```

| Field | Meaning |
| --- | --- |
| `app` | `version` (string) and `build` (integer, optional) of the app |
| `clock` | The device's clock when it sent `hello` |
| `resume` | Cursors: the last `seq` the device has, for the host-wide stream (`host`, optional) and per session (`sessions`). Absent means none |
| `want.history` | For a session the device has no cursor for (a new one, or a fresh install): how many of its latest events to send. At most 1000; 0, the default, sends none. `side.updated` events don't count: those among the ones sent come on top, so side chats don't take the conversation's place. Before them come the `side.updated` events of the last 20 questions asked earlier, each question with all that was said of it by then, but for side chats cleared since |
| `rev`, `min_rev` | The revisions the app speaks: its own, and the oldest it still speaks ([Revisions](#revisions)). Absent means 1 |

Daemon → device:

```json
{
  "t": "welcome",
  "host": {"name": "my-mac", "version": "0.1.0",
           "grant": {"body": "...", "sig": "..."}, "discovery_key": "<32 bytes, base64url>", "discovery_epoch": 1765600000000,
           "enrollment": 1765600000000},
  "clock": 1765700000456,
  "sessions": [ { "...": "session summary, see session.updated" } ],
  "launches": [ { "...": "launch, see launch.updated" } ],
  "gaps": {"claude:6f1e...": "truncated"},
  "rev": 1, "min_rev": 1
}
```

| Field | Meaning |
| --- | --- |
| `host.name`, `host.version` | The host's name and the daemon's version |
| `host.grant` | The device's grant for the relay, issued anew for 90 days ([04-transport](04-transport.md#grants)). Absent while the daemon runs no relay connection (no gateway, or the local network only). The device keeps it if it lasts longer than the one it holds |
| `host.discovery_key`, `host.discovery_epoch` | The current discovery key ([04-transport](04-transport.md#discovery)), which changes when a device is revoked, and its epoch ([Discovery epochs](#discovery-epochs)) |
| `host.enrollment` | The device's current enrollment: its `added_at`, as in the `paired` answer. The device puts it in every sealed message it sends ([Sealed one-shot messages](#sealed-one-shot-messages)), and keeps the one from the latest `welcome` or `paired` |
| `host.internet` | `false` when the Mac uses the local network only (`transport.internet`, [08-setup-and-operations](08-setup-and-operations.md#connecting)); absent otherwise, which means `true`. The device keeps what the latest `welcome` says. While it is false, the device doesn't use its grant: it neither tries the internet path to that Mac nor sends it anything through the relay. The daemon then sends no `host.grant` either |
| `host.hub` | `true` when the Mac relays channels to other Macs on its network ([04-transport](04-transport.md#through-a-hub)); absent otherwise. The device keeps what the latest `welcome` says |
| `host.addrs` | The Mac's own addresses on its local path, `ip:port` or `[ip]:port` with the local path's port: IPv4 first, then IPv6, without loopback, link-local or multicast addresses, at most 8. Absent when the local path is off or there are none. The device keeps what the latest `welcome` says, and links the Mac to a hub with them ([04-transport](04-transport.md#through-a-hub)) |
| `host.side_chat` | True when the Mac answers side questions ([Side chats](#side-chats)). Absent: false |
| `host.prompt_cancel` | True when an instruction that waits in the queue can be cancelled ([prompt.cancel](#promptcancel)). Absent: false |
| `host.notify` | True when the Mac takes notification addresses ([notify.set](#notifyset)). Absent: false, also while it has no way to send any: the internet path is on but no gateway is set |
| `host.hub_notify` | True when a hub passes on notifications of other Macs ([04-transport](04-transport.md#through-a-hub-to-the-gateway)). Absent: false |
| `host.video_bytes` | The most bytes of a video the Mac takes with an instruction ([Attachments](#attachments)). Absent: it takes none |
| `clock` | The daemon's clock |
| `sessions` | A summary of every active session, in the form of `session.updated` (without `t`, `s`, `seq`, `at` and `kind`). A closed session named by a `resume` cursor has no summary here, but its events are still replayed |
| `launches` | The launches that count toward `maxLaunched`: `starting` ones, and `bound` ones whose session is rc on. In the form of `launch.updated` (without `t`, `s`, `seq`, `at` and `kind`). Absent when there are none. A bound session's summary also carries its `launch` |
| `gaps` | Sessions whose cursor can't be served from the log, with the reason; the key `""` stands for the host-wide stream. Absent when there are none |
| `rev`, `min_rev` | The revisions the daemon speaks. The channel speaks the lower of the two `rev`s |

`host.grant`, `host.discovery_key`, `host.discovery_epoch` and `host.enrollment` are sent to paired devices only.

When the `hello`'s revisions don't fit its own, the daemon answers with `refused` instead, and ends the channel ([When the two don't fit](#when-the-two-dont-fit)).

The values of `gaps`:

| Value | Meaning |
| --- | --- |
| `truncated` | The cursor is older than the retained log. The app shows "earlier history is no longer available" |
| `reset` | The cursor is ahead of the log: it belongs to another history, such as a reset database. The daemon replays the session from its start |
| `unavailable` | The log couldn't be read |

**Replay.** After `welcome`, the daemon sends the events after each `resume` cursor (and the `want.history` ones), then `{"t": "caught_up"}`, then live events. Events before `caught_up` are history: they fill the timeline, and the app rebuilds from them what the summary doesn't carry, such as the pending approval, the running tools and the current turn's generation. They don't replace the summary `welcome` gave. Events after it are live.

**Clock offset.** The daemon computes the offset between the device's clock and its own from `clock` and the time it receives the `hello` (its clock minus the device's). A `clock` of 0 or less gives no correction. The offset corrects the `sent_at` of later commands on that channel, for two checks:

- the staleness check, against the time each command was received. "Received" means when the daemon takes the command up: commands on a channel run one at a time, in order, and events wait while one runs. `task.output`, `task.log` and `task.stop`, which wait for the agent, are the exception: they run beside the others, up to 8 at a time, so that a stop never waits behind one, and their results may come after those of later commands;
- the epoch checks ([03-session-lifecycle](03-session-lifecycle.md)).

**Host updates.** While the channel is open, `{"t": "host", "discovery_key": "...", "discovery_epoch": 1765700000000}` carries host details that changed; absent fields are unchanged. The daemon sends it when the discovery key is replaced, at a revocation. The device keeps the key with the highest epoch.

#### Discovery epochs

Each discovery key has an epoch, a positive integer, so that a device can tell a newer key from an older one whatever order messages arrive in.

- **Assignment.** A new key (the first, or one that replaces another at a revocation) gets `max(previous + 1, now)`, with `now` in ms since the Unix epoch. Using the clock keeps a key minted after a restore from a backup above any epoch a device has seen. Epochs only grow, which is one reason the daemon's state is never restored from a backup ([08-setup-and-operations](08-setup-and-operations.md#backups)).
- **Carried together.** Every message that carries `discovery_key` (`welcome`, `host`, the `paired` answer) carries its `discovery_epoch` beside it.
- **Keeping.** A device keeps a key only if its epoch is higher than the one it holds: an equal epoch is the same key, a lower one a key the host has since replaced. So neither a delayed message nor a key-only one read after a newer one can bring an older key back.
- **Invalid values.** A key without a valid epoch is ignored, as an invalid key is. In the `paired` answer, either one missing fails the pairing. A key a device stored without an epoch counts as epoch 0.

### Pairing messages

A channel made with the pairing handshake ([06-security](06-security.md#pairing)) carries one exchange instead of `hello`: the device's keys go to the daemon, both sides confirm the fingerprint words, and the host's details come back once both have. Device → daemon:

```json
{
  "t": "pair",
  "name": "Alice's iPhone",
  "model": "iPhone18,1",
  "sign_key": "<P-256 public key, uncompressed SEC1, base64url>",
  "box_key": "<P-256 public key, uncompressed SEC1, base64url>",
  "proof": "<Sign(sign_key, \"denrei-pair/1\" || TH3), base64url>",
  "rev": 1, "min_rev": 1
}
```

| Field | Meaning |
| --- | --- |
| `name` | The device's name: 1 to 64 characters, without control characters |
| `model` | The hardware model identifier (optional) |
| `sign_key` | The device's signing key. Its id must be the `device_id` of the handshake |
| `box_key` | The device's box key, for sealed messages to it. A valid key other than `sign_key` |
| `proof` | ECDSA signature by `sign_key` over `"denrei-pair/1" || TH3`, binding the keys to this handshake |
| `rev`, `min_rev` | The revisions the app speaks, as in `hello`. Absent means 1 |

`pair` must arrive within 30 s of the pairing channel's creation. Only a channel whose `m3` consumed the ticket gets that far. The daemon checks that the id of `sign_key` is the `device_id` of the handshake and verifies `proof`, then names itself, within about 1 s, with the revisions it speaks:

```json
{"t": "pair.host", "name": "my-mac", "rev": 1, "min_rev": 1}
```

When the request's revisions don't fit its own, the daemon answers `paired` with `ok` false and `code` `outdated` instead of `pair.host`. When the daemon's revisions in `pair.host` don't fit the app's, the app cancels, saying why (below). Either way nothing is stored, and the side that is too old is named ([When the two don't fit](#when-the-two-dont-fit)).

At the same moment the Mac shows the device and the words. `pair.host` is the daemon's first message on the channel, so during pairing the device takes it as the sign that this path won the ticket, and only then closes its attempts on the other path ([04-transport](04-transport.md#signaling)). The device shows the name with the words, and warns of a namesake before its user confirms ([06-security](06-security.md#pairing)).

**Confirmations.** The device sends its user's decision: Words match, or a cancel (also after Words match, while no answer has come, and before `pair.host` once its request has gone out, when its user gives up while waiting for it):

```json
{"t": "pair.confirm", "ok": true}
```

A cancel because the host's revisions in `pair.host` don't fit the app's carries `code` `outdated` and, in `detail`, the [text code](#text-codes) of the side that is too old, `mac_too_old` or `app_too_old`:

```json
{"t": "pair.confirm", "ok": false, "code": "outdated", "detail": {"code": "mac_too_old"}}
```

The daemon then ends the pairing as for any cancel, and its pairing window shows that text in place of "Cancelled on the device." A daemon that doesn't know these fields, or a code or side it doesn't know, takes it as a plain cancel.

The Mac's user confirms or cancels at the Mac. The daemon answers once both have confirmed, in either order, and within 5 minutes of the request. Until the device has confirmed, a confirmation at the Mac can still be taken back by a cancel there. The attempt ends, with nothing stored on either side, when:

- the device sends `{"t": "pair.confirm", "ok": false}`, or anything other than a confirmation;
- the Mac cancels, or its pairing window (or `denrei pair`) goes away;
- the device's connection ends;
- the 5 minutes pass.

Daemon → device:

```json
{"t": "paired", "ok": true,
 "host": {"id": "<host_id>", "name": "my-mac", "box_key": "<base64url>",
          "discovery_key": "<32 bytes, base64url>", "discovery_epoch": 1765600000000, "grant": {"body": "...", "sig": "..."},
          "enrollment": 1765600000000},
 "rev": 1, "min_rev": 1}
```

or `{"t": "paired", "ok": false, "code": "cancelled", "message": "…"}`. `code` is `cancelled` when either side cancelled (or the Mac's window went away), `expired` when the 5 minutes passed, `outdated` when the two sides speak no revision in common (the request didn't fit, or the device cancelled for `pair.host`), and absent for other failures; `message` says what happened, in English, and `detail` says it by code ([Text codes](#text-codes)).

| Field of `host` | Meaning |
| --- | --- |
| `id`, `name` | The host id and the host's name |
| `box_key` | The host's box key, for sealed messages to the host |
| `discovery_key`, `discovery_epoch` | Lets the device recognize the host on the local network ([04-transport](04-transport.md#discovery)), and the key's epoch ([Discovery epochs](#discovery-epochs)). Either one missing fails the pairing |
| `grant` | The device's grant for the relay, with the device's signing key as `sender` ([04-transport](04-transport.md#grants)). Absent while the daemon runs no relay connection; it then arrives in a later `welcome` |
| `enrollment` | The new enrollment's `added_at`. The device stores it and puts it in its sealed messages. A device without one sends no sealed message until a `welcome` gives it one |

The device takes an `ok` answer only after its own user confirmed: a `paired` that comes before is a failure.

**Storing the enrollment.** The daemon answers `ok` only after the new device is stored, so the device can connect in device mode at once. Either way, the daemon then closes the ticket, which ends the pairing connection.

- If the daemon can't write the whole `ok` answer within 20 s, it takes the enrollment back: the device's earlier record returns, or the new one is revoked.
- Until the answer is written, the new device can't connect and can't be revoked.
- An enrollment left unanswered by a crash is taken back when the daemon starts, unless the device has connected since, which shows it got the answer.
- An enrollment that can't be taken back cuts the device off, and is taken back at the next pairing or start.
- **Crossing a cancel.** The device's cancel may cross the daemon's `ok` (the Mac confirmed as the device's user cancelled). The device then waits up to 20 s for that answer, and when it comes, unpairs itself ([Unpairing](#unpairing)), so the Mac drops the enrollment too. It does the same when it can't store a host it was paired with, unless it still holds an earlier pairing with that host: it then keeps that one, and takes the new enrollment and its grant from the next `welcome`, which names them.
- An answer that was written but never read leaves the device paired at the Mac. Pairing it again replaces the record, and `denrei devices revoke` removes it.

Each enrollment of a device gets a later `added_at` than the one before, and a channel serves only the enrollment it was opened with. Enrollments run one at a time.

### Unpairing

Either side can end a pairing, and the other side is told ([06-security](06-security.md#unpairing)).

**The device unpairs itself** (**Forget** on the phone) with `{"t": "unpaired"}` on its channel. The daemon revokes the enrollment the channel serves, exactly as `denrei devices revoke` does, answers `{"t": "unpaired.ack", "enrollment": 1765600000000}`, and ends the channel (it waits up to 3 s for the device to acknowledge that record). Without a channel the device sends `unpaired` through the relay, and opens a channel on the local path only to send it:

- **Through the relay.** While the device holds a usable grant from the host, it sends a sealed `unpaired` naming the enrollment ([Signaling messages](#signaling-messages)). The daemon revokes that enrollment and replies with a sealed `unpaired.ack` naming it. A reply `unpaired` for the enrollment (the Mac removed the device already) settles it too. The device sends no `unpaired.ack` through the relay.

- **A channel only to unpair.** The device has already dropped the host from its list, but keeps what finds it (the discovery key and the last address) with the pending unpairing. When it finds the host on the local network, it runs the device handshake with its own key, sends `hello`, and once the `welcome` is in sends `unpaired` as the first message of its own, then waits up to 5 s for `unpaired.ack` naming the enrollment it holds; whatever else comes meanwhile (events, `caught_up`) is ignored. To the daemon this is an ordinary channel of the device, and `unpaired` on it is handled as above.
- It sends nothing when the `welcome` names another enrollment than the one it holds: that is a later pairing, not this one's to end. The Mac holds the forgotten one no more, and the pending unpairing ends. So does an `unpaired` from the daemon in place of the `welcome` (the Mac removed the device too), which the device acknowledges as usual.
- A cleartext refusal, no answer, or a Mac it can't find settles nothing: the device tries again later ([06-security](06-security.md#unpairing)).
- Not over the internet path: where the relay reaches the Mac, `unpaired` itself goes through it.

**The Mac removed the device.** A device whose latest enrollment was revoked can still finish the device handshake: the daemon takes M3 signed with the revoked key, and sends, as the first message instead of an answer to `hello`:

```json
{"t": "unpaired", "enrollment": 1765600000000}
```

The device checks `enrollment` against the one it holds for the host, removes the host, and answers `{"t": "unpaired.ack", "enrollment": 1765600000000}`. The daemon waits up to 5 s for it, then ends the connection; a device that was never paired, or whose record is gone, still gets the cleartext abort "this device is not paired". A device that sends anything else through the relay for that enrollment gets the reply `unpaired` naming it ([Sealed one-shot messages](#sealed-one-shot-messages)), and removes the host in the same way, without an answer.

### Events (daemon → device)

An event is one entry of an event log: a session's, or the host-wide one. Devices build their timelines and session state from events, and resume by `seq`.

Every event has `t: "event"`, `s` (the session id, or `""` for host-wide events), `seq` (per stream, increasing), `at` (daemon time), `kind` and the fields of its kind. A field marked `?` is optional.

| kind | Fields |
| --- | --- |
| `session.updated` | `id`, `agent` (claude, codex), `cwd`, `label?`, `title?` (the agent's name for the conversation, at most 80 characters: devices show `label`, else `title`, else the last component of `cwd`; [02-agent-adapters](02-agent-adapters.md#titles)), `surface` (terminal, desktop, launched), `rc` (bool), `status` (active, closed), `turn` (idle, running, awaiting_approval, stopping), `turn_gen` (the turn's generation, as in `turn.updated`), `aside?` (true while `turn` only shows that a background subagent asks for something, [03](03-session-lifecycle.md#a-background-subagents-work): no turn runs, and an app offers no stop), `turn_at_mac?` (true while the turn that runs was started at the Mac), `synced` (bool), `queue` (instructions waiting for delivery), `last_seq` (the session's highest event `seq`), `launch?` (launched sessions: `id`, the launch id; `attach_hint?`, the command that continues the session at the PC: `claude --resume <id>` (only while `held` is `released`: absent while the daemon's process, or one left from before it restarted, runs the conversation, and while it is open at the Mac, so that an app shows no command then) or `codex resume <thread id>`; `settings?`, as in `launch.updated`; `model?`, the id of the model that replies: the one the daemon's process or thread runs with, or for Claude Code, the one the last reply came from, wherever it was written; `effort?` and `mode?`, the effort and permission mode it runs with, or last ran with here (absent while something at the Mac has it); `settings` may name none of them ([02-agent-adapters](02-agent-adapters.md#models)); `restarting?` and `restart_reason?` (`compact`), which the daemon doesn't set and an app shows while set ([07-ios-app](07-ios-app.md)); `held?`, Claude Code: where the conversation is, `daemon` (the daemon's process runs it), `releasing` (the daemon let go of its process, which hasn't exited yet), `released` (no process runs it; the next instruction starts one), `mac` (something at the Mac has it; instructions wait) or `leftover` (a process the daemon ran before it restarted may still run it, and couldn't be ended; instructions are refused, `leftover_running`), [02-agent-adapters](02-agent-adapters.md#where-a-claude-code-conversation-is); `mac?`, while `held` is `mac`, or while another Codex has a Codex thread: what has it there ([below](#who-has-it-at-the-mac)); `archived?`, `true` while its Codex thread is archived and the daemon hasn't it open)), `background?` (the background tasks a turn left running, each with `id`, `kind` (`shell`, `subagent`, `schedule` for a prompt scheduled in a session the daemon runs, which is its `description`, or another the agent names), `description?`, `agent_type?` and `by?` (as in [`tasks.list`](#background-tasks)); for Claude Code, while one of kind `subagent` runs, the agent goes on by itself when it finishes, and an instruction sent meanwhile waits for that turn to end), `subagents?` (the subagents running now, oldest first: `id`, `agent_type?`). Both lists are absent when empty and while rc is off ([02-agent-adapters](02-agent-adapters.md#subagents-and-background-tasks)) |
| `session.connected` | `by` (pc or device), `last_prompt?`, `last_reply?` |
| `session.disconnected` | `by` (pc or device), `reason`, `detail?` ([Text codes](#text-codes)) |
| `message.user` | `origin` (pc or device), `device?`, `command_id?` (a device's instruction: the `command_id` of its `prompt.send` or `launch.start`, which its `prompt.state` events name), `text`, `attachments?` (images sent with a device's instruction: a list of [attachment objects](#attachment-object)), `command?` (the slash command a device's instruction named, `name` and `args?`: `text` is what the agent got, [Slash commands](#slash-commands)) |
| `message.assistant` | `final` (bool: it is the turn's reply; what a turn that failed ended with, such as an API error, isn't), `markdown`, `files?` (the pages and images on the Mac that the text names, [Files a reply names](#files-a-reply-names)) |
| `tool.started` | `tool_use_id?`, `name`, `summary`, `input` (masked; large values replaced), `diff?` (unified, per file), `diff_detail?` (as in [approval.requested](#approvalrequested)), `subagent?` (true for a subagent's tool; absent when false) |
| `tool.finished` | `tool_use_id?`, `ok`, `excerpt?`, `image?` (an image the tool read or returned, as an [attachment object](#attachment-object)), `lost?` (`true`, with `ok` false: how it went isn't known, for a call at the Mac whose result was never read, or a subagent's that was over without one) |
| `approval.requested` | See [approval.requested](#approvalrequested) |
| `approval.resolved` | `n`, `decision`, `by?`. See [approval.resolved](#approvalresolved) |
| `turn.updated` | `state` (as `turn` above), `gen`, `origin` (pc or device) |
| `prompt.state` | `command_id`, `state`, `reason?`, `detail?` (what `reason` says, [Text codes](#text-codes)), `position?`, `text?`, `partial?`, `images?`, `command?`. See [prompt.state](#promptstate) |
| `notice` | `level` (info, warn, error), `code`, `text`, `detail?` (what `text` says, [Text codes](#text-codes); absent for the agent's own words), `launch?` (the launch id, in `launch.*` notices), `command_id?` (of the `session.command`, in `command.failed`) |
| `launch.updated` | Host-wide (`s` is `""`). `launch` (the id), `agent`, `path`, `worktree` (bool), `state`, `device` (the name of the device that asked for it, stored with the launch: the same in every `launch.updated` of it, replays included), `command_id` (of the `launch.start` that asked for it), `session?` (once bound: the session id), `reason?` (failed or cancelled), `detail?` (what `reason` says, [Text codes](#text-codes)), `attach_hint?`, `settings?` (`model?`, `effort?`, `mode?`: what the launch runs with; absent when all are the agent's defaults) ([Launching](#launching)) |
| `command.output` | `command_id` (of the `session.command`), `name`, `args?` (the command's arguments, absent when it had none), `text`, `format?` (what `text` is: absent for Markdown, `diff` for a unified diff): what a command the daemon ran said ([Slash commands](#slash-commands)) |
| `side.updated` | `side`, `command_id`, `state` (asking, answered, failed, cancelled, cleared), `question?`, `answer?`, `reason?`, `detail?`: how a question of a side chat stands ([Side chats](#side-chats)) |
| `event.omitted` | `original` (the kind of the event). Stands in for an event too large for one record, so the sequence has no gap ([Messages too large for a record](#messages-too-large-for-a-record)) |

#### Who has it at the Mac

`mac`, in a session's `launch` while `held` is `mac` and in a conversation of `launch.history` with `at_mac`, says what has a Claude Code conversation at the Mac ([02-agent-adapters](02-agent-adapters.md#who-has-it-at-the-mac)). A Codex session's `launch`, which has no `held`, has it while another Codex than the one Denrei shares has the thread ([02-agent-adapters](02-agent-adapters.md#held-by-another-codex)). An older daemon doesn't send it.

```json
{"place": "terminal", "state": "busy", "since": 1765700000000, "take_over": true, "hold": "q3ZkX0pXb1mY2tq0b1cJ5g"}
```

- `place`: `terminal`, `claude_app` (the Claude desktop app), `other` (an editor, a program that uses the Agent SDK) or `unknown`. For Codex, `codex_app` (an app with a Codex of its own) or `codex` (another Codex).
- `state`: `idle`, `busy` (a turn runs), `waiting` (a turn waits for the user there), `background` (something it started runs there, or is scheduled), `suspended` (Ctrl-Z in a terminal) or `unknown`. `since?`: since when (ms since the Unix epoch), for Claude Code. The session's own `turn` stays `idle`: a device shows a turn there by this.
- `take_over?`: `true` when the daemon can close it for a device ([session.take_over](#sessiontake_over)). In `launch.history`, not for a conversation Denrei has open: that one goes on in its session. `hold?` then names the process: opaque, and good until the daemon restarts.
- `app?`, with `codex_app`: the app's name (`ChatGPT`).
- `copy?`: `true` when a device can go on in a copy of the conversation ([Copying](#copying)).
- `scheduled?`: `true` for a `terminal`, `idle`, with something scheduled in it (`/loop`). Closed for a device, it runs again from the device's next instruction on.
- `read?`, in `launch.history`, Claude Code: `true` when a device can open the conversation as the Mac has it (`launch.start` with `read`). Not for one Denrei has open.
- `remote?`: `true` when it is also connected to the Claude app's Remote Control.
- `when_idle?`, `closing?`, in a session's `launch`: `true` while it is to be closed once it is idle, and while it is being closed.

A value a device doesn't know reads as `unknown`.

Text fields are already masked by the daemon ([06-security](06-security.md#masking)). What the daemon writes for the user comes with its code ([Text codes](#text-codes)).

#### approval.requested

An approval request asks a device to allow or deny one tool call. Its fields:

| Field | Meaning |
| --- | --- |
| `n` | The request's number in the session (its seq among approvals). Decisions name it |
| `tool`, `summary` | The tool's name and a one-line summary |
| `input` | The tool's input, masked |
| `command?` | The full command text, for Bash |
| `cwd?` | The directory the tool would run in, when the agent sends it. The app points out one outside the session's `cwd` |
| `diff?` | The diff of a file edit |
| `diff_partial?` | True when `diff` stands for a diff not shown, so what the tool changes is not all shown. That is the case when the diff is too large to show or isn't available: an edit (`Write` and `NotebookEdit` included) of a file the daemon didn't read, one whose diff it couldn't compute, one that changes a line holding masked text, or a Codex patch that masking changes |
| `diff_detail?` | With `diff_partial` for a diff too large or not available: what the diff says instead, as a [text code](#text-codes) (`diff_too_large`, `diff_unread` or `diff_unavailable`) |
| `session_rules?` | Claude only: the permission rules an `allow_session` decision adds for the session, from the agent's suggestions with `destination: session`, masked like `input`. Absent when there are none; `allow_session` then allows once, and the apps don't offer it |
| `session_rules_partial?` | True when masking changed `session_rules`, so what `allow_session` adds is not all shown |
| `options` | The decisions a device may send: `allow`, `allow_session` (Claude only), `deny` |
| `wait_until` | When the daemon stops waiting for a device: the request is then denied, or, in a turn a terminal started on a Codex thread, left to the terminal |
| `displayable` | True. False from a daemon up to 0.1.4 whose request must be answered at the PC, its input too large or omitted |
| `digest` | Binds a decision to what was shown (below) |

**Digest.** `digest` is the SHA-256, base64url, of the canonical JSON of what the request shows:

- the full masked `input`;
- or, with `session_rules` or for a file edit, the object `{"input": …, "session_rules": …, "base": …}`, holding only those of `session_rules` and `base` that apply.

`base` stands for the state of the files the edit changes as the daemon read them for the diff: their bytes and where they are, links resolved. For a file to be created, it is the nearest directory above it that exists, with its identity. The daemon keeps that state, keyed with a secret of the daemon's run, so the digest tells nothing about the files.

Canonical JSON has object keys sorted by their UTF-8 bytes and no whitespace, as `serde_json` writes it. Devices treat the digest as opaque and send it back as it is.

#### approval.resolved

`decision` says how a request ended:

| `decision` | Meaning |
| --- | --- |
| `allow`, `allow_session`, `deny` | Decided from a device; `by` names it |
| `expired` | The request went away without a decision: nobody answered in time, the turn or the session ended, rc went off, the agent took it back, or the daemon restarted |
| `pc` | Decided at the PC: on a Codex thread, answered at the Mac first, while it waited for a device, or before a device's decision that a later `approval.resolved` corrects |
| `handed_back` | A Codex allow withheld by the daemon's last check. From a daemon up to 0.1.4, that devices can no longer answer it, and the PC decides |

A Codex allow is resolved only after the daemon's final check of the session and the turn, so its `approval.decide` result can come before the `approval.resolved`. A request can be resolved twice: a decision is corrected to `expired` when it didn't reach the agent, or, for a thread the daemon runs, when it isn't known to be the answer that counted, and to `pc` when the Mac's answer counted.

#### prompt.state

`prompt.state` reports what became of an instruction a device sent, under the `command_id` of its `prompt.send` (or `launch.start`). The states are those of [03-session-lifecycle](03-session-lifecycle.md#instruction-device--agent), with two more for delivery that isn't confirmed yet:

| `state` | Meaning |
| --- | --- |
| `queued` | Accepted and waiting; `position` is its place in the queue. The first one has the instruction itself: `text` (masked, and shortened as `message.user`'s; `partial` when either changed it, so that it isn't sent again as it is), `images` (how many go with it) and `command` (as in `message.user`), so that a device that didn't send it, or was started again since, shows it, and can send it again if it is dropped. `/compact` has none |
| `sent` | Codex: its `turn/start` sent, and not answered yet ([02](02-agent-adapters.md#codex-1)). Claude Code: taken for its process, still to be written to its input ([02](02-agent-adapters.md#claude-code-1)). `delivered` follows |
| `delivered` | Codex: answered with the turn it runs in. Claude Code: written to its process's input |
| `discarded` | Dropped after acceptance: cancelled (`cancelled`), a stop, rc off, end, a daemon restart, the revocation of the device that sent it, or (for a reply) a turn started at the PC. `reason` says why |
| `rejected` | Not accepted (the result's code is the reason), or dropped later; `reason` says why. With the code `attachment_gone` ("an image of it is no longer kept"), an image of a queued instruction is no longer kept when its turn to be delivered comes: the instruction is dropped, never delivered without its images ([Attachments](#attachments)) |
| `unknown` | Handed over, but there is no sign that the agent received it |

The instruction's `message.user` comes right after its `sent` (from a daemon up to 0.1.4, `delivered` for Claude Code), with the same `command_id`; later states of it (`delivered` after `sent`, `discarded`, `unknown`) name it too.

### Commands (device → daemon)

A command asks the daemon to act or to answer. Each one gets exactly one [result](#results).

```json
{"t": "cmd", "id": "7", "command_id": "0193…", "sent_at": 1765700000123, "op": "turn.stop", "s": "claude:6f1e…", "gen": 41}
```

| Field | Meaning |
| --- | --- |
| `id` | Optional. Pairs one attempt with its result on a channel, which echoes it. Ignored in sealed messages. At most 64 characters |
| `command_id` | A UUIDv7, the same on every retry of the command. At most 64 characters |
| `sent_at` | The device's clock when the user acted |
| `op` | The command, from the table below; its fields sit beside `op` |

**De-duplication.** A repeated `command_id` returns the stored result without running the command again. Results are stored for 7 days.

- A `command_id` belongs to the device (or local client) that first sent it. The same id from another sender is refused with `bad_request`, without running the command and without the first sender's result.
- `launch.models`, `launch.defaults`, `commands.list`, `tasks.list`, `task.output`, `task.log`, `task.stop`, `attach.chunk`, `attach.end`, `attach.discard`, `attach.get`, `file.get`, `vocab.get`, `host.usage` and `notify.set` aren't stored when sent over a channel, and a repeat runs again (in a sealed message they are refused, and the refusal is stored as any result). They change nothing that a second run would change twice, and their results carry or follow data.

| Command | Fields | Notes |
| --- | --- | --- |
| `prompt.send` | `s`, `text`, `attachments?` (ids), `epoch?`, `after_seq?`, `command?` | An instruction for the session. Accepted or rejected as [03](03-session-lifecycle.md#ordering-and-freshness) describes; progress follows as `prompt.state`. See [prompt.send](#promptsend) |
| `prompt.cancel` | `s`, `prompt` | Takes an instruction out of the queue. See [prompt.cancel](#promptcancel) |
| `approval.decide` | `s`, `n`, `decision` (allow, allow_session, deny), `reason?`, `digest?` | Answers the session's latest open approval. See [approval.decide](#approvaldecide) |
| `turn.stop` | `s`, `gen?` | Two-phase stop of the current turn. With `gen`: `old_turn` when that isn't the current turn; when it is but nothing is running, the result is ok ("nothing is running") and queued input is left alone. So it is while the turn is `aside`, with or without `gen`. An app sends the generation it shows as Stop is tapped, so a turn that began meanwhile isn't stopped. `gen` is required in sealed messages |
| `session.rc_off` | `s` | Ends the session, as `session.end` does for one the daemon runs. Older apps send it (their Disconnect), and an app sends it for a session of a terminal, which a daemon up to 0.1.4 has |
| `session.end` | `s` or `launch` | Ends a launched session or a launch ([Launching](#launching)). Refused for other sessions (`not_launched`) |
| `session.rename` | `s`, `label` | Sets the session's label, trimmed and cut to 64 characters; an empty label clears it |
| `session.close` | `s` | Takes an ended session off the list: it closes, and nothing stops. See [session.close](#sessionclose) |
| `session.release` | `s`, `interrupt?` | Has the daemon let go of a launched Claude Code conversation it runs, to go on at the Mac. See [session.release](#sessionrelease) |
| `session.unarchive` | `s` | Takes a launched session's Codex thread out of the archive ([session.unarchive](#sessionunarchive)) |
| `session.take_over` | `s`, `hold`, `interrupt?`, `when_idle?` | Closes the terminal at the Mac that has a launched Claude Code conversation, to go on from the device. See [session.take_over](#sessiontake_over) |
| `commands.list` | `s` | The slash commands the session offers. Returns `data.commands` ([Slash commands](#slash-commands)) |
| `session.command` | `s`, `name`, `args?` | Runs a built-in the daemon runs: `context`, `usage`, `btw`, `diff`, `compact`, `review` ([Slash commands](#slash-commands)) |
| `side.ask` | `s`, `side`, `text` | Asks in a side chat of the session ([Side chats](#side-chats)) |
| `side.cancel` | `s`, `side`, `asked` | Gives up a question of the side chat that is on its way |
| `side.clear` | `s`, `side` | Forgets the side chat |
| `tasks.list` | `s` | What runs in the background of the session, what is scheduled, and what has ended. Returns `data.tasks` ([Background tasks](#background-tasks)) |
| `task.output` | `s`, `task` | The end of what a task wrote ([Background tasks](#background-tasks)) |
| `task.log` | `s`, `task`, `after?`, `before?` | What a subagent was told, did and said, page by page ([Background tasks](#background-tasks)) |
| `task.stop` | `s`, `task?`, `mac?` | Ends a task, or all of the session's ([Background tasks](#background-tasks)) |
| `schedule.cancel` | `s`, `task` | Cancels a schedule ([Background tasks](#background-tasks)) |
| `launch.candidates` | `agent`, `query?`, `cursor?` | Recent directories ([Launching](#launching)) |
| `launch.models` | `agent` | The agent's models, as it lists them (for Claude Code, or the daemon's list when it can't be read). For the model and effort pickers. Returns `data.models` ([Models](#models)) |
| `launch.defaults` | `agent`, `path?` | What the agent runs with in a candidate directory, or wherever, when nothing is chosen. Returns `data.defaults` ([Defaults](#defaults)) |
| `launch.history` | `agent`, `path`, `cursor?` | The agent's past conversations in a candidate directory ([Past conversations](#past-conversations)) |
| `launch.start` | `agent`, `path`, `worktree?`, `prompt?`, `attachments?`, `model?`, `effort?`, `mode?`, `resume?`, `take_over?`, `copy?`, `read?` | `path` must be one of the candidates; `resume` names a conversation to go on with, `take_over` closes the terminal at the Mac that has it first, `copy` goes on in a copy of it, and `read` opens it as the Mac has it. Returns `data.launch` ([Launching](#launching)) |
| `launch.settings` | `s`, `model?`, `effort?`, `mode?`, `keep?` | Changes a launched session's settings, at any time; what is left out goes back to the default ([Launching](#launching)) |
| `attach.begin` | `mime`, `bytes`, `sha256` | Starts or resumes an upload. Returns `data.attachment_id` and `data.received` ([Attachments](#attachments)) |
| `attach.chunk` | `attachment_id`, `offset`, `data` (base64 of 1 to 131,072 bytes) | Returns `data.received` |
| `attach.end` | `attachment_id` | The daemon verifies `sha256` and the image. Returns `data.attachment` (an [attachment object](#attachment-object)) |
| `attach.discard` | `attachment_id` | Drops an upload of this device that no instruction or launch has used: its record and file go, and it no longer counts toward the limits. An unknown id (also one already discarded, or another device's) is ok too; a used one is `bad_attachment` |
| `attach.get` | `attachment_id`, `offset?` | Up to 131,072 bytes of an attachment from `offset` (default 0) |
| `file.get` | `s`, `seq`, `path`, `asset?`, `offset?` | Up to 131,072 bytes of a file that a reply names, or of one its page needs, from `offset` (default 0) ([Files a reply names](#files-a-reply-names)) |
| `vocab.get` | `s` or `path` | Words for speech recognition ([Vocabulary](#vocabulary)) |
| `host.usage` | | How much of the Mac's CPU, memory and disk is in use, and its battery's charge ([host.usage](#hostusage)) |
| `notify.set` | `on`, `address?`, `key?`, `hubs?` | Which notifications this device wants, and where they go ([notify.set](#notifyset)) |

#### session.close

An ended session (rc off) stays on devices' lists until it is idle for `offSessionCloseAfter`, or a device closes it with `session.close`:

- It is taken while the session is rc off, whatever turn it still shows (a turn the daemon saw start and never saw end, its process gone). The session then closes: the turn counts as ended, its approvals expire, and devices get its `session.updated` with `status: closed`. It stops nothing and changes nothing of the agent's conversation.
- Refused: an unknown session (`no_session`); one that is rc on (`rc_on`); a close sent before the session was last opened (rc on, a resume), as a retry from before it may be (`old_epoch`); one with a launch still `starting` or `bound`, which `session.end` ends (`launch_active`); one with a stop of Denrei's still under way, of its turn or of its launch's process (End's stop, until it is reported: should it fail, End is tried again from the session) (`busy`).
- A session already closed answers ok ("already closed").
- A launch that resumes its conversation opens it again ([03](03-session-lifecycle.md#transitions)).
- Channel only. An older daemon answers `unsupported`.

#### session.unarchive

Takes the Codex thread of a launched session out of the archive (`launch.archived`), so that it goes on. The result comes once Codex has done it, and the session's summary no longer says `archived`; one that isn't archived any more is `ok` too. `not_launched` for a session that has no such thread, `unavailable` (`codex_not_unarchived`) when Codex refuses or doesn't answer.

#### session.take_over

Goes on from the device with a conversation that a terminal at the Mac has open (`launch.held` `mac`, with `mac.take_over`): the daemon closes Claude Code there ([02-agent-adapters](02-agent-adapters.md#closing-a-terminal-for-a-device)), and delivers what is queued.

- `hold`: the process the user was shown, from the session's `launch.mac`. No other is ever closed.
- `interrupt: true`: also while it isn't idle. What runs there is stopped.
- `when_idle: true`: once it is idle. `when_idle: false` takes that back ("cancelled"), while it still waits.

| Answer | `code` | Text code |
| --- | --- | --- |
| It is being closed. `launch.mac.closing` is set until that is over | ok | `taking_over` |
| It will be once it is idle. `launch.mac.when_idle` is set until then | ok | `take_over_when_idle` |
| Nothing at the Mac has the conversation | ok | `taken_over` |
| It isn't idle, and neither `interrupt` nor `when_idle` was given | `busy` | `mac_working` |
| Another process than `hold` has it | `busy` | `mac_changed` |
| Taken back, but it is being closed already, or was | `busy` | `take_over_too_late` |
| It is suspended (Ctrl-Z) | `busy` | `mac_suspended` |
| The daemon can't close what has it | `not_allowed` | `mac_not_closable` |

The refusals but the usual ones (`no_session`, `not_launched`, those of a session that isn't rc on, or of a stale command) carry what has the conversation now, `data.mac`. The answer goes by what the daemon last saw; closing it is checked again and takes up to 5 seconds, so what goes wrong then comes as a `session.take_over_failed` notice. Channel only, from paired devices. An older daemon answers `unsupported`, and sends no `mac.take_over`, so a device doesn't offer it.

#### session.release

The daemon runs a launched Claude Code conversation in a process of its own ([02-agent-adapters](02-agent-adapters.md#where-a-claude-code-conversation-is)). `session.release` has it let go of the conversation, so that the user can go on with it at the Mac (`claude --resume <id>`) without two processes writing to it:

- The conversation is free only once the process has exited. Until then no answer gives the command for the Mac, and the session's `launch` has no `attach_hint`, so that no device has the user open it while the daemon's process still writes to it.
- Idle: the process's input closes at once. The result is ok with "Denrei is letting go of the conversation; continue it at the Mac once it says it has" (code `releasing`) and `data.held` `releasing`.
- During a turn: the process goes when the turn ends ("Denrei lets go of the conversation when this turn ends; continue it at the Mac once it says it has", `release_after_turn`, `data.held` `daemon`). Meanwhile instructions are refused (`busy`, `busy_releasing`). With `interrupt: true`, the turn is stopped and the process goes at once (`releasing`).
- Being let go of already: ok (`releasing`), and what was queued for the next process is discarded (`busy_releasing`). Let go of: the daemon reads Claude Code's session records again first. Nobody else has it open: ok with "Denrei let go of the conversation; continue it at the Mac with <hint>" (code `released`), `data.held` `released` and `data.attach_hint`. Another process has it open: as open at the Mac, below. The records can't be read: ok as being let go of (`releasing`), with no command. Open at the Mac: ok with `open_at_mac` and `data.held` `mac`, and no command: it is open there already. Held by a process from before a restart (`leftover`): ok with `leftover_running` and `data.held` `leftover`, and no command. Nothing changes.
- Once the process has exited, and the session records, read again then, show no other process with the conversation open, the session's `launch.held` becomes `released` and its `attach_hint` is set. No notice says so: the command is only the session's, while its `launch.held` is `released`. After a restart of the daemon, a conversation shows `releasing` (and gets no `attach_hint`) until the daemon has looked for it in Claude Code's session records. Opened at the Mac meanwhile, it becomes `mac` instead.
- The daemon also lets go of a conversation on its own, after `release_after` idle, with no notice: the next instruction starts the process again. Devices don't offer `session.release`; the Mac's `denrei resume` lets go of a conversation the same way ([02-agent-adapters](02-agent-adapters.md#opening-them-at-the-mac)).
- What is queued is discarded (`busy_releasing`). The session stays rc on; an instruction sent before the process has exited is queued and starts a new process once it has, and one sent later starts the process again.
- Refused: an unknown session (`no_session`); one that isn't a launched Claude session the daemon runs (`not_launched`); as any command on a session, one that is rc off or a stale command.
- Channel only. An older daemon answers `unsupported`.

#### prompt.send

- `attachments`: up to 6 ([Attachments](#attachments)). With them, `text` may be empty; without them, an empty `text` is refused (`empty`).
- `epoch` and `after_seq` bind a reply to what the user saw. They go together (one without the other is `bad_request`), and are required in sealed messages. With them, the reply is refused:
  - with `old_epoch` if the session's rc epoch isn't `epoch` any more;
  - with `newer_turn` if a turn started at the PC after the event `after_seq`;
  - with `bad_request` if `after_seq` names no event of the session yet.

  A reply still queued when a turn starts at the PC is discarded the same way.
- `command` (`name`, `args?`) names a slash command for the agent to run; the daemon delivers the text it builds from it in place of `text` ([Slash commands](#slash-commands)).
- A `prompt.send` whose `sent_at` is earlier than that of a `turn.stop` the daemon already took from the same sender for the session is refused with `stopped` ([03](03-session-lifecycle.md#ordering-and-freshness)). A sealed reply can arrive after a stop sent later.

#### prompt.cancel

- `prompt` is the `command_id` of the instruction's `prompt.send` or `launch.start`. Any device can cancel it, whichever sent it, as any device's stop discards what is queued. It goes only over a channel.
- Still queued: it is discarded (`prompt.state` `discarded` with `cancelled`, then the new places of the others), and the result is ok (`cancelled`). One offered to the agent's process or thread and not taken yet isn't delivered.
- Otherwise, as when it was handed to the agent just before, nothing changes: `not_found` (`not_queued`).

#### approval.decide

- Only the session's latest open approval can be decided: an older `n` is `not_latest`, one no longer open `closed`, with `wait_ended_denied` when its wait has just run out.
- `digest` is the one from `approval.requested`. It is required in sealed messages, and the daemon refuses a decision whose digest doesn't match (`changed`).
- An allow of a file edit (`Write`, `Edit`, `MultiEdit`, `NotebookEdit`, a Codex patch) holds only for the files as they were shown. The daemon reads the files again right before it applies the allow, and refuses it (`changed`) when:
  - a file it changes is no longer as it was when the request was shown;
  - a file wasn't read, in time or at all (one over 4 MiB, not a regular file, or unreadable);
  - for a file to be created, the directory it goes in is no longer the same;
  - where a file is can't be told (a link that leads nowhere, an unreadable directory).

  The request is then denied (`file_changed_denied`). A file changed after that check, before the tool runs, is not caught.

#### notify.set

A paired device sends `notify.set` to a Mac whose `welcome` says `host.notify`: after every `caught_up`, and when something in it changes. It replaces all that the device said before.

```json
{"op": "notify.set", "on": ["answer", "done"], "address": {"body": "...", "sig": "..."}, "key": "<box key>",
 "hubs": [{"host": "<host signing key>", "box": "<box key>", "addrs": ["192.168.1.20:52117"]}]}
```

| Field | Meaning |
| --- | --- |
| `on` | The groups the user wants from this Mac: `answer` (`approval`, `question`, `failed`, `undelivered`) and `done`. The daemon ignores a group it doesn't know |
| `address` | The device's address for this Mac ([04-transport](04-transport.md#notification-addresses)). The daemon refuses one that isn't by this device, for this Mac and for the current enrollment, or that has expired (`bad_request`) |
| `key` | The device's notification key, which what a notification says is sealed to |
| `hubs` | For a Mac with `host.internet` false: how to reach each hub that the address names. At most 4, each with at most 8 `addrs` |

- With `on` empty, or without an `address`, the daemon forgets the address and sends nothing. The app sends that when the user turns notifications off, in the app or in the system's settings.
- A Mac with `host.internet` false that gets no `hubs` keeps the address, but has nowhere to send. The app names only hubs whose `welcome` says `host.hub_notify`.
- The daemon keeps all of it in its database, for the device's enrollment.

### Results

The daemon answers every command with one result:

```json
{"t": "result", "id": "7", "command_id": "0193…", "ok": true, "message": "stopping", "data": {}}
```

| Field | Meaning |
| --- | --- |
| `id` | The command's `id`, when it had one |
| `command_id` | The command's `command_id`. Empty when the command's own ids were invalid (longer than 64 characters) |
| `ok` | Whether the command was accepted |
| `code` | When `ok` is false: why, from the table below |
| `message` | Optional text for the user, in English |
| `detail` | What `message` says, by code ([Text codes](#text-codes)) |
| `data` | Optional: what the command returns |

Result codes:

| `code` | Meaning |
| --- | --- |
| `bad_request` | The command is malformed, breaks a rule of its fields, or reuses another sender's `command_id` |
| `unsupported` | An `op` this daemon doesn't know: the app is newer than the Mac ([What changes without a new revision](#what-changes-without-a-new-revision)) |
| `outdated` | A sealed command of a revision the daemon doesn't speak ([Sealed messages](#sealed-messages)) |
| `not_allowed` | Not allowed from this sender or on this path: a command that isn't allowed in a sealed message, a channel-only command sent otherwise, or a launch command from a local client |
| `storage` | The daemon can't read or write its database or files, or is stopping |
| `too_large` | The result was too large for one record ([above](#messages-too-large-for-a-record)), or an upload declared empty or over 10 MiB |
| `stale` | Sent too long ago: `staleThreshold` on a channel; 10 minutes, or more than 1 minute ahead, for a sealed message |
| `no_session`, `rc_off` | The session is unknown, or not rc on ([03](03-session-lifecycle.md)) |
| `unsynced` | Only from a daemon up to 0.1.4: it doesn't know the state of the session's agent after a restart yet. `message` says whether a launched session is being resumed (`waking`, `resuming_claude`) |
| `old_epoch`, `newer_turn`, `stopped` | A reply bound to what the user saw no longer applies ([prompt.send](#promptsend)) |
| `empty`, `queue_full` | An instruction with no text and no images; a session whose queue is full (`queueLimit`) |
| `not_latest`, `closed`, `changed` | A decision that can't be applied ([approval.decide](#approvaldecide)). From a daemon up to 0.1.4 also `handed_back`, for a request only the PC can answer |
| `old_turn` | A `turn.stop` with a `gen` that is no longer the current turn |
| `not_launched`, `not_found`, `unavailable`, `limit`, `bad_setting`, `busy` | Launch commands ([Launching](#launching)) |
| `busy` | Also an instruction or `/compact` for a launched Claude Code conversation that a process from before a restart of the daemon may still run (`leftover_running`) |
| `rc_on`, `old_epoch`, `launch_active`, `busy` | `session.close` ([session.close](#sessionclose)) |
| `bad_command`, `not_launched`, `unavailable`, `busy` | Slash commands ([Slash commands](#slash-commands)) |
| `not_found` | Also a `prompt.cancel` of an instruction that doesn't wait in the queue ([prompt.cancel](#promptcancel)) |
| `limit`, `bad_offset`, `incomplete`, `checksum`, `bad_image`, `busy`, `bad_attachment`, `not_found` | Attachments ([Attachments](#attachments)) |

### Text codes

What the daemon writes for the user is English: a result's `message`, the `reason` of `prompt.state`, `session.disconnected` and `launch.updated`, a notice's `text`, the `message` of `paired`, and a diff that stands for one not shown. The CLI and logs use it as it is. Beside each such text, the daemon sends what it says as a **detail**: an object with its `code` and the values in it.

```json
{"t": "result", "id": "7", "command_id": "0193…", "ok": false, "code": "queue_full",
 "message": "20 instructions are already waiting", "detail": {"code": "queue_full", "waiting": 20}}
```

- The detail goes in `detail` beside `message`, `reason` or `text` (in `diff_detail` beside a diff). It is absent when the text has no code: the agent's own words (`agent.*` notices), what a program printed (Claude Code's error when a launch fails, say), system errors, and the answers to a malformed request (`bad_request` for a client's mistake, which the app doesn't make).
- Codes are snake_case and one set for every field, so a code means the same wherever it comes. A value is a string, a number or, for a reason inside a text, the reason's own detail; a reason without a code is given as its English.
- The app shows a text by its code, with its values, in its own language ([07-ios-app](07-ios-app.md#accessibility-and-localization)). A code it doesn't know, a value that isn't what the code takes, or a reason inside with an unknown code: it shows the English as it came.
- A detail is masked like the text it goes with ([06-security](06-security.md#masking)); when masking changes the text, the detail is left out, as a pattern may match across the wording and a value.
- The result's `code` says why a command failed; the detail's `code` says what its `message` says, and is finer (`no_session` comes with `unknown_session` or `unknown_launch`).

Each code, and its English. Where the English says "the PC", the apps say "the Mac".

**What a command did.**

| `code` | English |
| --- | --- |
| `nothing_running` | nothing is running |
| `already_stopping` | already stopping |
| `stop_after_approval` | an approval is waiting at the PC; the turn stops after it is answered |
| `stopping` | stopping |
| `rc_off` | rc off |
| `allowed_once` | no session-wide rule is available for this request; allowed once |
| `cancelled` | cancelled |
| `ended` | ended |
| `already_ended` | already ended |
| `closed` | closed |
| `already_closed` | already closed |
| `starting` | starting |
| `discarded` | discarded |
| `delivering` | delivering |
| `queued_waking` | queued; resuming the Codex session to deliver it |
| `queued_starting` | queued; starting Claude Code to deliver it |
| `queued_opening` | queued; opening the Codex thread to deliver it |
| `releasing` | Denrei is letting go of the conversation; continue it at the Mac once it says it has |
| `release_after_turn` | Denrei lets go of the conversation when this turn ends; continue it at the Mac once it says it has |
| `queued_not_waiting` | queued, but the agent is not waiting for remote instructions; it will be delivered when its next turn ends |
| `queued_restarting` | queued; it will be delivered once the session has restarted |
| `queued_resuming_claude` | queued; resuming the Claude session to deliver it if it is idle |
| `queued_compacting` | queued; it will be delivered once the conversation is compacted |
| `queued_at_mac` | queued; it will be delivered once the conversation is closed at the Mac |
| `queued_for_claude_app` | queued; it will be delivered once the Claude app at the Mac is done |
| `taking_over` | closing the session at the Mac to continue here |
| `take_over_when_idle` | it continues here once the Mac is done |
| `taken_over` | nothing at the Mac has this conversation open any more |
| `restarting` | restarting |
| `next_turn` | applies from the next turn |
| `unchanged` | unchanged |
| `command_running` | running; what it says follows in the session |
| `side_asking` | asking beside the conversation |
| `compacting` | compacting |

**Why a command was refused.**

| `code` | English |
| --- | --- |
| `unknown_session` | unknown session |
| `unknown_launch` | unknown launch |
| `session_rc_off` | this session is not connected (rc is off) |
| `unsynced` | checking session state, try again in a moment |
| `waking` | resuming the Codex session; try again in a moment |
| `resuming_claude` | resuming the Claude session if it is idle; try again in a moment |
| `stale` | this command was sent too long ago |
| `reconnected_since_sent` | the session was reconnected after this command was sent |
| `reconnected_since_answered` | the session was reconnected after the message you answered |
| `newer_turn` | a newer turn started at the PC after the message you answered |
| `stopped_since_sent` | the turn was stopped from this device after this was sent |
| `empty_instruction` | the instruction is empty |
| `newer_approval` | a newer approval request exists |
| `request_closed` | this request is no longer open |
| `answer_at_pc` | this request can now only be answered at the PC |
| `wait_ended` | the wait for this request ended; answer it at the PC |
| `unsandboxed_now` | the session now runs without a sandbox, so rc was turned off; answer it at the PC |
| `request_gone` | the request is no longer waiting; answer it at the PC |
| `not_the_request` | this request isn't the one you answered; look at it again |
| `file_changed` | the file changed since this request was shown; answer it at the PC |
| `file_changed_denied` | the file changed since this request was shown, so it was denied |
| `wait_ended_denied` | the wait for this request ended, so it was denied |
| `old_turn` | the turn this stop was meant for has ended |
| `end_not_launched` | only sessions launched from a device can be ended |
| `close_rc_on` | the session is connected; turn it off first |
| `close_launch_active` | it runs as launched from a device; end it instead |
| `close_busy` | the session is being stopped; try again once it has stopped |
| `settings_not_launched` | only sessions launched from a device have settings to change |
| `bad_cursor` | not a cursor this command returned |
| `not_a_candidate` | not a directory this agent was used in |
| `worktree_needs_git` | a worktree needs a Git directory |
| `history_slow` | reading the agent's history took too long |
| `history_unreadable` | the agent's conversations couldn't be read |
| `resume_bad_id` | not a conversation id |
| `resume_not_found` | the agent has no such conversation |
| `resume_other_dir` | the conversation ran in another directory, or its directory is gone |
| `resume_running` | the conversation is open elsewhere; close it there first |
| `resume_recent` | the conversation was written to in the last 2 minutes, so it may be open elsewhere; close it there, or try again later |
| `resume_no_worktree` | a resumed conversation goes on where it ran; leave the worktree off |
| `bad_model` | not a model name Denrei accepts |
| `bad_effort` | not an effort level this agent takes |
| `bad_mode` | not a permission mode Denrei offers |
| `codex_no_mode` | Codex sessions have no permission mode here |
| `unsafe_mode_refused` | Denrei doesn't run sessions that bypass permission prompts |
| `codex_no_default` | Codex can't take a running session back to its default model, effort or permission mode; choose one |
| `busy_turn` | a turn is running; change the settings when it is idle |
| `busy_delivery` | an instruction is being delivered; try again in a moment |
| `busy_restart` | the session is already changing its settings |
| `busy_wake` | Codex is resuming this session; try again in a moment |
| `busy_stop` | the session is being stopped |
| `busy_compacting` | the session is being compacted; try again when it has finished |
| `busy_resuming` | the session is being resumed; try again in a moment |
| `busy_running` | a turn is running; try again when it is idle |
| `busy_background` | a background task is running; try again when it has finished |
| `busy_releasing` | Denrei lets go of this conversation when its turn ends; send it again once the conversation is free |
| `open_at_mac` | the conversation is open at the Mac; close it there, then send again |
| `mac_working` | the session at the Mac is working |
| `take_over_too_late` | it is being closed at the Mac already, to continue here |
| `mac_changed` | another session at the Mac has this conversation open now |
| `mac_not_closable` | Denrei can't close this session at the Mac; close it there |
| `mac_suspended` | the session at the Mac is suspended (Ctrl-Z); bring it back with fg and close it there |
| `mac_not_ended` | the session at the Mac didn't close; close it there |
| `mode_not_allowed` | this session's permission mode isn't allowed on this Mac any more (attach.allow_unsafe_modes is off); choose another in Settings, then send again |
| `commands_unavailable` | the agent's commands couldn't be read |
| `not_an_agent_command` | the agent can't run this command from a device |
| `command_launched_only` | only sessions launched from a device can run this command |
| `command_not_offered` | this session doesn't offer this command |
| `bad_command_args` | a command's arguments are at most 2,000 characters, without control characters |
| `command_needs_args` | say what to ask after the command |
| `side_busy` | an earlier side question is still being answered |
| `side_length` | a side question has 1 to 8,000 characters |
| `side_not_limited` | this Codex can't be kept to reading files in a side chat, so it wasn't asked |
| `device_uploads_full` | too many images are waiting to be sent from this device |
| `host_images_full` | the Mac keeps too many images; send more once older ones are gone |
| `session_images_full` | this session keeps too many images; start a new one to send more |
| `too_many_images` | at most 6 images go with an instruction |
| `image_twice` | an image is named twice |
| `image_used` | the image was sent already |
| `image_not_usable` | an image isn't an upload of this device that it can send here |
| `image_too_large` | an image is at most 10 MiB |
| `image_type` | only JPEG and PNG images are taken |
| `unknown_attachment` | unknown attachment |
| `upload_slow` | the upload took too long; try again |
| `upload_writing` | the upload is being written; try again |
| `images_busy` | the Mac is busy with other images; try again |
| `upload_mismatch` | the upload doesn't match its sha256; send it again |
| `not_an_image` | not a JPEG or PNG image of the declared type, at most 8192 pixels a side and 256 MiB decoded |
| `one_video` | at most one video goes with an instruction |
| `video_too_large` | a video is at most 50 MiB |
| `not_a_video` | not a video that can be read, at most 8192 pixels a side |
| `db_unwritable` | the Denrei daemon can't write its database |
| `db_unreadable` | the Denrei daemon can't read its database |
| `daemon_stopping` | the Denrei daemon is stopping |
| `command_unfinished` | the Denrei daemon couldn't finish the command |
| `attachments_unwritable` | the Denrei daemon can't store attachments |
| `upload_unwritten` | the Denrei daemon couldn't write the upload |
| `upload_unread` | the Denrei daemon couldn't read the upload |
| `result_too_large` | the result is too large to send |

**Why an instruction wasn't delivered.**

| `code` | English |
| --- | --- |
| `reconnected` | the session was reconnected |
| `turn_stopped` | the turn was stopped |
| `daemon_restarted` | the Denrei daemon restarted |
| `not_continued` | Codex ended the turn without going on with it (another hook may have stopped it); send it again if needed |
| `sender_revoked` | the device that sent it was revoked |
| `may_not_have_arrived` | this instruction may not have arrived; resend it if needed |
| `attachment_gone` | an image of it is no longer kept |

**Why a session ended (went rc off).**

| `code` | English |
| --- | --- |
| `turned_off_at_pc` | turned off at the PC |
| `turned_off_from_device` | turned off from a device |
| `turned_off_daemon_off` | turned off with denrei off |
| `launch_unconfirmed` | the launch couldn't be confirmed |
| `session_ended` | the session ended |
| `unsafe_mode` | unsafe permission mode |
| `not_launch_session` | not the session the launch started |
| `restart_failed` | the restart with new settings failed |
| `resume_failed` | the session couldn't be resumed |
| `conversation_cleared` | the conversation was cleared, and goes on as a new session |
| `ran_in_background` | it ran as a background session, which Denrei doesn't drive; resume the conversation to go on |
| `ran_with_exec` | it ran with codex exec, which Denrei doesn't drive; resume the conversation to go on |
| `started_at_mac` | it was started at the Mac, where Denrei doesn't drive it; close it there if it is still open, then resume the conversation to go on |
| `ended_at_mac` | ended at the Mac with denrei end |

**Why a launch failed, or ended.**

| `code` | English |
| --- | --- |
| `bound_elsewhere` | bound to a session it didn't start |
| `not_confirmed` | not confirmed in time |
| `launch_bypasses` | the session bypasses permission prompts (bypassPermissions) |
| `launch_never_asks` | the session never asks for approval; choose a permission mode to go on |
| `launch_sandbox_unverified` | the session's sandbox can't be verified |
| `launch_approval_unknown` | the session's approval policy isn't one Denrei knows; choose a permission mode to go on |
| `launch_writes_outside` | the session's sandbox lets it write outside its directory; choose a permission mode to go on |
| `launch_profile_outside` | your Codex permission profile lets a session write outside its directory, which Denrei doesn't run |
| `launch_permissions_unkept` | the conversation was given permissions at the Mac that Denrei can't keep; choose your usual ones for it there |
| `compact_settings_changed` | the thread's settings changed before /compact |
| `compact_settings_unverified` | Codex didn't report the thread's settings before /compact |
| `codex_thread_never_ran` | the Codex thread had no turn yet, and Codex can't open it again; launch a new session |
| `directory_moved` | the directory changed before the agent started |
| `bg_start_unnamed` | claude --bg didn't name the session it started |
| `exec_ended` | codex exec ended |
| `exec_ended_early` | codex exec ended before the launch was confirmed |
| `session_closed` | its session was closed |

**Why a restart with new settings, a stop, a wake or a command failed, a Claude session wasn't resumed, or a Codex thread wasn't opened.**

| `code` | English |
| --- | --- |
| `bg_copied` | claude --bg started a copy of the session instead of resuming it |
| `bg_resume_unnamed` | claude --bg didn't name the session it resumed |
| `restart_timeout` | the session didn't come back within 2 minutes |
| `session_moved` | the session's directory changed |
| `old_exec_running` | the exec from before the restart couldn't be ended |
| `bg_failed` | claude --bg failed |
| `queue_failed` | codex queue failed |
| `bad_pid` | its process id isn't valid |
| `exec_replaced` | its codex exec now runs another program |
| `exec_unrecognized` | its codex exec couldn't be recognized |
| `no_process_list` | processes couldn't be listed |
| `exec_orphans` | what its codex exec started still runs without it |
| `exec_still_running` | its codex exec didn't end |
| `turn_not_run` | its turn didn't run |
| `wake_timeout` | it didn't start a turn within 2 minutes |
| `wake_withdrawn` | the wake was withdrawn |
| `thread_not_uuid` | the thread id isn't a UUID |
| `restart_withdrawn` | the restart was withdrawn |
| `session_not_uuid` | the session id isn't a UUID |
| `claude_turn_running` | a turn is running in it |
| `claude_open_at_mac` | it is open in a terminal at the Mac |
| `claude_state_unknown` | Denrei couldn't tell whether it is idle |
| `claude_may_be_asking` | it may be waiting at the Mac for a permission or an answer |
| `claude_background_running` | a background task it started is still running |
| `claude_stopped_elsewhere` | it was stopped outside Denrei |
| `it_failed` | it failed |
| `command_slow` | it didn't finish in time |
| `nothing_said` | it said nothing |
| `unsafe_start` | Claude Code ran in a permission mode Denrei doesn't allow (bypassPermissions), so Denrei ended it |
| `codex_no_answer` | Codex didn't answer |
| `codex_open_in_app` | the conversation is open in another app at the Mac; quit that app there, or continue in a copy |
| `codex_archived` | the conversation is archived in Codex; unarchive it at the Mac first |
| `codex_not_unarchived` | Codex couldn't unarchive the conversation; try it at the Mac |
| `copy_nothing_yet` | the conversation is still in its first turn, so there is nothing to copy yet; try again once that is done |
| `codex_connection_lost` | the connection to Codex's app-server was lost |
| `codex_still_runs` | Codex still runs what the session started |
| `session_ending` | Denrei is ending this session |
| `codex_unsure_turn` | A turn runs in this conversation that may have been started at the Mac, so Denrei left it. End again to end it too. |
| `codex_left_at_mac` | What was started at the Mac in this conversation goes on there. |
| `task_unknown` | the Mac doesn't know this task any more |
| `task_over` | it had already ended |
| `task_runs_on` | it hasn't stopped yet; try again in a moment |
| `task_of_mac` | it was started at the Mac, or may have been |
| `task_unread` | its output can't be read now |
| `schedule_gone` | it isn't scheduled any more |
| `not_queued` | this instruction isn't waiting any more |
| `schedule_cancelling` | cancelling it |
| `schedule_not_cancelled` | Claude Code didn't cancel what it scheduled |
| `schedule_after_turn` | it is cancelled when this turn ends |
| `no_answer` | Claude Code didn't answer |

**Versions.** When one side is too old for the other ([Versions and compatibility](#versions-and-compatibility)).

| `code` | English |
| --- | --- |
| `app_too_old` | Denrei on this device is too old for this Mac; update it |
| `mac_too_old` | Denrei for Mac on this Mac is too old for Denrei on this device; update Denrei for Mac |
| `unknown_command` | Denrei for Mac on this Mac doesn't know this command; update Denrei for Mac |

**Pairing.** The daemon writes `device_left`, `device_gone`, `new_pairing`, `ticket_expired`, `no_host_keys`, `local_path_down`, and `paired` below, only to the Mac app, in the control socket's `pair_done` ([01-architecture](01-architecture.md)).

| `code` | English |
| --- | --- |
| `pair_gone` | denrei pair is no longer waiting |
| `pair_stopped` | denrei pair was stopped |
| `pair_replaced` | another pairing started meanwhile |
| `revoked_meanwhile` | the device was revoked meanwhile |
| `bad_device_name` | a device name has 1 to 64 characters and no control characters |
| `not_confirmed_at_mac` | not confirmed at the Mac |
| `cancelled_on_device` | cancelled on the device |
| `pairing_timed_out` | the pairing timed out |
| `device_left` | the device left |
| `device_gone` | the device's connection ended |
| `bad_confirmation` | the device sent something other than its confirmation |
| `new_pairing` | another pairing started |
| `ticket_expired` | the pairing ticket expired |
| `no_host_keys` | this Mac has no host keys; run denrei init and restart the daemon |
| `local_path_down` | the local path is not running; check [transport] in the config and the daemon log |

**Notices.**

| `code` | English |
| --- | --- |
| `stopped` | Stopped. |
| `event_withheld` | An event was withheld because masking changed its structure. |
| `claude_settings_changed` | Claude Code restarted with the new settings. |
| `claude_settings_taken` | Claude Code runs with the new settings. |
| `claude_settings_later` | The new settings apply once the conversation goes on here. |
| `opened_at_mac_waits` | The conversation was opened at the Mac during a turn. To go on there, open it again once the turn has ended. |
| `claude_app_answers` | The Claude app at the Mac works in this conversation too. What you send waits until it is done. |
| `mac_reopened` | It was opened at the Mac again. |
| `answered_twice` | This conversation was answered here and at the Mac at the same time. Claude goes on from the answer that came last, and doesn't remember the other one. |
| `turn_interrupted` | The turn was interrupted: the Denrei daemon restarted. |
| `codex_settings_changed` | The new settings apply from Codex's next turn. |
| `compacted_plain` | Compacted the conversation. |
| `earlier_turns_left_out` | Earlier turns at the Mac aren't shown here. |
| `copied_before_turn` | A turn is still running in the original. This copy goes on from before it. |

**With values.**

| `code` | Values | English |
| --- | --- | --- |
| `queued_behind` | `position` | queued; will be delivered when the current turn ends ({position} in queue) |
| `queue_full` | `waiting` | {waiting} instructions are already waiting |
| `queue_full_waking` | `waiting` | {waiting} instructions are already waiting; resuming the Codex session to deliver them |
| `background_done` | `what` (the agent's summary) | A background task finished: {what} |
| `background_stopped_for_mac` | `what` (titles) | The conversation was opened at the Mac, which stopped what ran in the background here: {what} |
| `background_stopped_by_restart` | `what` (titles) | Denrei on the Mac restarted, which stopped what ran in the background: {what} |
| `launches_full` | `running` | Denrei keeps {running} sessions at most; end one first |
| `command_not_found` | `agent` (claude, codex) | the {agent} command wasn't found |
| `leftover_running` | `pid` | a Claude Code process Denrei ran before it restarted may still run this conversation (pid {pid}), and Denrei couldn't end it; end it at the Mac, then send again |
| `session_unsafe` | `mode` (below) | the session {mode} |
| `ended_from` | `device` (its name) | ended from {device} |
| `launch_ended_from` | `device` | the launch was ended from {device} |
| `rc_turned_off` | `reason` | rc was turned off ({reason}) |
| `claude_stop_failed` | `reason` | claude stop: {reason} |
| `app_server_failed` | `reason` | Codex's local app-server didn't start: {reason} |
| `paired` | `name` | paired {name} |
| `name_taken` | `name` | a device named {name, quoted} is already paired |
| `unsafe_mode_off` | `mode` | The session {mode}, so rc was turned off. |
| `approval_at_pc` | `why` (`too_many_waiting`: too many requests waiting on devices; `too_large`: too large to show on a device), `summary` | Approval needed at the PC ({why}): {summary} |
| `approval_unshown` | `why` (as for `approval_at_pc`), `summary` | Denied a request devices can't show ({why}): {summary} |
| `approval_unshown_at_mac` | `why` (as for `approval_at_pc`), `summary` | A request devices can't show waits at the Mac ({why}): {summary} |
| `codex_unshown_request` | `method` (the app-server's request) | Codex asked for something Denrei can't show ({method}); answer it at the Mac |
| `codex_unshown_declined` | `method` (the app-server's request) | Codex asked for something Denrei can't show in full ({method}), so Denrei declined it |
| `codex_left_to_mac` | `method` (the app-server's request) | Codex asked for something ({method}) in a turn that may be the Mac's, so Denrei left it to the Mac; answer it there |
| `launch_stopped` | `agent` (claude: the Claude session; codex: the Codex turn) | Denrei stopped {agent} this launch started. |
| `launch_stop_failed` | `agent`, `reason` | Denrei couldn't stop {agent} this launch started ({reason}). End tries again; it can also be ended at the PC. |
| `claude_settings_kept` | `reason` | Claude Code couldn't restart with the new settings ({reason}). It keeps running with its previous settings. |
| `claude_settings_refused` | `reason` | Claude Code didn't take the new settings ({reason}). It keeps running with its previous settings. |
| `released` | `hint` | Denrei let go of the conversation; continue it at the Mac with {hint} |
| `claude_too_old` | `version`, `minimum` | Claude Code {version} is older than {minimum}, the oldest Denrei runs; update Claude Code |
| `codex_too_old` | `version`, `minimum` | Codex {version} is older than {minimum}, the oldest Denrei runs; update Codex |
| `dir_changed` | `path` | the conversation's directory isn't the one it ran in any more ({path}); resume it from a new session |
| `interrupt_failed` | `reason` | Claude Code didn't stop the turn ({reason}); it goes on |
| `codex_interrupt_failed` | `reason` | Codex didn't stop the turn ({reason}); it goes on |
| `codex_unsure_work` | `what` (up to three command lines or subagents' names) | Still running, and maybe started at the Mac, so Denrei left it: {what}. End again to end it too. |
| `codex_work_left` | `reason` | Codex stopped the turn, but Denrei couldn't end the command it was waiting for ({reason}). Background Tasks shows what still runs. |
| `codex_turn_refused` | `reason` | Codex didn't start the turn ({reason}) |
| `claude_not_started` | `reason` | Claude Code didn't start ({reason}); send the instruction again to try once more |
| `codex_not_started` | `reason` | Denrei couldn't open the Codex thread ({reason}); send the instruction again to try once more |
| `records_unreadable` | | Claude Code's session records couldn't be read, so it isn't known whether the conversation is open at the Mac |
| `claude_exited` | `reason` | Claude Code ended ({reason}). The next instruction starts it again. |
| `codex_exited` | `reason` | Denrei lost the Codex thread ({reason}). The next instruction opens it again. |
| `claude_settings_stopped` | `reason`, `hint` | Claude Code couldn't restart with the new settings ({reason}). The session was stopped and rc is off; continue it at the Mac with {hint}. |
| `codex_settings_kept` | `reason` | Codex couldn't switch to the new settings ({reason}). It runs with the settings it had. |
| `wake_failed` | `reason` | Codex didn't resume this session ({reason}). Queued instructions stay queued; the next one tries again. |
| `claude_not_resumed` | `reason`, `hint` | Denrei didn't resume Claude Code ({reason}). The next instruction tries again; it can also be continued at the Mac with {hint}. |
| `claude_resume_stopped` | `reason`, `hint` | Claude Code couldn't be resumed ({reason}). The session was stopped and rc is off; continue it at the Mac with {hint}. |
| `compacted` | `before`, `after` (token counts) | Compacted the conversation: {before} → {after} tokens. (each as Claude Code writes it: `840`, `27.7k`) |
| `turns_left_out` | `count` | Earlier turns at the Mac aren't shown here ({count} left out). |
| `copied` | `title` | This is a copy of “{title}”. The original stays as it is. |
| `continued_in_copy` | `title` | it goes on in “{title}” |
| `command_failed` | `name` (without the slash), `reason` | /{name} failed ({reason}). |
| `diff_too_large` | `path`, `added`, `removed` | {path}: +{added} -{removed} (diff too large to show) |
| `diff_unread` | `path` | {path}: changes a file (diff too large to show) |
| `diff_unavailable` | `path` | {path}: (diff not available) |

The `mode` of `session_unsafe` and `unsafe_mode_off`:

| `mode` | English |
| --- | --- |
| `switched_to_bypass` | switched to bypassPermissions |
| `switched_to_never_ask` | switched to never asking for approval |
| `unverifiable` | can no longer be verified to run in a sandbox |
| `danger_full_access` | runs without a sandbox (danger-full-access) |
| `profile_disabled` | runs with its permission profile disabled |
| `unrestricted_files` | has unrestricted file-system access |
| `writes_anywhere` | can write anywhere on the disk |
| `unclassified_rule` | has a writable file-system rule Denrei can't classify |

The test vectors hold one text of each code (`texts`, [below](#test-vectors)).

### Launching

Devices start agent sessions on the host with these commands. How launches work on the host is in [02-agent-adapters](02-agent-adapters.md#launching-sessions-from-a-device).

**Candidates.** `launch.candidates` answers with `data`:

```json
{"candidates": [{"name": "my-repo", "path": "/Users/u/src/my-repo", "last_used": 1765700000123, "git": true}],
 "cursor": "50"}
```

- `name` is the last component of `path`, `last_used` is in ms since the Unix epoch, and `git` says whether the directory is in a Git work tree. The list is newest first.
- `query` keeps the candidates whose path contains it, ignoring case.
- A page holds at most 50 candidates, and at most 128 KiB encoded (but at least one). `cursor` is present when there are more, and is sent back as it is to get the next page; another value is `bad_request`.
- Paths and names are not masked: they are the user's own directories.
- If reading the agent's history takes too long, `launch.candidates`, `launch.history` and `launch.start` answer `unavailable`.

**Start.** `launch.start` checks, in order:

1. `agent` and `path`: `path` must be a candidate of that agent, where it leads (`not_found` otherwise);
2. `worktree`: only for a `git` candidate (`bad_request` otherwise);
3. `resume`, when present ([Resuming](#resuming));
4. `model`, `effort` and `mode` ([Settings](#settings-of-a-launched-session); `bad_setting` otherwise);
5. `attachments` ([Attachments](#attachments));
6. staleness (`stale`);
7. the limit, `maxLaunched` (`limit`).

Then it records the launch as `starting`, starts the agent and answers `{"ok": true, "data": {"launch": "k3v7q2xa"}}`. A launch id is 8 characters of lowercase base32 (`a`–`z`, `2`–`7`).

- The answer doesn't wait for the agent: what happens next arrives as `launch.updated` events.
- On the channel the command came on, the launch's first `launch.updated` (`starting`) comes before the answer, as events a command causes always come before its result.
- A retry with the same `command_id` returns the same answer and starts nothing.

A launch's `state`:

| State | Meaning |
| --- | --- |
| `starting` | The agent was started; its first prompt hasn't reached the daemon yet |
| `bound` | Its first prompt reached the daemon: `session` names the new session, which is rc on, and the prompt is queued as its first instruction (`prompt.state` under the `command_id` of `launch.start`) |
| `failed` | It didn't start or wasn't bound: `reason` says why (the agent's error, "not confirmed in time", an unsafe mode, "the Denrei daemon restarted"). Not retried |
| `cancelled` | Ended from a device before it was bound |
| `ended` | Ended from a device after it was bound, or its session was purged |

**End.** `session.end` with `s` ends a launched session, and with `launch` a launch. A launch still `starting` is cancelled, and what was started is stopped. A bound launch ends its session. A Claude Code session's `launch.held` stays where the conversation is: one open at the Mac stays `mac`, with no `attach_hint`, until it is closed there.

- Ending stops the current turn, sets rc off (`session.disconnected` with `by: device`) and stops the agent's process as [02](02-agent-adapters.md#launching-sessions-from-a-device) describes for each agent.
- The result is ok once that is under way. A launch or session already ended answers ok again.
- A Codex session whose thread may run something is ended only once what it runs has: the result is ok with `session_ending`, the session stays connected and its launch `bound` meanwhile, and `session.disconnected` and the `ended` launch follow, usually within a second. If Denrei can't tell that it ended, or something runs that may be the Mac's, the session stays, with a `launch.stop_failed` notice that says so, and End can be asked again. `session.rc_off` answers the same.
- If stopping what a launch started failed earlier, the stop is tried again, with a `launch.stop_failed` notice if it fails again. Once a stop that devices were told failed (or that was still to do at a restart) succeeds, a `launch.stopped` notice says so.
- A session or launch that wasn't launched, or isn't known, is refused (`not_launched`, `no_session`).

#### Past conversations

`launch.history` lists the agent's own past conversations in a candidate directory and in the worktrees agents made of its repository, newest first, including those started at the Mac ([02-agent-adapters](02-agent-adapters.md#past-conversations)), but for Claude Code's with nothing said in them. It answers with `data`:

```json
{"conversations": [{"id": "019b2c4d-0000-7000-8000-000000000002", "title": "Fix the login bug",
                    "updated_at": 1765700000000, "session": "codex:019b2c4d-0000-7000-8000-000000000002"},
                   {"id": "019b2c4d-0000-7000-8000-000000000003", "updated_at": 1765600000000, "running": true}],
 "cursor": "1765600000|019b2c4d-0000-7000-8000-000000000003"}
```

- `id` is the agent's conversation id (Claude Code's session id, Codex's thread id), which `launch.start` takes as `resume`.
- `title?` is how to show it: the session's `label` in Denrei, else the agent's title, else the title stored with the session, masked as events are and at most 80 characters. A title that is only the directory's name counts as none. Absent when none is known; the app then says it is untitled.
- `updated_at` is when it was last written, in ms since the Unix epoch.
- `running: true` when it may be running: rc on in Denrei, a launch of it starting, bound or still stopping what it started, or (Claude Code) something of it that `claude agents` lists as possibly running. Left out, it is `false`. Resuming one that runs is refused.
- `at_mac: true` when it is open at the Mac. Codex: another Codex than the one Denrei shares has it (`running` is set too). Claude Code: a launched conversation the daemon let go of that something at the Mac has (its session's `launch.held` is `mac`), or one a process the daemon doesn't run has. An idle Claude desktop app has none ([02-agent-adapters](02-agent-adapters.md#who-has-it-at-the-mac)). Left out, it is `false`. Devices show it as at the Mac rather than offer to resume it. An older daemon doesn't send it.
- `mac?` with `at_mac`: what has it there ([Who has it at the Mac](#who-has-it-at-the-mac)).
- `session?` is the id of Denrei's session of it, when the daemon has one (open or closed), so a device can tell they are the same. The app doesn't show it.
- A page holds at most 25, and may hold fewer, or none, with a `cursor`: the daemon looks at so many conversations a request. `cursor` is present when there may be more, and is sent back as it is; another value, or one the agent rejects, is `bad_request` (`bad_cursor`). The cursor's form is the agent's and may change.
- `path` must be a candidate of the agent, where it leads (`not_found`, `not_a_candidate`). When the agent's list can't be read, or for Claude Code whether its conversations run (`claude agents`), the answer is `unavailable` (`history_unreadable`, or `history_slow`).

#### Resuming

`launch.start` with `resume` (a conversation id from `launch.history`, or the agent's part of a session id: `b3372839-fda9-47d8-b7f2-3e6aa5b5761c` of `claude:b3372839-…`) starts a launch that goes on with that conversation ([02-agent-adapters](02-agent-adapters.md#resuming-a-conversation)):

```json
{"t": "cmd", "id": "7", "op": "launch.start", "command_id": "…", "sent_at": 1765700000123,
 "agent": "claude", "path": "/Users/u/src/my-repo", "resume": "b3372839-fda9-47d8-b7f2-3e6aa5b5761c",
 "prompt": "now the changelog"}
```

- `path` is the candidate directory the conversation ran in, or whose agent-made worktree it ran in (a linked Git worktree of its repository under `.claude/worktrees/` or `$CODEX_HOME/worktrees/`); or that worktree itself (a session's `cwd` when it ran in one), which stands for the candidate it is a worktree of.
- Refused: an id that isn't a UUID (`bad_request`, `resume_bad_id`), with `worktree` (`bad_request`, `resume_no_worktree`), a conversation the agent doesn't have (`not_found`, `resume_not_found`) or one of another directory (`not_found`, `resume_other_dir`), and one that runs or is held in Denrei, an earlier launch of it still stopping what it started included (`busy`, `resume_running`). When whether it runs can't be read: `unavailable` (`history_unreadable`). A Codex thread is checked again as the daemon opens it, until it has once opened it ([02-agent-adapters](02-agent-adapters.md#resuming-a-conversation)), which drops the instruction with `history_unreadable` when its state can't be read. One a terminal at the Mac runs a turn of is opened, and the instruction waits for the turn's end.
- Once bound, the launch's `session` is the conversation's own session id (`<agent>:<resume>`). A session the device already has is opened again, with its history: a new `session.connected`, the same `s`.
- A Claude Code conversation goes on in the daemon's process with the settings given ([02-agent-adapters](02-agent-adapters.md#resuming-a-conversation)).
- A daemon that doesn't know the field ignores it and starts a new conversation; `launch.models` says whether it takes it (`resume`, below).

`read: true` with `resume`, for Claude Code, opens a conversation that something at the Mac has as it is there, with nothing closed ([02-agent-adapters](02-agent-adapters.md#opened-to-be-read)): the session is `held` `mac` from the start. It is sent without a prompt or images (`bad_request` with one, and for Codex), and only where `launch.history` says so (`mac.read`). A daemon that doesn't know the field refuses with `busy`.

#### Copying

`copy: true` with `resume`, for Codex, goes on in a copy of the conversation: a new one that has what was said so far, and the original stays as it is ([02-agent-adapters](02-agent-adapters.md#held-by-another-codex)). It is for a conversation another Codex has open, which can't be resumed.

- A device offers it only where the daemon says so (`mac.copy`), and sends it only to a Mac whose `launch.models` says `copy`, asked right before: one that doesn't know the field would resume the original.
- The checks are a resume's, but that the original may be open. Once bound, the launch's `session` is the copy's.
- A launch that resumes such a conversation without `copy` binds to its session, to be read: `launch.mac` says who has it, and what is said there comes as the PC's messages. Its `prompt` is `discarded` (`codex_open_in_app`). An instruction to the session is refused (`busy`, `codex_open_in_app`, with `data.mac`).
- Failed while it is made, the launch is `failed` with why, and the original's session is as before. Bound, the original's session has ended (`continued_in_copy`), if another Codex had its thread.

#### Models

`launch.models` answers with the models of the agent's catalog, in its order:

```json
{"models": [{"model": "gpt-5.2-codex", "name": "GPT-5.2-Codex", "default_effort": "medium",
             "efforts": ["low", "medium", "high", "xhigh", "persistent"]}],
 "permission_modes": ["manual", "plan", "auto"]}
```

- `model` is what `launch.start` and `launch.settings` take as `model`, and `name` is how to show it.
- `efforts` are the effort levels the model takes (empty when the catalog lists none), and `default_effort`, one of them, is the one it runs with when none is chosen. Codex's own configuration on the Mac may still choose another model or effort for a session that leaves them out.
- `default: true` marks the model the agent runs when none is chosen, when its catalog says which: Claude Code's own list marks the model its `default` entry resolves to ([02-agent-adapters](02-agent-adapters.md#models)), with no default effort known. At most one model has it; left out, it is `false`, and with no model marked the default is unknown. It is the agent's own default: the user's configuration on the Mac may name another model, which runs then.
- `older: true` marks an earlier model, which Claude Code lists apart from those it recommends. An app offers these below the others.
- For Codex, its own catalog as the daemon last read it; when it has never been read, `models` is an empty list, and a read that fails keeps the models read before. For Claude Code, the models it lists itself, as the daemon last read them; when they can't be read, the daemon's own list; and the config's list in place of both when it has one ([02-agent-adapters](02-agent-adapters.md#models)). With no models, the app offers Default and Other… only.
- `resume: true` says the daemon takes `resume` in `launch.start` and answers `launch.history`. An older daemon leaves it out; the app then offers neither.
- `copy: true`, for Codex, says it takes `copy` too ([Copying](#copying)).
- `permission_modes` are the permission modes the agent takes as `mode` ([Settings of a launched session](#settings-of-a-launched-session)), in the order to offer them, which is the agents' own apps' order: for Claude Code `manual`, `acceptEdits`, `plan`, `auto`, `dontAsk`; for Codex `manual`, `plan`, `auto`. A device shows them in this order. `bypassPermissions` is never listed. An older daemon leaves the field out; the app then offers Claude Code's five and none for Codex.
- The answer may wait for the catalog to be read again: `codex debug models` has 10 seconds (Claude Code's, 15), its wait for a runner place included, and a request that comes during a read waits for that read. Commands sent after it on the channel wait for its answer, as for the other commands.

#### Defaults

`launch.defaults` answers with what the agent runs with when a launch chooses nothing, for the pickers to start from:

```json
{"defaults": {"model": "claude-opus-5-6", "effort": "medium", "mode": "auto"}}
```

- `path` is a candidate directory of the agent (`not_found` otherwise), whose own configuration counts too. Without it, they are what the agent runs with where no directory's configuration does.
- Each is left out when it can't be told, or is none that Denrei has a name for (a Codex permission profile of the user's own, say). How each agent's are read is in [02-agent-adapters](02-agent-adapters.md#defaults).
- `unavailable` when the agent's command can't be run or doesn't answer. The answer may take a few seconds.
- A model or an effort left as it is is best left out of `launch.start`, so that it stays the agent's own. The mode shown is best sent, so that the session runs in no other.
- An older daemon doesn't know the command (`unsupported`); the app then offers Default.

#### Settings of a launched session

`model`, `effort` and `mode` in `launch.start` and `launch.settings` choose the session's model, effort and permission mode. Each one left out is the agent's own default. The values Denrei takes, and how each agent gets them, are in [02-agent-adapters](02-agent-adapters.md#settings):

- Claude Code effort: `low`, `medium`, `high`, `xhigh`, `max`.
- Claude Code mode: `manual`, `acceptEdits`, `plan`, `auto`, `dontAsk`.
- Codex mode: `manual` (ask the device), `plan` (ask the device, and Codex plans first), `auto` (Codex's automatic review decides). The names are Claude Code's.
- Codex effort: `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, `ultra`, or a level Codex's catalog, as the daemon last read it, has for the model (for a `model` left out, its first model's levels; [Models](#models)); one not on the fixed list reads the catalog first if it hasn't been read yet. A level of the catalog is also 1 to 32 lowercase ASCII letters, digits, `-` and `_`, not starting with `-`.
- Model: 1 to 64 ASCII letters, digits and `.-_:[]`, not starting with `-`.

A value outside these, or an empty one, is refused (`bad_setting`, with `message` saying which). So is `bypassPermissions`: always for Codex, and for Claude Code unless the daemon's config allows unsafe modes ([06-security](06-security.md#unsafe-modes)).

**Changing them.** `launch.settings` names the session (`s`) and gives the full new set:

- A session not launched from a device, or whose launch isn't bound to it any more, is refused (`not_launched`).
- The session must be rc on, and the command fresh, as for an instruction (`rc_off`, `stale`).
- Both agents take new settings at any time, a turn under way included.
- A Codex session that has a model, effort or permission mode can't go back to the default for it (`bad_setting`).
- `keep` lists the settings the device doesn't mean to change (`model`, `effort`, `mode`; other names are ignored). The session keeps its own for each, whatever the command gives, as another device may have changed it a moment before. The device gives those as it knows them all the same, for a daemon that doesn't know `keep`.
- The same settings again answer ok with `message` "unchanged".

The answer doesn't wait for the change:

- **Claude Code** answers ok with "Claude Code runs with the new settings." (`claude_settings_taken`): the daemon's process takes them in place, a turn under way included, and the session's `settings` change at once. Devices get a `launch.settings_changed` notice; if Claude Code refuses one, or doesn't answer within 30 seconds, a `launch.settings_failed` notice ("Claude Code didn't take the new settings (…). It keeps running with its previous settings.", `claude_settings_refused`) and the settings go back. Settings changed while no process runs, or while one is being let go of, go to the next process as its flags. While the Mac has the conversation, the result and the notice say `claude_settings_later` instead.
- **Codex** answers ok with "applies from the next turn". `settings` change at once, with a `launch.settings_changed` notice ("The new settings apply from Codex's next turn."), and the next turn the daemon starts names them (its `turn/start`). A turn under way goes on with what it started with. A turn Codex refuses for them drops its instruction with Codex's error (`codex_turn_refused`), and the settings stay.

Launch commands are a paired device's. From a local client they are refused (`not_allowed`) unless the daemon's config allows it for development (`[launch] dev_local_clients`, [02](02-agent-adapters.md#limits)).

### Slash commands

A device offers a session's slash commands in its composer. How each one runs, and how the daemon reads what the agents offer, is in [02-agent-adapters](02-agent-adapters.md#slash-commands).

**The list.** `commands.list` names the session (`s`), which must be known and rc on (`no_session`, `rc_off`). It answers with `data`:

```json
{"commands": [
  {"name": "compact", "description": "Free up context by summarizing the conversation so far",
   "hint": "<optional custom summarization instructions>", "kind": "builtin", "run": "daemon"},
  {"name": "model", "description": "Set the AI model for Claude Code", "hint": "<model>", "kind": "builtin",
   "run": "none", "why": "launched_only"},
  {"name": "hello", "description": "Say hello to someone", "hint": "<name>", "kind": "custom", "source": "project",
   "run": "agent"},
  {"name": "sub:deep", "kind": "custom", "source": "plugin:tools", "run": "none", "why": "user_only"}],
 "fresh_at": 1765700000100}
```

- `name` is without its `/` (Claude Code) or `$` (Codex); `description` (absent when empty) is one line, and `hint` says what the arguments are.
- `kind` is `builtin` or `custom` (commands and skills). A custom one's `source` says where it comes from: `project`, `user`, `synced`, a Codex skill's scope (`repo`, `user`, `system`, `admin`), or `plugin:<name>`.
- `run` says how it runs, and what the device sends when it is chosen:

| `run` | The device sends |
| --- | --- |
| `agent` | `prompt.send` with `command` (below) |
| `daemon` | `session.command` (below) |
| `settings` | `launch.settings` with the value chosen (`/model`, `/effort`); for `plan`, the permission mode `plan` with no choice to make |
| `new_session` | `session.end`, then `launch.start` in the session's directory with its settings (`/clear`, `/new`) |
| `none` | Nothing: listed so the user learns it exists. `why` says why: `launched_only` (only a session launched from a device runs it) or `user_only` (its author keeps the model from invoking it, so it runs only typed at the Mac) |

- A `run` or `why` the app doesn't know is taken as `none`. `plan` is `run: settings` so that an app that doesn't know it still has the settings to set it in.
- `fresh_at` is when the daemon read the agent's list (daemon time, ms). It is kept for 10 minutes; a request after that reads it again, which can take up to 15 seconds.
- A list that can't be read, and none read before, is `unavailable` ("the agent's commands couldn't be read").
- `commands.list` goes over a channel only, isn't stored, and runs again when repeated. A daemon that doesn't know it answers `unsupported`: the app then offers `/model` for a launched session (by `launch.settings`) and sends anything else as text.

**A command the agent runs.** `prompt.send` with `command` (`{"name": "hello", "args": "Carol"}`; `args` absent when empty) sends an instruction that runs a command of `run: agent`. Its `text` is what the device shows meanwhile (`/hello Carol`). The daemon delivers `/<name> <args>` or `$<name> <args>`, and its `message.user` carries `command` and that `text`.

- A name that isn't a command of `run: agent` in the session's list is refused (`bad_command`, "the agent can't run this command from a device"). The list must have been read in the last 10 minutes; if it wasn't, the daemon reads it first, and one that can't be read refuses the instruction (`unavailable`, "the agent's commands couldn't be read"). Arguments over 2,000 characters, or with control characters, are `bad_request`.
- An older daemon ignores `command` and delivers `text`, which the model reads the same way.

**A command the daemon runs.** `session.command` names the session (`s`), the built-in (`name`) and its arguments (`args?`):

```json
{"t": "cmd", "id": "7", "command_id": "0193…", "sent_at": 1765700000123, "op": "session.command",
 "s": "claude:b337…", "name": "compact", "args": "keep the API decisions"}
```

- `context`, `usage` (Claude Code), `review` (Codex), `btw` and `diff` (both) run for any session that is rc on, and a command that is fresh (`rc_off`, `stale`), even while a turn runs. They answer ok with "running; what it says follows in the session". What the command said then comes as a `command.output` event, stored in the session's log like any event: `command_id`, `name`, `args` (absent when empty: `btw`'s question, `review`'s instructions) and `text`, Markdown of at most 32,768 characters, or with `format: "diff"` a unified diff of at most 64 KiB (`diff`; "Not a Git repository." or "No changes." are Markdown). A `format` the app doesn't know is shown as plain text. If it said nothing or failed, a `command.failed` notice says why ("/context failed (it didn't finish in time).").

```json
{"t": "event", "s": "codex:019b…", "seq": 17, "at": 1765700000900, "kind": "command.output", "command_id": "0193…", "name": "diff",
 "text": "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1,2 @@\n hello\n+world\n", "format": "diff"}
{"t": "event", "s": "claude:b337…", "seq": 18, "at": 1765700001000, "kind": "command.output", "command_id": "0193…", "name": "btw",
 "args": "which file holds the config?",
 "text": "`daemon/crates/denrei-daemon/src/config.rs`."}
```

- `btw` needs a question (`bad_request`, "say what to ask after the command").
- `compact` runs only for a launched session (`not_launched`, "only sessions launched from a device can run this command") that is rc on, and a fresh command. Like the launch commands, it comes from paired devices; a local client gets `not_allowed` unless the config allows it. It answers ok with "compacting". For Claude Code it is queued as the instruction `/compact <args>`, taken on the terms of `prompt.send` (`queue_full`; queued with `queued_at_mac` while the conversation is open at the Mac; `busy` while the daemon lets go of it after a turn), and the daemon's process runs it when it is next idle, starting the process first if none runs; devices then get a `command.compacted` notice ("Compacted the conversation: 27.7k → 6.8k tokens."). For Codex it is queued as an instruction too, on the same terms, and run in its turn as the thread's own compaction (`thread/compact/start`, [02-agent-adapters](02-agent-adapters.md#commands-the-daemon-runs)); devices then get a `command.compacted` notice ("Compacted the conversation."), and a compaction Codex refuses is `discarded` with its error.
- Any other name, or one the session's agent doesn't have, is `bad_command` ("this session doesn't offer this command"). Arguments as for `prompt.send` (`bad_request`). `args` is used by `compact` (Claude Code: the instructions for the summary), `btw` (the question) and `review` (what to review, in place of the uncommitted changes); the others ignore it.
- `session.command` is stored and de-duplicated like other commands, and goes over a channel only.

### Side chats

A side chat is asked beside the session's conversation, which never sees it ([02-agent-adapters](02-agent-adapters.md#side-chats)). A Mac that has them says so in its `welcome` (`host.side_chat`). A device sends these commands to no other, which would answer `unsupported`. They go over a channel only, and are stored and de-duplicated like other commands.

```json
{"t": "cmd", "command_id": "0193…", "sent_at": 1765700001000, "op": "side.ask", "s": "codex:019b…",
 "side": "5f0c1a3e-…", "text": "which test covers this?"}
{"t": "event", "s": "codex:019b…", "seq": 19, "at": 1765700001100, "kind": "side.updated", "side": "5f0c1a3e-…",
 "command_id": "0193…", "state": "asking", "question": "which test covers this?"}
{"t": "side.partial", "s": "codex:019b…", "side": "5f0c1a3e-…", "command_id": "0193…", "text": "`parses_dates` in"}
{"t": "event", "s": "codex:019b…", "seq": 20, "at": 1765700003100, "kind": "side.updated", "side": "5f0c1a3e-…",
 "command_id": "0193…", "state": "answered", "answer": "`parses_dates` in `date.rs`."}
```

- **`side.ask`.** `side` names the side chat within its session: an id the device makes (a UUID; at most 64 letters, digits and `-`, else `bad_request`), new for a new side chat. `text` has 1 to 8,000 characters (`bad_request`, `side_length`). It needs a session that is rc on, and a command that is fresh (`rc_off`, `stale`), and is taken while a turn runs or the conversation is open at the Mac. While a question of the side chat, or two of the session's, are on their way it is `busy` (`side_busy`). The answer is ok "asking beside the conversation" (`side_asking`).
- **`side.updated`** says how a question stands, by the `command_id` of its `side.ask`: `asking` with `question`; then `answered` with `answer` (Markdown, at most 32,768 characters), `failed` with `reason` and `detail` ([Text codes](#text-codes)), or `cancelled`. Every device gets it, so all show the same side chats, and any may ask in one.
- **`side.partial`** has all of the answer so far, Markdown, for Codex: each replaces the one before. It isn't an event: it isn't logged or replayed, and the `answered` event has the whole answer. Its last word may be missing, and more of it where a key block isn't complete, since a secret is known for one only once it is whole ([06-security](06-security.md#masking)). With `redact_extra_patterns` configured none is sent: what the user's own patterns match can't be told of a part. One for a question that isn't `asking` is ignored.
- **`side.cancel`** ends question `asked` (the `command_id` of its `side.ask`), if it is still on its way. Otherwise it does nothing, whatever else is asked in the side chat by then, and the answer is ok "nothing is running". **`side.clear`** ends it too, and the daemon forgets the side chat: `cleared`, with the `command_id` of the `side.clear`. Both are taken for an ended session too.

### Background tasks

What an agent runs beside its turn ([02-agent-adapters](02-agent-adapters.md#background-tasks-on-a-device)). A summary's `background` and `subagents` name what runs; these commands say more of it, and end it. All go over a channel only. A field is named `task` because `id` is the command's own.

**The list.** `tasks.list` answers for any session the daemon knows (`no_session` otherwise), an ended one included, with `data.tasks`: what runs, here or at the Mac, oldest first, then what is scheduled, then what has ended, the latest first.

| Field | Meaning |
| --- | --- |
| `id` | As in the summary |
| `kind` | `shell`, `subagent` or `schedule` |
| `state` | `running`, `scheduled`, `done`, `failed`, `stopped`, or `ended` when how it ended isn't known |
| `title?` | What the agent said it does, or its command line; a schedule's prompt |
| `command?` | A command's line, when it is more than `title` (4,000 characters at most) |
| `agent_type?` | A subagent's type |
| `started_at?`, `ended_at?` | ms since the Unix epoch, as far as the daemon knows |
| `exit?` | A command's exit code |
| `by?` | `mac` for one started at the Mac, `unsure` for one that may have been; absent for the session's own |
| `can_stop?` | `task.stop` ends it. Absent for a subagent the running turn waits for, which `turn.stop` ends |
| `calls?`, `tool?` | A subagent that runs: how many tools it has called, when the daemon saw it start, and the one it waits for |
| `next_at?`, `recurring?` | A schedule: when it comes next, and whether it comes again and again |
| `cancel?` | A schedule: what `schedule.cancel` does. `together` cancels every one that says so; `ask` has the agent cancel it, in a turn |

**The output.** `task.output` answers with `data`: `text` (8 KiB at most, plain and masked), `truncated?` (there was more before it), `binary?` (it isn't text, and `text` is empty) and the task's `state`. Refused: `not_found` for a task the Mac doesn't know, `no_output` when nothing was kept of one that ended, `unavailable` when it can't be read at the moment. The list leaves out the command lines of older tasks when it would be too long. A device asks again while it shows the output or the log of a task that runs, and for the list while it shows a subagent that runs, and not otherwise.

**A subagent's log.** `task.log` answers with what subagent `task` was told, did and said, running or ended. Without more it is the latest of it; with `after`, an item's `id`, only what comes after that item; with `before`, what comes right before it. `data` has the `items`, oldest first, at most 40 and about 96 KiB; `earlier?` (there is more before the first); `gap?`; and the task's `state`.

| Field of an item | Meaning |
| --- | --- |
| `id` | Names it in the next `task.log`, and says nothing else |
| `kind` | `prompt` (what it was told), `text` (what it said, Markdown) or `tool`. A device leaves out a kind it doesn't know |
| `at?` | ms since the Unix epoch |
| `text?` | A `prompt`'s or `text`'s, cut to 12,000 characters |
| `name?`, `summary?`, `input?`, `diff?`, `diff_detail?` | A tool's, as in `tool.started`; long strings in `input` are cut |
| `ok?`, `excerpt?` | As in `tool.finished`. Without `ok` it runs, or how it went isn't known |
| `open?` | It still runs, and the item changes once more |

- A device that follows a log asks with the `id` of the last item before the first `open` one, or of the last item when none is, and puts the answer in place of all it has after that item. When that is before every item it has, it asks without `after`.
- Once in a while, and when the subagent has ended, it asks for the latest page whole, and puts it in place of what it has from the page's first item on: Codex may list a call late, before others that are over already.
- `gap` says that the items don't follow `after`: more came than fits, or the daemon doesn't find the item. They replace all the device has. Without a `gap`, an answer to `after` says nothing of `earlier`.
- Refused: `not_found` for what isn't a subagent of the session, `unavailable` when the log can't be read. A device that has nothing of the log then shows `task.output`, as it does with a daemon that doesn't know `task.log` (`unsupported`).

**Stopping.** `task.stop` ends `task`, or without it all that run and are the session's. It is answered once they are over: ok, also when they were already (`task_over`), or after 3 seconds `still_runs`. A repeat of a stop of all ends nothing more, and says how the first went by then. One started at the Mac, or that may have been, is refused (`of_mac`) unless `mac` is true, with which the device says that the user knows.

**Schedules.** `schedule.cancel` is a command as any other, with its result stored. `together`: ok with `schedule_cancelling`, or with `schedule_after_turn` during a turn, whose end it waits for; a `schedule.cancel_failed` notice when Claude Code refuses it. `ask`: it queues an instruction, and is answered as its `prompt.send` would be; `prompt.state` and `message.user` name its `command_id`. `not_found` when it isn't scheduled any more. The summary's `background` shows what is left.

A daemon that doesn't know these commands answers `unsupported`: the app then shows what the summary names, and stops nothing by itself. An older app stops a turn, and ends a session with all it runs.

### Attachments

Images and videos a device sends with an instruction are uploaded first, then named by id in `prompt.send` or `launch.start`. How they reach the agent is in [02-agent-adapters](02-agent-adapters.md#attachments).

**Upload.**

- `attach.begin` declares the file: `mime` (`image/jpeg`, `image/png`, or `video/mp4` where the `welcome` has `host.video_bytes`; another type is `bad_request`), `bytes` (1 to 10,485,760, for a video to `host.video_bytes`, 52,428,800; outside that `too_large`) and `sha256` (64 lowercase hex digits).
- The result is `{"attachment_id": "…", "received": 0}`. The id is 16 characters of lowercase base32 (`a`–`z`, `2`–`7`), and `received` is how many bytes the daemon has.
- `attach.chunk` sends `data` from `offset`, in order. An `offset` above `received` is refused (`bad_offset`, with `data.received`). Bytes the daemon already has are skipped, and data past `bytes` is `bad_request`. A chunk that arrives while another step of the same upload is under way is `busy`.
- `received` counts only bytes written to disk (synced) and recorded. After a crash, the daemon takes the smaller of the recorded count and the partial file's size, and forgets an upload whose partial file is gone.

**End of upload.** `attach.end` needs all bytes (`incomplete` otherwise). It then checks:

- the SHA-256 (`checksum` otherwise: the upload is dropped);
- that the file is an image of the declared type, at most 8,192 pixels on each side and at most 256 MiB once decoded, that is 8,192 × 8,192 pixels of 8-bit RGBA; a 16-bit image that large is too large (`bad_image` otherwise: dropped too);
- for a video, that the Mac can cut stills out of it, and that it is at most 8,192 pixels on each side (`bad_image` too).

It returns the attachment object; a repeated `attach.end` returns it again. Two failures keep the upload:

- `busy`: the Mac is checking other images, or the check took longer than 10 seconds (25 for a video). Try again shortly.
- `storage`: the file couldn't be read. `received` goes back to 0, and the upload is sent again from the start.

**Resuming.** After a reconnect, the device sends `attach.begin` again, with a new `command_id`. An upload of the same device with the same `mime`, `bytes` and `sha256` that is still in progress, or ended and not yet used, is resumed. It keeps its `attachment_id`, and `received` says where to go on: `bytes` once it has ended, and then `attach.end` returns the object without sending anything again. There is no separate status query.

**Limits.**

| Limit | Value | Beyond it |
| --- | --- | --- |
| Per device, uploads in progress or ended and unused, with a video's stills once they are cut out | At most 12, together at most 64 MiB | `attach.begin` is `limit` |
| All attachments on the host | 2 GiB | `attach.begin` is `limit` |
| Per session, uploads and the agent's images together | 256 MiB | A `prompt.send` whose new attachments would go past it is `limit`; agent images past it aren't stored |
| An upload not used | Deleted an hour after its last `attach.begin`, `attach.chunk` or `attach.end` | Its id is then unknown (`not_found`) |

A device that won't send an upload after all (the user removed it, or dropped the draft) discards it at once with `attach.discard`.

**Use.** `prompt.send` and `launch.start` take up to 6 ids; more, the same id twice, or more than one video is `bad_request`.

- Each must be an ended upload of the same device that isn't used by another session or launch (`bad_attachment` otherwise). One already used by the same session can be used again.
- From then on, it belongs to that session (for `launch.start`, to the launch, and to its session once bound), and is deleted with it ([02](02-agent-adapters.md#attachments)).
- Attachments are channel only: not in sealed messages.

#### Attachment object

`{"id", "mime", "bytes", "width", "height", "thumb"?, "seconds"?}`, as in `attach.end`, `message.user` and `tool.finished`.

- `thumb` is a JPEG preview the daemon made (long edge at most 256 pixels), base64, at most 16 KiB encoded, so six fit in one event. It is absent when it couldn't be made small enough. A video's is its first still.
- `seconds` is how long a video is, rounded, at least 1. Images have none.
- `message.user` leaves the previews out when its text is long: the masked text and the previews together over 192 KiB. A text over 192 KiB once masked is shown shortened in `message.user`; the agent gets all of it.
- Images and these fields aren't masked ([06-security](06-security.md#masking)).
- `message.user` lists the attachments of a device's instruction when it is delivered. `tool.finished.image` is an image the agent read or a tool returned, stored by the daemon ([02](02-agent-adapters.md#mirroring)).

**Download.** `attach.get` returns `{"attachment_id", "mime", "bytes", "sha256", "offset", "data"}` with up to 131,072 bytes from `offset` (`bad_offset` at or past `bytes`). A device repeats it with `offset` + the number of bytes `data` decodes to, until it has `bytes`, and checks `sha256`. Any paired device can get an attachment that a session's events name, and a device can get its own uploads. Others, and deleted ones, are `not_found`.

### Files a reply names

Agents make pages and images on the Mac and say so in their reply. The daemon looks for them when it writes the `message.assistant`, and lists in `files` those that are there, so a device can open them:

```json
{"path": "/Users/me/src/sales/reports/november.html", "mime": "text/html", "bytes": 6120}
```

**What is listed.** Files the text names, in its order, at most 6 of them, each once.

- **Types**, by the name's ending: pages (`text/html`, `image/svg+xml`) and images (`image/png`, `image/jpeg`, `image/gif`, `image/webp`, `image/heic`). A device leaves out a type it doesn't know.
- **Names**: the target of a link (`file://` too), what is set as code, or a word with such an ending, in Japanese text without spaces too; not a part of a web address. A line number after the name is ignored. At most 60 names of a text are looked for, in the text as devices get it, masked.
- **Where**: an absolute path, one from `~`, or one from the session's directory. A relative name that isn't there is looked for among the last 60 pages and images that the session's tools were called with since the daemon started (a file's path, or a word of a command), the latest first: a reply often gives only the name of a file made in another directory.
- **Not listed**: a file that is empty, or over 20 MiB; Denrei's own copies of images; and one in a network directory (`/net`, `/home`, `/Network`), or on a volume (`/Volumes`) that isn't the session's own, since looking there may hang. When looking takes over half a second, as when a link leads to such a place, none is listed.
- `bytes` is the size at that time. The file may change or go later.

**Reading.** `file.get` names the event (`s`, `seq`) and the `path` as its `files` gives it. It returns `{"mime", "bytes", "version", "offset", "data"}`, with up to 131,072 bytes from `offset`, base64. The file is read as it is on the Mac now. A device repeats it with `offset` + the number of bytes it got until it has `bytes`. `version` changes when the file does, so a device that gets another `version`, or `bad_offset` on the way, starts again from 0.

With `asset`, it reads a file that a `text/html` page at `path` needs to look right: a relative path from the page's directory. The file must be in that directory or below it, links followed, with nothing hidden (`.git`) on the way. It must be an image (also `ico`, `avif`, `bmp`), a style sheet, a script, a font (`woff`, `woff2`, `ttf`, `otf`), or sound or video (`mp4`, `webm`, `mp3`, `m4a`, `wav`), by its ending; not data (JSON) and not another page.

| Refusal | When |
| --- | --- |
| `not_found` | The event isn't in the log any more or doesn't name `path`, the file is gone or leads to another type, or `asset` isn't one a page may have |
| `too_large` | The file is over 20 MiB now |
| `bad_offset` | `offset` is at or past the end (0 never is) |
| `busy` | The file couldn't be read within 15 seconds. macOS may be asking at the Mac whether Denrei may read that folder |

Files aren't masked ([06-security](06-security.md#masking)), and the daemon keeps no copy.

### Vocabulary

`vocab.get` gives the app words to bias on-device speech recognition toward the project's own names. With `s` (a session, rc on or not) or `path` (a launch candidate of either agent; another path is `not_found`), it returns `{"terms": [...], "partial"?: true}`: at most 500 terms of 2 to 64 characters, in this order:

1. the current Git branch, then up to 50 local branches, most recently committed first;
2. for `s`, up to 200 identifiers from the changed lines of the session's last 50 diffs (at most 2 MiB of them, as mirrored, so masked text is never a term): words of letters, digits and `_` not starting with a digit, other than common keywords (`let`, `return`, `self`, …), most frequent first;
3. file and directory names from `git ls-files` (names, and file names without their extension), shallow paths first.

Git runs in the session's `cwd` (or `path`) off the engine lock. Each command has a 3-second limit and at most 8 MiB of output read, with `core.fsmonitor` off and no optional locks. A directory that isn't a Git work tree gives only identifiers. `partial` is true when a limit cut the list short. Terms aren't masked: they are the user's own names, like candidate paths.

### host.usage

How much of the Mac is in use, for the Mac's page in the apps ([07-ios-app](07-ios-app.md#macs)). The result's `data`, with sizes in bytes:

```json
{"cpu": 0.24, "memory": {"used": 11703000000, "total": 17179869184}, "disk": {"free": 95000000000, "total": 494384795648}, "battery": {"charge": 0.58, "plugged_in": true, "charging": true}}
```

- `cpu`: the share of the CPU, all cores together, that was in use since the last `host.usage` of any device: 0 to 1. The first question after 10 s without one has no `cpu`, as there is nothing to count from; a second one half a second later has it. Questions less than 0.2 s apart get the same.
- `memory`: `used` is Activity Monitor's Memory Used: that of apps, wired and compressed.
- `disk`: the volume macOS is on. The free space is shared by the volumes of an APFS container, so it is that for the user's files too. Absent when it can't be read.
- `battery`: the one in the Mac, not a UPS's. `charge` is how full it is, 0 to 1; `plugged_in`, that the Mac runs on its power adapter; `charging`, that the battery is being charged, which one that is full, or held below that by macOS, isn't. Absent on a Mac without one, and from an older daemon.

The daemon measures only when it is asked, and keeps nothing: a device that shows how the use changes asks every 2 s and keeps the answers itself. The figures come from the `sysinfo` crate, but for the disk's (`statfs`) and the battery's (IOKit's power sources). `unavailable` when they can't be read. Channel only. An older daemon answers `unsupported`.

### Sealed one-shot messages

A device that has no channel to the Mac can still send it one **sealed message** through the relay, and get one sealed message back in the reply ([04-transport](04-transport.md#relay), [06-security](06-security.md#sealed-messages)). The relay request's `message` is `b64url(device_id || sealed)`: the sender's 16-byte id, then the message sealed to the host. The reply is sealed to the device's box key, with the host's signature. A device sends under its own grant; the daemon takes a message only from the paired device whose signing key is the grant's `sender`. A reply longer than 8 KiB of text isn't sent.

Under a device's grant, the daemon takes:

| `t` | Reply |
| --- | --- |
| `cmd` | The command's `result` |
| `rtc.offer` | `rtc.answer`, `rtc.reject`, or none ([Signaling messages](#signaling-messages)) |
| `unpaired` | `unpaired.ack` ([Unpairing](#unpairing)) |

Anything else is dropped without a reply. A reply goes back only while the device is still paired in the enrollment its message was opened with, except for one that tells it of its removal.

**Commands.** The plaintext of a sealed command is `{"t": "cmd", ...}`: one command, as above, with `command_id` and `sent_at`. An `id` is ignored. A sealed command without a `command_id` (or with one over 64 characters) is dropped without a reply.

**Revision.** A sealed command carries `rev`, the revision it was written in; absent means 1. The daemon refuses one of a revision it doesn't speak with `outdated` ([Sealed messages](#sealed-messages)).

**Enrollment.** Every sealed message a paired device sends carries `enrollment`: the integer from `paired` or `welcome`. That covers commands and signaling alike, but not `pair.offer`, which comes before the enrollment exists. The daemon drops a sealed message whose `enrollment` is missing or isn't the one it holds for the device, without a reply. So a message sealed for an enrollment that was revoked can't act on a later one made with the same signing key ([06-security](06-security.md#sealed-messages)).

From a device whose latest enrollment was revoked, a sealed message made for that enrollment is opened with its revoked key, and only what concerns the removal is taken: a fresh `unpaired` is acknowledged again (an earlier `unpaired.ack` may have been lost); a repeated `unpaired`, and an `unpaired.ack`, get no reply; anything else (an offer, a command) runs nothing and gets the reply `{"t": "unpaired", "enrollment": …}` as a signaling message, which tells the device that the Mac removed it.

**Handling.** The daemon handles a sealed command like a channel command.

- **De-duplication.** The same `command_id` de-duplication (`commands_seen`) covers both, so a command that arrives once sealed and again on a channel runs once.
- **Result.** Its result goes back in the reply. It is also stored for the device and sent as a `result` on a channel: right after `caught_up` on a new one, or when a channel whose transport was lost is resumed. The daemon forgets it once the device has acknowledged the record that carried it, or after 7 days; a result a channel loses goes to the next channel.

**Allowed commands.**

| Command | Required in a sealed message |
| --- | --- |
| `prompt.send` | `epoch` and `after_seq`; no `attachments` |
| `approval.decide` | `digest` |
| `turn.stop` | `gen` |

One of these commands that is malformed or lacks a required field is `bad_request`. An `op` the daemon doesn't know is `unsupported`. Any other command is refused (`not_allowed`): `session.rc_off`, `session.rename`, `session.close`, `session.release`, `session.take_over`, launch commands (`launch.candidates`, `launch.history`, `launch.models`, `launch.defaults`, `launch.start`, `launch.settings`, `session.end`), `commands.list`, `session.command`, `attach.*`, `vocab.get` and `notify.set` are channel only.

**Freshness.** A sealed command whose `sent_at` is more than 10 minutes before the daemon receives it, or more than 1 minute after, is refused with `stale`. This is on the daemon's own clock: there is no channel to give an offset.

**Binding to what the user saw.** A sealed command is bound to what the device showed:

- a reply to the rc epoch and to the event it answers. The daemon refuses it after a new rc on, once the PC has started a newer turn, or once a stop the same device sent later has arrived;
- a stop to the turn that was running;
- a decision to the digest of what the approval showed ([approval.requested](#approvalrequested)).

Sealed messages keep no order, so a later stop can arrive before an earlier reply; the reply is then refused with `stopped`. `sent_at` is the time of the user's action.

### Signaling messages

Signaling messages are sealed messages that set up the internet path or end a pairing. A device sends them through the relay, and the host's come back in the replies ([04-transport](04-transport.md#signaling)).

| `t` | Direction | Fields |
| --- | --- | --- |
| `rtc.offer` | device → host | `attempt` (16 bytes), `ice` (below), and `forward` for an attempt through a hub: the target's address as `"<IPv4>:<port>"` or `"[<IPv6>]:<port>"`, a plain literal with no zone ([04-transport](04-transport.md#through-a-hub)). A daemon that isn't a hub drops an offer with `forward`, with no reply |
| `rtc.answer` | host → device | `attempt`, `ice` |
| `rtc.reject` | host → device | `attempt`, `code`: `busy` (too many attempts), `pairing_closed` (a `pair.offer` whose ticket is no longer open to it), `unreachable` (a hub that couldn't connect to the `forward` address) |
| `pair.offer` | device → host, during pairing | `attempt`, `ice`, `ticket` (`SHA-256(T)`, 32 bytes), `sign_key`, `box_key` (65-byte SEC1 each), `proof` (32 bytes). Sent under the pairing link's grant ([pair.offer](#pairoffer)) |
| `unpaired` | device → host | The device unpairs itself ([Unpairing](#unpairing)). The host revokes the enrollment the message names, exactly as at the Mac, and replies `unpaired.ack`. The device sends it again, with backoff, until the acknowledgement comes (in a reply, or on a channel opened to unpair) or the pending unpairing ends ([06-security](06-security.md#unpairing)) |
| `unpaired` | host → device | `enrollment`: the Mac removed the device. The reply to any other message from a device whose latest enrollment was revoked. The device checks it with the pinned host key and its enrollment, and removes the host |
| `unpaired.ack` | host → device | `enrollment`: acknowledges the device's `unpaired` for that enrollment |

**Freshness.** Every signaling message has `id` (16 random bytes) and `expires` (Unix time in seconds, at most 10 minutes ahead). The host's own messages expire 8 minutes ahead, except that an answer keeps the `expires` of its offer, and a rejection takes the earlier of that and 60 s from the daemon's clock.

- Receivers drop expired messages, and messages that expire later than 10 minutes ahead, with a minute's allowance for clocks.
- They drop ids they have seen in the last 10 minutes or before the message expires. The daemon keeps each id it has seen in its database until the later of its message's `expires` and 10 minutes after it arrived, so a restart doesn't make a message fresh again.
- The daemon keeps at most 4096 ids. While that many are kept, it drops new signaling messages.
- A `pair.offer` takes a place only once its ticket and proof check out.

#### The ice object

`ice` is compact: `{"u": ufrag, "p": pwd, "fp": SHA-256 certificate fingerprint (32 bytes), "c": candidates}`. Each side applies it directly to its WebRTC session, with no SDP ([04-transport](04-transport.md#ice)).

- Each candidate is a string `"<foundation> <component> <priority> <ip> <port> <type>"`, UDP only, in the order `denrei-rtc` lists them.
- Only candidates of the classes that may be signaled are sent ([04-transport](04-transport.md#ice)).
- A `srflx` candidate is sent without its related address (the local address it was mapped from): the string has no field for it, so a private address never appears in signaling.

**Limits.** These are checked on offers and answers before anything reaches str0m, and `denrei-rtc` generates values within them. An `ice` that breaks any of them is malformed: the message is dropped, with no answer and no reservation. An ice-char is one of `A-Z`, `a-z`, `0-9`, `+` and `/`.

| Field | Rule |
| --- | --- |
| `u` | 4 to 32 ice-chars |
| `p` | 22 to 64 ice-chars |
| `fp` | Exactly 32 bytes |
| `c` | At most 8 strings, each at most 128 bytes, with exactly six fields separated by single spaces |
| foundation | 1 to 32 ice-chars |
| component | `1` |
| priority | A decimal from 1 to 4294967295 |
| ip | An IPv4 address (four decimal octets) or an IPv6 address, as a plain literal: no zone, no brackets |
| port | A decimal from 1 to 65535 |
| type | `host` or `srflx` |

Decimals have no sign and no leading zeros. A candidate that is well formed but of a class that isn't signaled is dropped without making the `ice` malformed.

#### Offers and answers

- The daemon answers an `rtc.offer` only from a paired, non-revoked device, while its internet path runs.
- **Size.** The sender checks that the offer fits a relay request's `message` (6 KiB of base64url), and the daemon that its answer fits a reply (8 KiB).
  - If an offer or answer doesn't fit, it drops candidates from the end of `ice.c`. It keeps at least one candidate for each address family it has: a server-reflexive one if it has one, and otherwise a global host one. If even that doesn't fit, the attempt fails.
  - Frames never travel through the relay: a frame, such as a large `welcome`, travels only on the data channel once it opens.

#### pair.offer

A `pair.offer` lets a device that isn't paired yet start an internet attempt to pair. It is sealed to the host by the device named by `sign_key` ([06-security](06-security.md#sealed-messages)), and sent under the pairing link's grant, whose sender is the ticket's pairing relay key ([06-security](06-security.md#pairing)). The daemon answers it only while pairing over the internet is on, for the open ticket, and only if the proof is valid:

```
proof = HMAC-SHA-256(T, "denrei-pair-offer/2" || attempt || sign_key || box_key)
```

`attempt` is the 16 raw bytes, and the keys are 65-byte SEC1. The answer comes back in the reply to the relay request, sealed to `box_key`.

**Checks.** Before reserving anything, the daemon checks:

- that the grant's `sender` is the pairing relay key of the open ticket;
- that the message opens as sealed to the host, with the signature of `sign_key`, whose id is the `device_id` before the sealed message;
- that `ticket` is `SHA-256(T)` of the open ticket;
- that `box_key` is a valid key other than `sign_key`;
- that `proof` is valid;
- that `ice` is well formed ([Limits](#the-ice-object)). Candidates dropped by their class ([04-transport](04-transport.md#ice)) aren't errors, but an `ice` with no usable candidate is.

A message that fails any check is dropped without reserving anything, and gets no reply.

**Reservation.** One rule, applied atomically per ticket: the live ticket has at most one reservation, for one `(attempt, sign_key)`.

- An offer that passes every check but finds the live ticket used up, expired or reserved for another attempt gets `rtc.reject` with `pairing_closed`. One beyond the limit on open attempts gets `busy`. Neither reserves anything.
- Only a valid `m3` on the data channel of that same attempt consumes the ticket. After that, a pairing that fails or drops needs a new ticket.
- The reservation is released only for that same ticket and attempt, when the attempt closes before that `m3`. The ticket is then open again. A late close of an attempt never releases or consumes another reservation or another ticket.
- If a local pairing handshake proves `T` first (a valid `m3` on the local path), it consumes the ticket, and the reserved attempt is closed. An answer still being gathered then goes back as no reply.

**Repeats.** The device may send the same attempt again (the same attempt id and `ice`, with a new `id`) while its deadline holds and no answer came. A repeat must carry the same ticket and keys, and the ticket must still be held for the attempt; the daemon then replies with the attempt's answer, with a fresh `id` and the original `expires`, keeping the same sockets, `ice` and deadline ([04-transport](04-transport.md#signaling)). Once the attempt has failed or its deadline has passed, the device needs a new attempt, and a new ticket.

**Binding to the pairing.** The pairing handshake that follows on the data channel must use the `device_id` of `sign_key`, and the `pair` message must carry the same keys; otherwise the pairing fails.

## Versions and compatibility

The iOS app and Denrei for Mac are updated apart: the app from the App Store, often by itself, and the Mac app when the user installs an update it offers. So either one may be newer for a while. This section says what may change without breaking the other side, how each side says what it speaks, and what the user sees when the two don't fit.

### Revisions

The application messages have a **revision**, an integer. This document describes revision 1.

- Each side says which revisions it speaks: `rev`, its own, and `min_rev`, the oldest it still speaks. The app sends them in `hello` and `pair`; the daemon in `welcome`, `refused`, `pair.host` and `paired`. A sealed command carries `rev` alone: the revision it was written in.
- An absent (or null) `rev` is 1. An absent `min_rev` is the side's `rev`, and a `min_rev` above `rev` reads as `rev`. Either one that isn't an integer from 0 to 2^32 − 1 makes the message malformed.
- Two sides fit when each one's `rev` is at least the other's `min_rev`. They then speak the lower of the two `rev`s. Otherwise the side whose `rev` is below the other's `min_rev` is too old.
- **The window.** The revision changes only with a breaking change; releases that only add things keep it, so any two of them work together. A side keeps speaking older revisions for as long as it can: it raises `min_rev` only when keeping a revision costs more than it is worth, and never above the revision before its own. So an app and a Mac one revision apart always work together, whichever is newer, and further apart they do too while `min_rev` allows.
- Today `rev` and `min_rev` are both 1 on both sides, which take them from `denrei-proto` (`revision.rs`), checked against the `revisions` test vectors.

### What changes without a new revision

An additive change keeps the revision. A receiver that doesn't know it ignores it or falls back as below, so an older peer keeps working:

- **Fields.** Both sides ignore fields they don't know, at every level of a message. A new field is optional, and its absence means what it meant before the field existed.
- **Message types.** After `hello`, the daemon ignores a message from a device whose `t` it doesn't know, and the app ignores one from the daemon. `hello` itself stays the first message.
- **Commands.** The daemon answers a command whose `op` it doesn't know with `unsupported` (detail `unknown_command`), under the command's `id` and `command_id`. The app says "Update Denrei for Mac to do this from this device." A known `op` with malformed fields is `bad_request`, also under its ids when they can be read.
- **Event kinds.** The app keeps an event of a kind it doesn't know, or of a known kind without its required fields, as unknown, and shows nothing for it.
- **Text codes and result codes.** The app shows a text whose code it doesn't know in the Mac's English, as it came ([Text codes](#text-codes)). A result code it doesn't know is a failure with that text.
- **Other values.** A new value of an existing field (a state, a mode) is additive only where this document says what a receiver does with one it doesn't know. Elsewhere it is breaking: add a field or a kind instead.

Anything else is breaking: removing or renaming a field or a message, making a field required, or changing what a field means or its type. A breaking change raises `rev`. A side that speaks both revisions writes, to a peer of the older one, what that revision says.

### When the two don't fit

**On a channel.** The daemon compares the `hello`'s revisions with its own before anything else. When they don't fit, it answers with `refused` in place of `welcome`, waits up to 3 s for the device to acknowledge it, and ends the channel:

```json
{"t": "refused", "code": "outdated", "message": "Denrei on this device is too old for this Mac; update it",
 "detail": {"code": "app_too_old"}, "rev": 1, "min_rev": 1}
```

`detail.code` names the side to update: `app_too_old` or `mac_too_old` ([Text codes](#text-codes)). The app also compares the `welcome`'s revisions with its own, and doesn't use a channel whose revisions don't fit. Either way:

- The app shows, on the Mac's card and its session screen, "Update Denrei on this iPhone." or "Update Denrei for Mac on <Mac>.", through later failed tries too, until a `welcome` fits. It opens no channel to that Mac, and commands waiting on one fail with that text. It tries again only when the user asks for it, when it comes to the foreground, and when the network changes.
- An app that doesn't know a refusal's code shows its English.
- The daemon notes a paired device it refused, and which side was too old, for its current enrollment, until that device's next `hello` fits. The note is kept in its database, so it outlasts a restart of the daemon; revoking the device, or pairing it anew, ends it. Denrei for Mac's menu shows "Update Denrei on <device>", by the device's current name, for each device that is too old, and once "A newer iPhone app needs this Mac's app updated" when a device is too new. A revoked device, or one paired anew since, isn't shown. The control socket's app `status` gives them as `outdated`: `[{"device": "<name>", "too_old": "device"}]`, `too_old` being `device` or `mac`. `denrei status` names them too, and `denrei doctor` warns of each, with the side to update ([08-setup-and-operations](08-setup-and-operations.md#denrei-doctor)).

**While pairing.** `pair` carries the app's revisions and `pair.host` the daemon's ([Pairing messages](#pairing-messages)). The daemon checks the request before it shows the words: when it doesn't fit, it answers `paired` with `ok` false, `code` `outdated` and the same texts, and its pairing window shows them. When `pair.host` doesn't fit the app's, the app cancels with `code` `outdated` and the side that is too old, and says which side to update; the Mac's pairing window then says so too ("Denrei for Mac on this Mac is too old for the device. Update Denrei for Mac."), where an older daemon says "Cancelled on the device." Nothing is stored on either side.

**In the handshake.** The version byte of `m1` and `r1` is apart from the revision, and changes only with the handshake itself. A new handshake version comes with a new revision, and the daemon keeps taking the previous one for as long as it speaks the previous revision. It refuses an `m1` of any other with an `abort` that names the side to update; an `r1` of another version gets "unsupported resumption version N", and the connection stays open for an `m1` ([Layers](#layers)). An abort is cleartext, so the app takes these two reasons only to show the update text: they change nothing it stores ([07-ios-app](07-ios-app.md#lifecycle)).

### Sealed messages

- **Sealed commands.** A sealed command carries the revision it was written in (`rev`). The daemon refuses one of a revision it doesn't speak with `outdated`, detail `app_too_old` or `mac_too_old`, and notes the device as it does for a channel. A `rev` that isn't a revision, or a command without an `op`, is `bad_request`. Its result reaches the device like any sealed command's.
- **Signaling messages** (`rtc.offer`, `pair.offer`, `unpaired` and the rest, in both directions) carry no revision, and change only additively. A reply the device can't open or read counts as no reply.
- **Relay objects** (grants and relay requests) carry `v`, 1. The gateway refuses any other.

### Terminal sessions, the plugins and the database

- **Sessions of a terminal.** The sessions a daemon sends are the ones it runs for devices (`surface` `launched`), and those of terminals and desktop apps that its database holds, ended (`rc` false). A daemon up to 0.1.4 follows sessions of terminals: `surface` `terminal` or `desktop`, with `rc` true while connected, and codes and notices of their own (such as `turned_off_at_pc`, `approval_at_pc`). Apps keep reading all of these, and a daemon keeps sending `surface`, `rc`, `status` and `synced`, and taking `session.rc_off` and `session.close`, for the apps that use them.
- **The agent plugins.** An installed plugin's `denrei hook` may be of another version than the daemon, in either direction. That it does nothing, within 2 seconds, holds for the binary the plugin's launcher picks: one of Denrei up to 0.1.4 that `DENREI_BIN` or `PATH` names asks the daemon, which answers it without output, and differs from this only for Denrei's own commands, marked prompts and an input that never ends ([02-agent-adapters](02-agent-adapters.md#the-agent-plugins)).
- **The event log.** Schema migrations run in order when the daemon starts. A database whose schema is newer than any this daemon knows, left by a newer Denrei for Mac, stops the start before anything is written: "the database is from a newer Denrei for Mac (schema 9, this one reads up to 8); update Denrei for Mac". Denrei for Mac shows it as its reason. The database is left as it was, so the newer app reads it again.

### Not built yet

Revision 1 is the only one, so these wait for the revision that needs them:

- The app writes its own `rev` in sealed commands. Once it speaks two revisions, it keeps each Mac's from `welcome` and writes the lower one.
- The daemon doesn't keep a device's revision for what it replies through the relay, so its replies stay additive until it does.

## Test vectors

`protocol/vectors/denrei-1.json` lets each implementation check its byte-level work against the others. It is built from fixed keys and nonces by the `denrei-proto` test `vectors`; each secret is `SHA-256("denrei-test-vector/" || label)`. It holds:

| Section | Contents |
| --- | --- |
| `keys` | The host and device identity keys and their ids |
| `handshakes` | Handshake transcripts (device and pairing mode), the derived keys and the fingerprint words; record encryption in both directions, with acknowledgements; a channel resumption (`r1` to `r4`, resent records, and after it a gap and a forged gap, both of which close only the transport) |
| `handshakes[].rejected` | What a device must refuse or accept in place of `m2`: the other `s` of `sigH` (accepted, same TH3), answers to an `m1` changed on the way (mode, device id, nonce), an answer signed by another host key, and an `eH` that isn't a valid uncompressed point; keys every receiver refuses; a record reflected to its sender |
| `sealed` | Sealed messages (HPKE base mode, P-256), as ciphertexts to open |
| `relay` | The relay objects and the bytes that are signed for them: a device grant and a pairing grant (their JSON and signed forms), a relay request and the `POST /v1/relay` body, a relay `message` (device id and sealed message), the host's proof on its connection (origin, nonce and the signed bytes), the pairing relay key derived from `T`, and the `pair.offer` proof |
| `notify` | The notification objects: a gateway key, a token and the address it is sealed in, what a notification says and the message it is sealed in, and the `POST /v1/notify` body, with the time they are good at |
| `local` | The local discovery tags, local frames, and frame headers a receiver refuses |
| `messages` | Application messages to decode, and to encode to the same JSON: `launch.start` with settings and without, and one that resumes, `launch.history` and its result, `launch.settings`, `launch.models` and its result, `launch.defaults` for a directory and for none, a `session.updated` of a launched session restarting with new settings and one compacting, one with default settings that says what it runs with, and one with background tasks and subagents, and a `launch.updated` with settings; `tasks.list`, `task.output` and `task.log` with their results, `task.stop` of one and of all, `schedule.cancel`; `commands.list` and its result, a `prompt.send` with `command` for each agent (`/hello Carol`, `$cgreet Frank`) and its `message.user`, `session.command` and its result, `session.close` and its refusal for a launch still running, a `command.output` (Markdown, a diff, and one with `args`) and a `command.compacted` notice; and texts with their codes: a queued and a refused result, a discarded instruction, a `session.disconnected`, a `launch.settings_failed` notice, a failed launch and an approval whose diff isn't available; a `hello` and a `welcome` with their revisions, and a `refused` for each side that is too old |
| `revisions` | Pairs of revisions (`ours`, `peer`, each with `rev` and `min_rev`, absent values included) and how they fit: the revision both speak, or which side is too old ([Revisions](#revisions)) |
| `texts` | One text of each [code](#text-codes): its English and its `detail`, as the daemon writes them, and `mac_app_only: true` on those the daemon writes only to the Mac app on the control socket (how a pairing ended, and why it couldn't start) |
| `rtc` | The compact `ice` encoding with candidate strings and their parsed fields (for round trips), candidate classes, malformed candidates and `ice` objects, and data channel fragments with message sequences a receiver refuses |

ECDSA signatures in the file happen to be deterministic (RFC 6979), but implementations may sign with a random nonce: check signatures by verifying them, not by comparing bytes. HPKE encapsulation is randomized, so sealed vectors are opened, not recreated. `DENREI_UPDATE_VECTORS=1 cargo test -p denrei-proto --test vectors` rewrites the file after a deliberate change.
