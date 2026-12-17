# 05. Protocol

Related ADRs: [0005](../adr/0005-p256-identities-and-e2e.md), [0009](../adr/0009-direct-connections-only.md)

## Layers

```
application messages (JSON)       hello, events, commands, results, chunks
records                           encrypted with the channel keys, sequence-numbered, acknowledged
handshake                         see 06-security
frames                            length-prefixed on a local TCP connection, or WebRTC data channel messages
```

The protocol is defined once, in `protocol/`: JSON Schemas for the messages, and test vectors for the handshake, channel resumption, records and sealed messages. The Rust crate `denrei-proto` and the Swift package `DenreiKit` both test against these vectors.

Protocol version: `denrei/1`. The handshake carries the version. A major mismatch fails the handshake with a message that names the newer side, so the user knows what to update.

## Records

After the handshake, each frame payload is one record:

```
u8   type        0x04
u64  seq         per direction, starting at 0. Also the AES-GCM nonce counter
u64  ack         the next seq expected from the peer: every seq below it was received
...  ciphertext  AES-256-GCM(key_dir, nonce = 4 zero bytes || seq, aad = "denrei/1" || channel_id || seq || ack)
```

Integers are big-endian. `ack` is exclusive: `ack = 3` acknowledges seq 0, 1 and 2. A record whose `ack` is above the number of records the receiver has sent is invalid. A record with an empty plaintext carries only its `ack`. A channel carries at most 2^32 records and 64 GiB of plaintext per direction; after that a new handshake is required.

- **Acknowledgements.** `ack` counts what a side received and opened. A message it opens goes, in the same step (nothing else reads or changes the channel's receive count in between), to a queue that belongs to the channel and not to the transport, so a message once acknowledged isn't lost while the channel lasts, whichever transport ends. Each side reads the peer's records off the transport as they arrive, whatever its application is doing, so neither the transport's buffers nor the peer's window wait on the application. A side with nothing to send sends an ack-only record 1 s after receiving application messages, or at once when 32 messages or 1 MiB are unacknowledged. Ack-only records don't call for an acknowledgement themselves: the keepalive ([04-transport](04-transport.md#limits)) carries the `ack` of an idle channel.
- **Window.** Each side keeps every record it sent, ack-only ones included, until the peer's `ack` covers it. An application message is sent only while the records kept and the new one come to at most 8 MiB, counting whole records (17-byte header, plaintext and 16-byte tag); otherwise the side waits for acknowledgements, reading the peer's records meanwhile. Ack-only records and keepalives go out whatever the window, up to 64 KiB of them beyond it; a side that would go further isn't being acknowledged, and closes the transport (not the channel: a resumption sends the kept records again). A side whose received messages waiting for its application come to more than 8 MiB ends the channel.
- **Retransmission.** When a channel is resumed on another transport ([06-security](06-security.md#channel-resumption)), each side sends again, in order and byte for byte, the records it still keeps from the peer's next expected sequence number (`next_h` or `next_d` of the resumption) on, then goes on with new ones. That number is also an acknowledgement: the side forgets the records below it, which makes room in its window and in the allowance for ack-only records. If its oldest kept record is above that number, it starts there: the peer acknowledged the ones between on the old transport after it wrote that number, so it has them. A record is never sealed twice: a resent record has its original `seq`, `ack` and ciphertext. A next expected number above the next to be sent can't be served: the resumption is refused, and the channel ends.
- **Duplicates and gaps.** A record whose `seq` is below the next expected is a duplicate (it came on both transports, or again after a resumption): it is dropped unread. A record whose `seq` is above the next expected is decrypted with that `seq`: if it decrypts, it is a gap (records before it were lost with a transport); if it doesn't, it is a record that can't be authenticated. Either closes the transport but not the channel, which can still be resumed: the resumption sends the missing records again.
- If the channel can't be resumed (the daemon restarted, the device was away longer than the resumption window of 10 min, or the device's app was terminated), a new handshake creates a new channel. Application-level resume (`hello`) then fills the gap from the event log.
- Each plaintext is one application message (UTF-8 JSON), at most 256 KiB. Larger content uses chunks. Until chunking covers a message the daemon can't fit, it sends `event.omitted` in place of an event, a failed result with code `too_large` in place of a result, and ends the channel rather than send a partial `welcome`.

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
           "push": {"body": "...", "sig": "..."}, "discovery_key": "<32 bytes, base64url>", "discovery_epoch": 2,
           "enrollment": 1765600000000},
  "clock": 1765700000456,
  "sessions": [ { "...": "session summary, see session.updated" } ],
  "launches": [ { "...": "launch, see launch.updated" } ],
  "gaps": {"claude:6f1e...": "truncated"}
}
```

- The daemon computes the clock offset between the device and itself from `clock` and the time it receives the `hello` (its clock minus the device's). It uses the offset to correct `sent_at` of later commands on that channel, for the staleness check against the time each command was received (when the daemon takes it up: commands on a channel run one at a time, in order, and events wait while one runs) and for the epoch checks ([03-session-lifecycle](03-session-lifecycle.md)). A `clock` of 0 or less gives no correction.
- `host.enrollment` identifies the device's current enrollment (its `added_at`, in ms), as in the `paired` answer. The device puts it in every sealed message it sends ([Sealed one-shot messages](#sealed-one-shot-messages)), and keeps the one from the latest `welcome` or `paired`.
- `host.push` is the Mac app's current push address for this device (absent while the Mac app has no APNs token), renewed well before it expires. `host.discovery_key` is the current discovery key, which changes when a device is revoked ([04-transport](04-transport.md#discovery)), and `host.discovery_epoch` its epoch. The device keeps the address with the highest `gen` and the key with the highest epoch.
- After `welcome`, the daemon sends the events after each `resume` cursor, then live events. For a session the device has no cursor for (a new one, or a fresh install), `want.history` asks for up to that many of its latest events (at most 1000; 0, the default, sends none). If a cursor is older than the retained log, `gaps` says so, and the app shows "earlier history is no longer available".
- `launches` lists the launches that count toward `maxLaunched` (`starting`, and `bound` whose session is rc on), in the form of `launch.updated` (without `t`, `s`, `seq` and `at`). Absent when there are none. A bound session's summary carries its `launch`.
- Then the daemon sends `{"t": "caught_up"}`. Events before it are history: they fill the timeline but don't change a session's state, which `welcome` already gave. Events after it are live.
- While the channel is open, `{"t": "host", "discovery_key": "...", "discovery_epoch": 2, "push": {...}}` carries host details that changed (absent fields are unchanged). The daemon sends it when the discovery key is replaced and when it issues a new push address for the device. A message with `push` always carries `discovery_key` too, the key the address was issued with.
- **Discovery epochs.** Each discovery key has an epoch, a positive integer: a key that replaces one (at a revocation) gets `max(previous + 1, now)`, with `now` in ms since the Unix epoch. Epochs and address generations only grow, which is one reason the daemon's state is never restored from a backup ([09-setup-and-operations](09-setup-and-operations.md#backups)). Every message that carries `discovery_key` (`welcome`, `host`, the `paired` answer, `host.address`) carries its `discovery_epoch` beside it. A device keeps a key only if its epoch is higher than the one it holds: an equal epoch is the same key, a lower one a key the host has since replaced. The key is never decided by the address it came with, so neither a delayed message nor a key-only one read after a newer one can bring an older key back. A key without a valid epoch is ignored, as an invalid key is; in the `paired` answer, either missing fails the pairing. A key a device stored without an epoch counts as epoch 0.

### Pairing messages

A channel made with the pairing handshake ([06-security](06-security.md#pairing)) carries one exchange instead of `hello`. Device → daemon:

```json
{
  "t": "pair",
  "name": "Alice's iPhone",
  "model": "iPhone18,1",
  "sign_key": "<P-256 public key, uncompressed SEC1, base64url>",
  "box_key": "<P-256 public key, uncompressed SEC1, base64url>",
  "proof": "<Sign(sign_key, \"denrei-pair/1\" || TH3), base64url>",
  "push": {"ios": {"body": "...", "sig": "..."}, "ios-start": {"body": "...", "sig": "..."}}
}
```

`push` holds the device's push addresses ([04-transport](04-transport.md#push-addresses)), with the host signing key as `sender`: one for the app (`ios`), and one for its Live Activity push-to-start token (`ios-start`) when it has one. Addresses for the update tokens of individual Live Activities are sent when an activity starts ([08-notifications](08-notifications.md#live-activities)). It is empty while the app has no APNs token; the addresses then arrive later over a channel (`push.addresses`).

The daemon acknowledges `pair` like any record, within about 1 s ([Records](#records)). Only a channel whose `m3` consumed the ticket gets that far, so during pairing the device takes the daemon's first authenticated record on a channel, this acknowledgement or `paired`, as the sign that this path won the ticket, and only then closes its attempts on the other path ([04-transport](04-transport.md#signaling)).

The daemon checks that the id of `sign_key` is the `device_id` of the handshake and verifies `proof`, then waits for the user to compare the fingerprint words at the Mac (up to 5 min). Daemon → device:

```json
{"t": "paired", "ok": true,
 "host": {"id": "<host_id>", "name": "my-mac", "box_key": "<base64url>",
          "discovery_key": "<32 bytes, base64url>", "discovery_epoch": 2, "push": {"body": "...", "sig": "..."},
          "enrollment": 1765600000000}}
```

or `{"t": "paired", "ok": false, "message": "…"}`. `discovery_key` lets the device recognize the host on the local network ([04-transport](04-transport.md#discovery)); `discovery_epoch` is its epoch (above). `enrollment` is the new enrollment's `added_at` (below); a device stores it and puts it in its sealed messages ([Sealed one-shot messages](#sealed-one-shot-messages)). A device without one sends no sealed message until a `welcome` gives it one. `push` is the Mac app's push address with the device's signing key as `sender`; it is absent when the Mac app isn't running or has no APNs token, and then arrives later over a channel or as a sealed push. The daemon answers `ok` only after the new device is stored, so the device can connect in device mode at once. Either way the daemon then closes the ticket, which ends the pairing connection. If the daemon cannot send the whole `ok` answer in time, it takes the enrollment back (the device's earlier record returns, or the new one is revoked); until the answer is written the new device can't connect and can't be revoked, and an enrollment left unanswered by a crash is taken back when the daemon starts (unless the device has connected since, which shows it got the answer). An enrollment that can't be taken back cuts the device off, and is taken back at the next pairing or start. Each enrollment of a device gets a later `added_at` than the one before, and a channel serves only the enrollment it was opened with. An answer that was sent but never read leaves the device paired at the Mac; pairing it again replaces the record, and `denrei devices revoke` removes it. Enrollments run one at a time. Names are 1 to 64 characters without control characters.

### Events (daemon → device)

All events have `t: "event"`, `s` (session id, or `""` for host-wide), `seq`, `at` (daemon time), `kind` and kind-specific fields.

| kind | Fields |
| --- | --- |
| `session.updated` | `agent`, `cwd`, `label`, `surface` (terminal, desktop, launched), `rc`, `status`, `turn` (idle, running, awaiting_approval, stopping), `synced`, `queue` (count), `launch?` (launched sessions: `id`, the launch id, and `attach_hint`, the command that continues the session at the PC: `claude attach <short id>` or `codex resume <thread id>`) |
| `session.connected` / `session.disconnected` | `by` (pc or device), `reason`, `last_prompt?`, `last_reply?` |
| `message.user` | `origin` (pc or device), `device?`, `text`, `attachments?` (images sent with a device's instruction: a list of [attachment objects](#attachments)) |
| `message.assistant` | `final` (bool), `markdown` |
| `tool.started` | `tool_use_id?`, `name`, `summary`, `input` (masked; large values replaced), `diff?` (unified, per file), `subagent?` |
| `tool.finished` | `tool_use_id?`, `ok`, `excerpt?`, `image?` (an image the tool read or returned, as an [attachment object](#attachments)) |
| `approval.requested` | `n` (seq), `tool`, `summary`, `input`, `session_rules?` (Claude: the permission rules an `allow_session` decision adds for the session, from the agent's suggestions with `destination: session`, masked like `input`; absent when there are none, and then `allow_session` allows once), `session_rules_partial?` (true when masking changed `session_rules`: what `allow_session` adds is then not all shown), `digest` (SHA-256 of the canonical JSON of the full, masked `input`, or with `session_rules` or for a file edit of `{"input": …, "session_rules": …, "base": …}`, where `base` stands for the state of the files the edit changes as the daemon read them for the diff (their bytes and where they are, links resolved; for a file to be created, the nearest directory above it that exists, with its identity) (kept in the daemon and keyed with a secret of the daemon's run, so it tells nothing about the files), base64url: object keys sorted by their UTF-8 bytes, no whitespace, as `serde_json` writes it. Devices treat it as opaque and send it back as it is), `diff?`, `diff_partial?` (true when `diff` only stands for a diff not shown: too large to show, or not available, such as an edit (`Write` and `NotebookEdit` included) of a file the daemon didn't read, one whose diff it couldn't compute, one that changes a line holding masked text, or a Codex patch that masking changes; what the tool changes is then not all shown), `command?` (full text for Bash), `cwd?` (the directory the tool would run in, when the agent sends it; the app points out one outside the session's `cwd`), `options` (allow, allow_session (Claude only), deny), `wait_until`, `displayable` (false if the input was too large or omitted, in which case it must be answered at the PC) |
| `approval.resolved` | `n`, `decision` (allow, allow_session, deny, expired, pc, handed_back), `by?`. `handed_back`: devices can no longer answer it (timeout, rc off, lost hook, or a Codex allow withheld by the last sandbox check); the PC decides. A Codex allow is resolved only after that check, so its `approval.decide` result can come before it |
| `turn.updated` | `state`, `gen`, `origin` (pc or device) |
| `prompt.state` | `command_id`, `state` (queued, sent, delivered, discarded, rejected, unknown), `reason?`, `position?`. `sent`: handed to Codex's `Stop` hook, waiting for a sign that Codex went on with it ([02](02-agent-adapters.md#codex)). `rejected` with `reason` `attachment_gone`: a queued instruction one of whose attachments is no longer kept when its turn to be delivered comes; it is dropped, never delivered without its images ([Attachments](#attachments)) |
| `notice` | `level` (info, warn, error), `code`, `text`, `launch?` (the launch id, in `launch.*` notices) |
| `launch.updated` | Host-wide (`s` is `""`). `launch` (the id), `agent`, `path`, `worktree` (bool), `state`, `device` (the name of the device that asked for it, stored with the launch: the same in every `launch.updated` of it, replays included), `command_id` (of the `launch.start` that asked for it), `session?` (once bound: the session id), `reason?` (failed or cancelled), `attach_hint?` ([Launching](#launching)) |
| `event.omitted` | `original` (the kind of the event). Stands in for an event too large for one record until chunking covers it, so the sequence has no gap |

Text fields are already masked by the daemon ([06-security](06-security.md#masking)).

### Commands (device → daemon)

Every command has `t: "cmd"`, `id`, `command_id` (UUIDv7, the same on every retry; at most 64 characters, as is `id`), `sent_at` and `op` (the command name from the table below), for example `{"t":"cmd","id":"7","command_id":"0193…","sent_at":1765700000123,"op":"turn.stop","s":"claude:6f1e…"}`. The daemon replies with `{"t":"result","id":..., "ok":true|false, "code"?:..., "data"?:...}`. A repeated `command_id` returns the stored result without running the command again. A `command_id` belongs to the device (or local client) that first sent it: the same id from another one is refused (`bad_request`), without running the command and without the first one's result. `attach.chunk`, `attach.end`, `attach.discard`, `attach.get` and `vocab.get` aren't stored, and a repeat runs again: they change nothing that a second run would change twice, and their results carry or follow data.

| Command | Fields | Notes |
| --- | --- | --- |
| `prompt.send` | `s`, `text`, `attachments?` (ids), `epoch?`, `after_seq?` | Accepted or rejected per 03. `attachments`: up to 6 ([Attachments](#attachments)); with them `text` may be empty. Progress is reported with `prompt.state`. `epoch` and `after_seq` are required in sealed messages (below): with them the reply is refused with `old_epoch` if the session's rc epoch isn't `epoch` any more, and with `newer_turn` if a turn started at the PC after the event `after_seq`. An `after_seq` the session has no event for yet is `bad_request`. A reply still queued when a turn starts at the PC is discarded the same way. Any `prompt.send` whose `sent_at` is earlier than that of a `turn.stop` the daemon already took from the same device for the session is refused with `stopped` ([03](03-session-lifecycle.md#ordering-and-freshness)): a sealed reply can arrive after a stop sent later |
| `approval.decide` | `s`, `n`, `decision`, `reason?`, `digest?` | Only the latest open approval. `digest` is the one from `approval.requested`; it is required in sealed messages, and the daemon refuses a decision whose digest doesn't match (`changed`). An allow of a file edit (`Write`, `Edit`, `MultiEdit`, `NotebookEdit`, a Codex patch) is refused too (`changed`) when a file it changes is no longer as it was when the request was shown, or wasn't read (in time, or at all: one over 4 MiB, not a regular file, or unreadable), or, for a file to be created, the directory it goes in is no longer the same, or where a file is can't be told (a link that leads nowhere, an unreadable directory); the daemon reads the files again right before it applies the allow, and the request is then handed back to the PC. A file changed after that check, before the tool runs, is not caught. |
| `turn.stop` | `s`, `gen?` | Two-phase stop. With `gen`, only if that turn is still the current one and running (a stop for a turn that has ended leaves queued input alone); required in sealed messages |
| `session.rc_off` | `s` | |
| `session.end` | `s` or `launch` | Launched sessions only ([Launching](#launching)). Refused for other sessions (`not_launched`) |
| `session.rename` | `s`, `label` | |
| `launch.candidates` | `agent`, `query?`, `cursor?` | Recent directories ([Launching](#launching)) |
| `launch.start` | `agent`, `path`, `worktree?`, `prompt?`, `attachments?` | `path` must be one of the candidates. Returns `data.launch` ([Launching](#launching)) |
| `attach.begin` | `mime`, `bytes`, `sha256` | Starts or resumes an upload. Returns `data.attachment_id` and `data.received` ([Attachments](#attachments)) |
| `attach.chunk` | `attachment_id`, `offset`, `data` (base64 of 1 to 131,072 bytes) | Returns `data.received` |
| `attach.end` | `attachment_id` | The daemon verifies `sha256` and the image. Returns `data.attachment` (an attachment object) |
| `attach.discard` | `attachment_id` | Drops an upload of this device that no instruction or launch has used: its record and file go, and it no longer counts toward the limits. An unknown id (also one already discarded, or another device's) is ok too; a used one is `bad_attachment` |
| `attach.get` | `attachment_id`, `offset?` | Up to 131,072 bytes of an attachment from `offset` (default 0) |
| `vocab.get` | `s` or `path` | Words for speech recognition ([Vocabulary](#vocabulary)) |
| `push.prefs` | `prefs` (an object, [08-notifications](08-notifications.md#quiet-hours-and-preferences)) | Paired devices only. Stored per device; `data.prefs` in the result is what was stored, with defaults filled in |
| `app.state` | `foreground` (bool) | Paired devices only, channel only. `false` when the app moves to the background but keeps the channel a little longer: alerts reach the device again ([08-notifications](08-notifications.md#push-kinds)). A channel starts in the foreground. Not stored |
| `push.addresses` | `addresses` (as in `pair`) | The device's current push addresses, sent after `welcome` when they are newer than the ones this host has acknowledged |
| `address.ack` | `slot`, `gen` | Acknowledges the host's address from `welcome` or `host` ([04-transport](04-transport.md#push-addresses)). The daemon acknowledges `push.addresses` in its result: `data.acks`, a list of `{"slot", "gen"}` |
| `liveactivity.token` | `activity`, `s`, `address`, `ref?` | Paired devices only. The push address for one Live Activity's update token ([Live Activities](#live-activities)). Returns `data.activity` and `data.gen` |
| `liveactivity.end` | `activity` | Paired devices only. The activity has ended on the device: the daemon sends it nothing more, and refuses its tokens (`ended`). An unknown activity is ok too |

### Launching

How launches work on the host is in [02-agent-adapters](02-agent-adapters.md#launching-sessions-from-a-device).

`launch.candidates` answers with `data`:

```json
{"candidates": [{"name": "my-repo", "path": "/Users/me/src/my-repo", "last_used": 1765700000123, "git": true}],
 "cursor": "50"}
```

`name` is the last component of `path`, `last_used` is in ms since the Unix epoch, and the list is newest first. `query` keeps the candidates whose path contains it, ignoring case. A page holds at most 50, and at most 128 KiB encoded (at least one); `cursor` is present when there are more, and is sent back as it is to get the next page. Paths and names are not masked: they are the user's own directories.

`launch.start` checks, in order: `agent` and `path` (a candidate of that agent: `not_found` otherwise), `worktree` (only for a `git` candidate: `bad_request`), `attachments` ([Attachments](#attachments)), staleness (`stale`) and the limit (`limit`). Then it records the launch as `starting`, starts the agent and answers `{"ok": true, "data": {"launch": "k3v9q2xa"}}`. The answer doesn't wait for the agent: what happens next arrives as `launch.updated` events. On the channel the command came on, the launch's first `launch.updated` (`starting`) comes before the answer (events a command causes are sent before its result). A retry with the same `command_id` returns the same answer and starts nothing.

A launch's `state`:

| State | Meaning |
| --- | --- |
| `starting` | The agent was started; its first prompt hasn't reached the daemon yet |
| `bound` | Its first prompt reached the daemon: `session` names the new session, which is rc on, and the prompt is queued as its first instruction (`prompt.state` under the `command_id` of `launch.start`) |
| `failed` | It didn't start or wasn't bound: `reason` says why (the agent's error, "not confirmed in time", an unsafe mode, "bound to a session it didn't start", "the denrei daemon restarted"). Not retried |
| `cancelled` | Ended from a device before it was bound |
| `ended` | Ended from a device after it was bound, or its session was purged |

`session.end` with `s` ends a launched session, and with `launch` a launch: one still `starting` is cancelled and what was started is stopped; one that is bound ends its session. Ending stops the current turn, sets rc off (`session.disconnected` with `by: device`) and stops the agent's process as [02](02-agent-adapters.md#launching-sessions-from-a-device) describes for each agent. The result is ok once that is under way; a launch or session already ended answers ok again, and if stopping what it started failed earlier, the stop is tried again (`launch.stop_failed` notice if it fails again). Once a stop that devices were told failed (or that was still to do at a restart) succeeds, a `launch.stopped` notice says so. A session or launch that wasn't launched, or isn't known, is refused (`not_launched`, `no_session`). Ending a launch bound before it was confirmed as the session it started (Claude Code, before `claude --bg` answered, also when rc was turned on at the PC since) cancels it: the session only leaves it and goes rc off, and its turn isn't stopped.

Launch commands are a paired device's: from a local client they are refused (`not_allowed`) unless the daemon's config allows it for development ([02](02-agent-adapters.md#limits)).

### Attachments

Images a device sends with an instruction are uploaded first, then named by id in `prompt.send` or `launch.start`. How they reach the agent is in [02-agent-adapters](02-agent-adapters.md#attachments).

**Upload.** `attach.begin` declares the file: `mime` (`image/jpeg` or `image/png`), `bytes` (1 to 10,485,760) and `sha256` (64 lowercase hex digits). The result is `{"attachment_id": "…", "received": 0}`: the id is 16 lowercase letters and digits, and `received` is how many bytes the daemon has. `attach.chunk` sends `data` from `offset`, in order: an `offset` above `received` is refused (`bad_offset`, with `data.received`), bytes the daemon already has are skipped, and data past `bytes` is `bad_request`. `received` counts only bytes written to disk (synced) and recorded; after a crash the daemon takes the smaller of the recorded count and the partial file's size, and forgets an upload whose partial file is gone. `attach.end`, once all bytes are there (`incomplete` otherwise), checks the SHA-256 (`checksum`: the upload is dropped) and that the file is an image of the declared type, at most 8,192 pixels on each side and at most 256 MiB once decoded (8,192 × 8,192 pixels of 8-bit RGBA; a 16-bit image that large is too large) (`bad_image`: dropped too). It returns the attachment object; a repeated `attach.end` returns it again. `busy` (the Mac is checking other images, or the check took longer than 10 seconds; try again shortly) and `storage` (the file couldn't be read: `received` goes back to 0 and the upload is sent again from the start) keep the upload.

**Resuming.** After a reconnect the device sends `attach.begin` again, with a new `command_id`. An upload of the same device with the same `mime`, `bytes` and `sha256` that is still in progress, or ended and not yet used, is resumed: the same `attachment_id`, and `received` says where to go on (`bytes` once it has ended; then `attach.end` returns the object without sending anything again). There is no separate status query.

**Limits.** Per device, at most 12 uploads in progress or ended and unused, together at most 64 MiB; beyond that `attach.begin` is refused (`limit`). The host keeps at most 2 GiB of attachments in all (`attach.begin` is `limit` beyond that), and a session at most 256 MiB (uploads and the agent's images together): a `prompt.send` whose new attachments would go past that is `limit`, and agent images past it aren't stored. An upload not used within an hour of its last `attach.begin`, `attach.chunk` or `attach.end` is deleted, and its id is then unknown (`not_found`). A device that won't send an upload after all (the user removed it, or dropped the draft) discards it at once with `attach.discard`.

**Use.** `prompt.send` and `launch.start` take up to 6 ids (more, or the same id twice, is `bad_request`). Each must be an ended upload of the same device that isn't used by another session or launch (`bad_attachment` otherwise); one already used by the same session can be used again. From then on it belongs to that session (for `launch.start`, to the launch, and to its session once bound), and is deleted with it ([02](02-agent-adapters.md#attachments)). Attachments are channel only: not in sealed messages.

**Attachment object.** `{"id", "mime", "bytes", "width", "height", "thumb"?}`: `thumb` is a JPEG preview the daemon made (long edge at most 256 pixels), base64, at most 16 KiB encoded (so six fit in one event); absent when it couldn't be made small enough, and left out of a `message.user` whose text is long (the masked text and the previews together over 192 KiB). A text over 192 KiB once masked is shown shortened in `message.user`; the agent gets all of it. Images and these fields aren't masked ([06-security](06-security.md#masking)). `message.user` lists the attachments of a device's instruction when it is delivered; `tool.finished.image` is an image the agent read or a tool returned, stored by the daemon ([02](02-agent-adapters.md#mirroring)).

**Download.** `attach.get` returns `{"attachment_id", "mime", "bytes", "sha256", "offset", "data"}` with up to 131,072 bytes from `offset` (`bad_offset` at or past `bytes`). A device repeats it with `offset` + the length of `data` until it has `bytes`, and checks `sha256`. Any paired device can get an attachment that a session's events name; a device can also get its own uploads. Others, and deleted ones, are `not_found`.

### Vocabulary

`vocab.get` with `s` (a session, rc on or not) or `path` (a launch candidate of either agent) returns `{"terms": [...], "partial"?: true}`: at most 500 terms of 2 to 64 characters, most useful first:

1. the current Git branch, then up to 50 local branches, most recently committed first;
2. for `s`, up to 200 identifiers from the changed lines of the session's last 50 diffs (as mirrored, so masked text is never a term): words of letters, digits and `_` not starting with a digit, other than common keywords (`let`, `return`, `self`, …), most frequent first;
3. file and directory names from `git ls-files` (names, and file names without their extension), shallow paths first.

Git runs in the session's `cwd` (or `path`) off the engine lock, each command with a 3-second limit and at most 8 MiB of output read, with `core.fsmonitor` off and no optional locks. A directory that isn't a Git work tree gives only identifiers. `partial` is true when a limit cut the list short. Terms aren't masked: they are the user's own names, like candidate paths.

### Live Activities

What a Live Activity shows and when the daemon updates it is in [08-notifications](08-notifications.md#live-activities).

`liveactivity.token` gives the daemon the push address of one activity's update token:

- `activity` is the ActivityKit activity id, 1 to 64 characters of `A-Z`, `a-z`, `0-9` and `-`. `s` is the session the activity shows; it never changes for an activity (another `s` for a known `activity` is `bad_request`).
- `address` is a push address ([04-transport](04-transport.md#push-addresses)) whose owner is the device's signing key, whose sender is the host signing key, with `purpose` `peer`, a binding with `app` `ios-liveactivity`, and not expired; otherwise `bad_request`. Its slot is `liveactivity:<activity>`. An address with a `gen` lower than the one the daemon holds for the slot changes nothing and is acknowledged like the one it holds; an equal one is acknowledged again.
- `ref` is given for an activity the daemon started ([08-notifications](08-notifications.md#attributes)): the `id` of the reference in its attributes, which the app opened. The daemon keeps a reference for an hour after it made it. A reference is taken by the first activity whose token comes with it, which may send it again; one the daemon doesn't hold for this device and session, or that another activity took, is `bad_ref`, and the app then ends the activity.
- Refused, besides: `no_session` (an unknown session) and `rc_off` (the session isn't rc on), both only for an activity the daemon doesn't know yet (a known one takes new tokens whatever its session does, so its `end` can go to them), `ended` (the activity has ended: see `liveactivity.end`; this comes before the other refusals, and whatever the `gen`, a token never brings it back, so the app ends the activity if it still shows), and `limit` (the device has no room for another activity on this host: 16, counting the ones the daemon started for it whose tokens haven't come, but not ended ones).
- The result's `data` is `{"activity", "gen"}`, the generation the daemon holds for the slot. Sent as a sealed message, it is also acknowledged with `address.ack` for the slot as a quiet push. The app sends it again, with the same `command_id`, until it has an acknowledgement for that activity and generation.
- Accepting a new address makes the daemon push the activity's current content at once. A second activity of the device for the same session replaces the first: the daemon ends the first.

`liveactivity.end` tells the daemon an activity has ended on the device (by the user, or because the app ended it), so it sends it nothing more. It is ok for an unknown activity. The daemon keeps an end marker for the activity for 8 hours after it ended (iOS's longest activity), at most 64 per device, the latest ended; it keeps one too for an activity it ended itself, once the gateway took the `end`. A token for an activity with an end marker, a late or retried one and one of a higher `gen` alike, is refused with `ended`. Pairing the device again (or revoking it) drops only the addresses of its activities: its end markers and each activity's highest `gen` stay for as long as they would have.

Both commands are allowed in sealed messages. A revoked device's activities are ended by the daemon ([08-notifications](08-notifications.md#withdrawal)).

### Sealed one-shot messages

Notification actions and Live Activity buttons often can't wait for a channel. They send one **sealed message** to the Mac app as an urgent `sealed` push ([04-transport](04-transport.md#requests), [06-security](06-security.md#sealed-messages)). Its plaintext is `{"t": "cmd", ...}`: one command, as above, with `command_id` and `sent_at`.

Every sealed message a paired device sends (commands and signaling alike; not `pair.offer`, which comes before the enrollment exists) carries `enrollment`: the integer from `paired` or `welcome`. The daemon drops a sealed message whose `enrollment` is missing or isn't the one it holds for the device, without an answer, so a message sealed for an enrollment that was revoked can't act on a later one made with the same signing key ([06-security](06-security.md#sealed-messages)). The daemon handles it like a channel command: the same `command_id` de-duplication (`commands_seen`) covers both, so a command that arrives once as a push and again from the outbox runs once. The result goes into the event log and to the device's next channel (a `result` right after `caught_up`, sent once), and for approvals the daemon also replaces the notification ([08-notifications](08-notifications.md#actions)). Until the device sees the result, the command stays in its outbox as unconfirmed.

Allowed commands in sealed messages: `prompt.send` (without attachments, with `epoch` and `after_seq`; with them it is `bad_request`), `approval.decide` (with `digest`), `turn.stop` (with `gen`), `liveactivity.token` (with or without `ref`; the daemon also acknowledges it with a quiet push) and `liveactivity.end`. Any other command is refused (`not_allowed`); launch commands (`launch.candidates`, `launch.start`, `session.end`), `attach.*` and `vocab.get` are channel only. The daemon runs `turn.stop` from M5, `prompt.send` and `approval.decide` from M8 and `liveactivity.token` and `liveactivity.end` from M11 ([10-roadmap](10-roadmap.md)); until then it answers them `unsupported`. A command is bound to what the user saw: a reply to the rc epoch and the event it answers (the daemon refuses it after a new rc on, or once the PC has started a newer turn, or once a stop the same device sent later has arrived), a stop to the turn that was running, a decision to the exact input. Pushes keep no order, so a later stop can arrive before an earlier reply; the reply is then refused with `stopped`. A notification has what these need in its sealed content ([08-notifications](08-notifications.md#alert-content)). `sent_at` is the time of the user's action, not of the notification. The result of every command is stored with its `command_id` for 7 days, so a retry returns it. The device checks the size of the final push before sending ([04-transport](04-transport.md#requests)); a reply too long for a push (roughly 1,500 bytes of UTF-8) opens the app instead and is sent over a channel.

### Signaling messages

Sealed messages that set up the internet path or carry push addresses, sent as `sealed` pushes ([04-transport](04-transport.md#signaling)). Every one has `id` (16 random bytes) and `expires` (Unix time, at most 10 minutes ahead); receivers drop expired messages, messages that expire later than that (with a minute's allowance for clocks), and ids they have seen in the last 10 minutes or before the message expires. The daemon keeps each id it has seen in its database until the later of its message's `expires` and 10 minutes after it arrived, so a restart doesn't make a message fresh again. It keeps at most 4096; while that many are kept it drops new signaling messages. A `pair.offer` takes a place only once its ticket and proof check out.

| `t` | Direction | Fields |
| --- | --- | --- |
| `rtc.offer` | device → host | `attempt` (16 bytes), `ice` (below), `reply?` (the device's push address for answers, when the host may not have the latest; the host keeps and acknowledges it as one in `push.addresses`, once the offer passes its checks and the rate limit, so that a `busy` rejection reaches it too) |
| `rtc.answer` | host → device | `attempt`, `ice` |
| `rtc.reject` | host → device | `attempt`, `code`: `busy` (too many attempts), `revoked`, `pairing_closed` |
| `pair.offer` | device → host, during pairing | `attempt`, `ice`, `reply`, `ticket` (`SHA-256(T)`), `sign_key`, `box_key`, `proof`. Sent with the pairing address from the QR code |
| `push.addresses` | device → host | The device's new push addresses |
| `host.address` | host → device | `push`, the Mac app's new push address for this device, and `discovery_key` and `discovery_epoch`, the discovery key the address was issued with and its epoch (always present) |
| `address.ack` | both | `slot`, `gen`: acknowledges an address received as a push, one message per slot |

`ice` is compact: `{"u": ufrag, "p": pwd, "fp": SHA-256 certificate fingerprint (32 bytes), "c": candidates}`. Each candidate is a string `"<foundation> <component> <priority> <ip> <port> <type>"`, with `type` `host` or `srflx`, UDP only, at most 8, only of the classes that may be signaled ([04-transport](04-transport.md#ice)), in the order `denrei-rtc` lists them. A `srflx` candidate is sent without its related address (the local address it was mapped from), so a private address never appears in signaling. A receiver ignores a related address if one is present. Each side applies `ice` directly to its WebRTC session, with no SDP ([04-transport](04-transport.md#ice)). Binary values are base64url without padding.

**Limits.** These are checked on offers and answers before anything reaches str0m, and `denrei-rtc` generates values within them. An `ice` that breaks any of them is malformed: the message is dropped, with no answer and no reservation.
- `u` is 4 to 32 ice-chars and `p` is 22 to 64 ice-chars, where an ice-char is one of `A-Z`, `a-z`, `0-9`, `+` and `/`.
- `fp` is exactly 32 bytes.
- `c` has at most 8 strings, each at most 128 bytes, with exactly six space-separated fields:
  - the foundation, 1 to 32 ice-chars;
  - the component, `1`;
  - the priority, a decimal from 1 to 4294967295;
  - an IPv4 or IPv6 address literal;
  - the port, 1 to 65535;
  - the type, `host` or `srflx`.

A candidate that is well formed but of a class that isn't signaled is dropped without making the `ice` malformed.

- The daemon answers an `rtc.offer` only from a paired, non-revoked device.
- The daemon answers a `pair.offer` only for the open ticket, and only if `proof = HMAC-SHA-256(T, "denrei-pair-offer/1" || attempt || sign_key || box_key || SHA-256(reply.body || "." || reply.sig))` is valid, where `attempt` is the 16 raw bytes, the keys are 65-byte SEC1, and `reply.body` and `reply.sig` are the base64url strings as sent. **Reservation.** One rule, applied atomically per ticket: the live ticket has at most one reservation, for one `(attempt, sign_key)`.
  - An offer that passes every check below but finds the live ticket used up, expired or reserved for another attempt gets `rtc.reject` with `pairing_closed` at its `reply`, and one beyond the limit on open attempts gets `busy`; neither reserves anything.
  - Before reserving, the daemon checks that the message opens as sealed to the host, that `proof` is valid, and that `reply` is a valid address. A valid `reply` has a valid signature, its owner is `sign_key`, its sender is the host signing key, it hasn't expired, its binding's `app` is `ios` and its `purpose` is `peer`. The daemon also checks that `ice` is well formed (Limits above). Candidates dropped by their class ([04-transport](04-transport.md#ice)) aren't errors, but an `ice` with no usable candidate is. A message that fails any check is dropped without reserving anything.
  - Only a valid `m3` on the data channel of that same attempt consumes the ticket. After that, a pairing that fails or drops needs a new ticket.
  - The reservation is released only for that same ticket and attempt, when the attempt closes before that `m3`. An answer the gateway refuses doesn't close it early: it lives until its deadline, so a repeated offer can still get the answer. The ticket is then open again. A late close of an attempt never releases or consumes another reservation or another ticket.
  - If a local pairing handshake proves `T` first (a valid `m3` on the local path), it consumes the ticket, and the reserved attempt is closed.
  - The device may send the same attempt again (the same attempt id and `ice`, with a new `id`) while its deadline holds and no answer came. The daemon then resends its cached answer with a fresh `id` and the original `expires`, keeping the same sockets, `ice` and deadline ([04-transport](04-transport.md#signaling)). Once the attempt has failed or its deadline has passed, the device needs a new attempt, and a new ticket.
  - The message is sealed to the host by the device named by `sign_key` ([06-security](06-security.md#sealed-messages)), and `reply` must be an address whose owner is `sign_key` and whose sender is the host signing key. The pairing handshake that follows on the data channel must use the `device_id` of `sign_key`, and the `pair` message must carry the same keys; otherwise the pairing fails.
- Address updates carry addresses with a higher `gen` than the receiver's ([04-transport](04-transport.md#push-addresses)); others are ignored. The `gen` rule applies to the address only: the discovery key in `host.address` follows its epoch, whichever way the address goes (above). A slot is named by the binding's `app`: `mac` for the Mac app's address, `ios` and `ios-start` for the device's, and `liveactivity:<activity>` for the address of one Live Activity ([Live Activities](#live-activities)).
- The sender checks that the final push fits ([04-transport](04-transport.md#requests)): the APNs payload as the gateway builds it, and the request body, including the nested `reply` address of a `pair.offer`. If an offer or answer doesn't fit, it drops candidates from the end of `ice.c`. It keeps at least one candidate for each address family it has, a server-reflexive one if it has one and otherwise a global host one. If even that doesn't fit, the attempt fails locally with `push_too_large`. Address updates that don't fit wait for a channel. Frames never travel in pushes: a frame larger than any push, such as a large `welcome`, travels only on the data channel once it opens.

## Test vectors

`protocol/vectors/denrei-1.json` is built from fixed keys and nonces (each secret is `SHA-256("denrei-test-vector/" || label)`), by the `denrei-proto` test `vectors`:

- handshake transcripts (device and pairing mode), the derived keys and the fingerprint words
- record encryption in both directions, with acknowledgements
- what a device must refuse or accept in place of `m2` (`rejected`): the other `s` of `sigH` (accepted, same TH3), answers to an `m1` changed on the way (mode, device id, nonce), an answer signed by another host key, and an `eH` that isn't a valid uncompressed point; keys every receiver refuses; a record reflected to its sender; and after a resumption, a gap and a forged gap, both of which close only the transport
- sealed messages (HPKE base mode, P-256), as ciphertexts to open
- the canonical byte strings that are signed (bindings, push addresses, push requests), the pairing push key derived from `T`, the `pair.offer` proof, the local discovery tags, local frames, the compact `ice` encoding with candidate strings and their parsed fields (for round trips), and data channel fragments

ECDSA signatures in the file happen to be deterministic, but implementations may sign with a random nonce: check signatures by verifying them, not by comparing bytes. HPKE encapsulation is randomized, so sealed vectors are opened, not recreated. `DENREI_UPDATE_VECTORS=1 cargo test -p denrei-proto --test vectors` rewrites the file after a deliberate change.
