# 06. Security

Related ADRs: [0005](../adr/0005-p256-identities-and-e2e.md), [0008](../adr/0008-minimal-live-activity-content.md), [0009](../adr/0009-direct-connections-only.md), [0011](../adr/0011-official-builds-and-push-gateway.md)

denrei turns taps on a phone into code running on a Mac. Its security rests on three things: only paired devices can send commands, nobody between the devices and the Mac can read or change the traffic, and the agents' own permission systems stay in force.

## Assets

| Asset | Examples |
| --- | --- |
| Code execution on the host | Commands run by the agents as the user, file changes |
| Secrets on the host | SSH keys, tokens, agent login data, source code |
| Conversation content | Prompts, replies, diffs, command output, images |
| Keys | Host keys, device keys, the APNs key and the binding key (both in the push gateway) |

## Trust boundaries

```
[iPhone: denrei app, Secure Enclave] ⇄ direct path (local TCP or WebRTC) ⇄ [Mac: denrei app, daemon] ⇄ [agents running as the user]
        trusted                     untrusted network                      trusted                constrained by their own settings

[push gateway] → [Apple APNs] → app       untrusted for content, trusted for availability
[STUN server]                             untrusted; sees public IP addresses only
```

The channel never passes through a server. Notifications and the actions taken on them pass through the push gateway and APNs as sealed messages, and Live Activities as minimal plaintext ([ADR-0008](../adr/0008-minimal-live-activity-content.md)). The gateway's operator, Apple and the STUN server see metadata ([T13](#threats-and-mitigations)). None of them can read or change channel content or sealed payloads.

## Keys

| Key | Algorithm | Where | Use |
| --- | --- | --- | --- |
| Host signing key | P-256 ECDSA | `~/Library/Application Support/denrei/keys/host_sign.pem` (`0600`; macOS Keychain as an option) | Handshakes, push addresses and push requests, sealed messages |
| Host box key | P-256 ECDH | Same directory | Receiving sealed messages from devices |
| Discovery key | 32 random bytes | Daemon database; on devices, in the Keychain | Local discovery tags ([04-transport](04-transport.md#discovery)). Not a secret that protects anything but privacy on the local network |
| Device signing key | P-256 ECDSA | **Secure Enclave**, `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`, shared with the app's extensions through a keychain access group | Handshakes, push addresses and push requests, sealed messages |
| Device box key | P-256 ECDH | Keychain (same access class and group) | Decrypting pushes in the Notification Service Extension |
| Channel keys | AES-256-GCM | Memory only | Records |

- `host_id` and `device_id` are the first 16 bytes of SHA-256 over the compressed public signing key, written in lowercase base32. They identify themselves: anyone can check that an id belongs to a key.
- P-256 is used everywhere so the device signing key can live in the Secure Enclave ([ADR-0005](../adr/0005-p256-identities-and-e2e.md)).
- The daemon's state directory (`~/Library/Application Support/denrei`: the database, with the discovery key, and the host keys) is left out of Time Machine backups, and is never restored or copied to another Mac ([09-setup-and-operations](09-setup-and-operations.md#backups)). A restored copy would bring back discovery keys and push address generations that devices have moved past, and a copied one would give two Macs the same host identity.
- Signatures are 64 bytes, `r || s`. Verifiers accept either form of `s`: the Secure Enclave doesn't produce low-S signatures, so requiring them would reject devices. A transcript that covers a signature hashes its low-S form ([Channel handshake](#channel-handshake)).
- Public keys travel as 65-byte uncompressed SEC1, `04 || x || y`, everywhere: in handshakes, pairing links and messages, push objects and sealed messages (`enc` included). Every receiver refuses other encodings (compressed, hybrid) and points that aren't on the curve.
- A side's signing key and box key are different keys. Pairing refuses a device whose box key is its signing key, and a device refuses a pairing link whose box key is the host's signing key.

## Pairing

1. On the Mac, the Mac app's "Pair a device" window (or `denrei pair`) asks the daemon for a ticket. The daemon creates a 32-byte secret `T`, valid for 5 minutes (one open ticket per host). It announces the pairing tag on the local network ([04-transport](04-transport.md#discovery)) and, when the Mac app has a binding for its APNs token, signs a pairing push address that expires with the ticket. The address's sender is the **pairing push key**, a P-256 key derived from the ticket: its private scalar is `HKDF-SHA-256(salt = "denrei-pair-push/1", ikm = T, info = counter, 32)`, read as a big-endian integer, with `counter` a single byte counting up from 0 until the scalar is between 1 and n − 1. So only a holder of `T` can push with the address. It shows a QR code containing:

   ```
   denrei://pair?v=2&host=<host_id>&hk=<host signing public key>&bk=<host box public key>&t=<T>&pa=<pairing push address>
   ```

   `pa` is the address's `body` and `sig` joined by a `.`. It is absent when the Mac app has no binding for its APNs token; pairing then works only on the local network. Links carry `pa` from M6, when the daemon answers `pair.offer`. A copyable link with the same content is shown below the QR code, for pairing an iPad that can't scan a screen.
2. The app scans the QR code and checks that `host` matches `hk`. It looks for the pairing tag on the local network for 2 s, and connects there if it finds it. Otherwise, with `pa`, it sends a `pair.offer` through the gateway, signed with the pairing push key, and connects over the internet path. The offer carries the device's keys and an HMAC with `T`, which the daemon checks before it starts ICE ([05-protocol](05-protocol.md#signaling-messages)). On the new connection it runs the pairing handshake (below). The host key from the QR code is pinned, so nobody on the path can intercept.
3. Inside the new channel, the device sends its name, model, signing and box public keys, its push addresses, and a proof of possession: `Sign(device_sign, "denrei-pair/1" || TH3)`. The host checks that the signing key's id is the `device_id` the handshake used.
4. The Mac shows the device name and a 6-word fingerprint of the handshake transcript, in the Mac app (or in the terminal for `denrei pair`). The app shows the same words. The user compares them and confirms. Only then is the device added. The ticket is consumed either way. A newer ticket replaces the open one, and a pairing still running on the replaced one can't add its device.
5. The app stores the host: id, pinned signing key, box key, name, discovery key (with its epoch) and the Mac app's push address.

Someone who sees the QR code and pairs first doesn't succeed without the confirmation, because the Mac shows *their* device name and fingerprint.

## Channel handshake

Version `denrei-hs/1`, run over any transport ([04-transport](04-transport.md)). It is a SIGMA-style signed ephemeral Diffie–Hellman.

```
D → H  m1: version, mode, device_id, eD (ephemeral P-256), nD (32 bytes)
H → D  m2: eH, nH, sigH = Sign(host_sign, TH2)
           TH2 = SHA-256("denrei-hs/1" || mode || host_id || device_id || eD || nD || eH || nH)
D → H  m3: sigD = Sign(device_sign, TH3)          TH3 = SHA-256(TH2 || lowS(sigH))
           (pairing: macD = HMAC-SHA-256(T, TH3) instead of sigD)

PRK      = HKDF-Extract(salt = TH3, ikm = ECDH(eD, eH))
k_d2h    = HKDF-Expand(PRK, "denrei/1 d2h", 32)
k_h2d    = HKDF-Expand(PRK, "denrei/1 h2d", 32)
channel  = HKDF-Expand(PRK, "denrei/1 channel id", 16)
resume   = HKDF-Expand(PRK, "denrei/1 resume", 32)
```

Wire format (each message starts with a type byte, so handshake messages and records share one stream; keys are 65-byte uncompressed SEC1, signatures 64-byte raw `r || s`):

```
m1     01 | version (1) | mode (0 device, 1 pairing) | device_id (16) | eD (65) | nD (32)
m2     02 | eH (65) | nH (32) | sigH (64)
m3     03 | sigD (64), or macD (32) when pairing
abort  0f | reason (UTF-8), during the handshake only
```

- `Sign(key, m)` is ECDSA P-256 with SHA-256 over `m`. TH2 and TH3 are already hashes, so the signature hashes the 32-byte value again: `sigH` signs SHA-256(TH2), and implementations must not pass TH2 as a prehashed digest.
- `lowS(sig)` is `r || min(s, n − s)`. Either form of `sigH` verifies, and both give the same TH3, so a changed `s` on the path changes neither the keys nor the fingerprint.
- The device verifies `sigH` with the pinned host key. The host verifies `sigD` with the device's key from its own database, checks that the key's id is the `device_id` of m1, and rejects revoked devices.
- `mode` is in the transcript, so a pairing handshake can't be passed off as a device handshake or the reverse. The version byte isn't: the labels `denrei-hs/1` and `denrei-resume/1` stand for it, so a later version must change them.
- The host sends no application data before `m3` is verified. The first record each side decrypts confirms that the peer derived the same keys. For the device, the channel counts as established only at the first host record it authenticates: before it, `sigH` shows the host took part, but not that it accepted `m3`.
- A cleartext `abort` is accepted only while the handshake runs. On an established channel, close reasons travel inside records, so nobody on the path can forge them.
- Ephemeral keys give forward secrecy. Channel keys are never stored.
- A channel made by a device handshake can be resumed on another transport ([below](#channel-resumption)); a pairing channel can't.

### Channel resumption

A device moves an established channel to another transport (from the local path to the internet path or back, or onto a new connection after the old one broke) without a new handshake, while the daemon process that made the channel still runs and keeps it. The record keys and sequence numbers carry on, and each side sends again what the other hasn't acknowledged ([05-protocol](05-protocol.md#records)).

On the new transport the device sends `r1` as its first message, in place of `m1`:

```
D → H  r1: version, device_id, channel_id, nD (32 bytes, fresh)
H → D  r2: nH (32 bytes, fresh), next_h, macH
D → H  r3: next_d, macD
H → D  r4: macA                                (the host switched)

TR2  = SHA-256("denrei-resume/1" || device_id || channel_id || nD || nH || u64(next_h))
macH = HMAC-SHA-256(resume, "denrei/1 resume host" || TR2)
macD = HMAC-SHA-256(resume, "denrei/1 resume device" || TR2 || u64(next_d))
macA = HMAC-SHA-256(resume, "denrei/1 resume done" || TR2 || u64(next_d))
```

```
r1     05 | version (1, the value 1) | device_id (16) | channel_id (16) | nD (32)
r2     06 | nH (32) | next_h (u64) | macH (32)
r3     07 | next_d (u64) | macD (32)
r4     08 | macA (32)
```

`u64` is 8 bytes big-endian, on the wire and in the MAC inputs. `next_h` is the host's `ack` for the device's records when it writes `r2` (the next `seq` it expects of the device), and `next_d` the device's `ack` for the host's records when it writes `r3` ([05-protocol](05-protocol.md#records)). Records the peer sends again from there that the side already holds are duplicates, and dropped. `resume` is the channel's resumption secret from the handshake (above), used only for these MACs: it never encrypts anything.

- **Proof and binding.** `macD` proves that the device holds the channel's secret, which only the two ends of the handshake derived, and `macH` and `macA` prove the same of the host. All of them cover fresh nonces from both sides, so an exchange seen on the path can't be replayed, and their labels differ, so none can be reflected as another. The host accepts `r1` only for a channel it keeps whose `device_id` is the one in `r1`, and only while that device is still paired with the enrollment, signing key included, that made the channel. Over the internet path the attempt must be a device-mode attempt of the same device, offered in its current enrollment, as for `m1` ([04-transport](04-transport.md#signaling)).
- **Order.** The device checks `macH`, then that `next_h` is at most the number of records it has sent, before it sends `r3`. The host verifies `macD` in constant time and checks `next_d` the same way, then, as one step with the engine's device records locked, checks again that it still keeps the channel, that the 10-minute window hasn't passed, that the device's enrollment and key are unchanged, and that no resumption of the channel it answered later has moved it already (so a late `r3` from an abandoned attempt can't move the channel back), and hands the new transport to the channel, registered with the device so that a revocation from then on ends it. The channel's task takes it before anything else it has to do, and before it reads the old transport again: a record it was already taking in from the old one is the last. If it takes it only after the 5 s, the device has given that transport up: the task lets it go too, and the channel waits for another resumption. That move is the host's switch: from then on it reads and writes the channel only on the new transport, and closes the one the channel had before, if that is still open: records still arriving on the old one are not read, and frames still queued for it are dropped (the records among them are sent again on the new one). An error on the old transport after the move can't end the channel. Only then does it send `r4`, followed by the records it sends again and new ones. The device sends records on the new transport only after `r4`. The exchange counts as a handshake for the limits ([04-transport](04-transport.md#limits)): it must finish within 5 s, and until `r3` is verified the connection counts as unauthenticated.
- **One at a time.** A device has at most one resumption of a channel in progress: it closes a transport it tried to resume on before it tries another. Sending `r3` is the device's switch. Before it, a resumption that fails (an `abort`, a wrong `macH`, a broken transport, the 5 s passing) closes only the new transport, and the old one, if still open, goes on carrying the channel. Once the device has sent `r3` it can't tell whether the host has moved the channel, so it stops using the old transport and closes it. If then a valid `r4` doesn't come within the 5 s (an `abort`, a wrong `r4`, a broken transport), it closes the new transport too and keeps the channel, which it resumes again with a new `r1` (fresh nonces) on another transport: the host either moved the channel to a transport that is now closed, or kept it on the old one, closed as well, and either way waits for a resumption. Only an `abort` answering `r1` (the host doesn't keep the channel) or an authenticated error makes the device give the channel up.
- **Refusal.** The host answers `r1` with a cleartext `abort` when it doesn't keep the channel (unknown, past the window, ended), when `device_id` doesn't match, and when the device's enrollment changed. After such an `abort` the transport stays open: the device may send `m1` on it, within the same 5 s, for a new channel. The host answers `r3` with an `abort` and closes the transport when `macD` is wrong, or when the checks before switching fail; when `next_d` is above what it has sent, it also ends the channel. A device that finds `macH` wrong closes the transport and keeps the channel; one whose `next_h` is above what it has sent ends its channel. Once the device has given the channel up, it makes a new channel with a full handshake on that transport or another, and fills the gap with `hello`. Someone on the path can force that by forging an `abort`, as they could by breaking the connection.
- **Nonces.** Records keep their keys and sequence numbers, so each record is sealed once: a side keeps the bytes of each record it sent until the peer acknowledges it, and sends exactly those bytes again, never a new record under a used sequence number. A side that has lost its records (the app was terminated) can't resume, and makes a new channel.
- **What the daemon keeps** per channel, in memory only: the channel id, the device id and its enrollment, the record keys and sequence state, the resumption secret, the records it sent and hasn't seen acknowledged (about 8 MiB at most, [05-protocol](05-protocol.md#records)), the messages it received and its application hasn't yet taken in, and the channel's application state (its event cursors, what it was sent and is waiting for). All of it outlives the transport. The channel goes on while it has no transport: events are sealed and kept until the window is full, and the session catches up from the event log after that.
- **What ends it.** A channel without a transport is kept for 10 minutes from when the daemon saw its transport end; then it ends. It also ends when the daemon stops, when the device is revoked, paired again or its key changes, on an authenticated protocol error (an `ack` above what was sent, a message that isn't valid), when a side can't send again what the other asks for, when the channel reaches its record or byte limit, and when the daemon keeps 4 channels of the device without a transport and a fifth one loses its own (the one that lost it first ends). What can't be authenticated (a record that doesn't decrypt, a malformed frame, a broken or silent connection) closes only the transport: the channel stays and can be resumed. So does a gap, a record that decrypts with a `seq` above the next expected ([05-protocol](05-protocol.md#records)): the records before it were lost with a transport, and the resumption sends them again. An ended channel can't be resumed.
- **Failed opens.** A transport closes at the first record that fails to open, and the channel goes on only on a transport the device resumes it on, after an authenticated exchange of fresh nonces. So someone without the channel's secret gets at most one forged record per transport the device opens, whatever they send. AES-GCM accepts a forged record with probability about ℓ / 2^128 for a record of ℓ blocks, at most about 2^-113 for the largest record; a channel sees far fewer than 2^32 transports, so its keys stay well within the integrity bound.

The handshake, channel resumption, record layer and sealed messages are specified with test vectors ([05-protocol](05-protocol.md#test-vectors)), and were reviewed for 1.0 ([Q11](../open-questions.md)).

## Sealed messages

These are one-shot messages, for when no channel exists. They travel as pushes ([04-transport](04-transport.md#push-gateway)).

| Direction | Use | Construction |
| --- | --- | --- |
| Device → host | Notification actions, Live Activity buttons, signaling (`rtc.offer`, `pair.offer`, `push.addresses`) | HPKE base mode (RFC 9180), suite DHKEM(P-256, HKDF-SHA256), HKDF-SHA256, AES-256-GCM, to the host box key. `info = "denrei-sealed/1" || host_id || device_id`. The plaintext is signed by the device |
| Host → device | Notification content, the references of Live Activities the daemon starts, signaling (`rtc.answer`, `rtc.reject`, `host.address`) | Same suite, to the device box key. `info = "denrei-push/1" || host_id || device_id`. The plaintext is signed by the host |

The plaintext is `len (u32) || payload || Sign(sender, info || payload)`, and the sealed message is `enc (65, uncompressed) || ciphertext`. The receiver checks the signature with the key of the party named in `info`: the device for messages to the host, the host for messages to a device. A `pair.offer` comes from a device the host doesn't know yet: its signature is checked with the `sign_key` it carries, whose id must be the `device_id` in `info`. It is accepted only for the open ticket and with a valid HMAC proof of `T`, and the pairing that follows must use the same keys. The pairing handshake then proves knowledge of `T` again, bound to the transcript.

**Enrollment.** A device's signing key can outlive its enrollment: it can be revoked and paired again with the same key. So every sealed message a paired device sends carries `enrollment`, the `added_at` of the enrollment it was paired with (from `paired` or `welcome`), inside the signed payload, and the daemon refuses one whose `enrollment` isn't the device's current one ([05-protocol](05-protocol.md#sealed-one-shot-messages)). A message sealed before a revocation can't act on the enrollment after it. `pair.offer` is the exception: it makes the enrollment, and is bound to the ticket instead.

Replays are rejected by `command_id` de-duplication and a 10-minute window on `sent_at` for commands (with a minute's allowance for a device clock that runs ahead), and by the message `id` and `expires` for signaling. The daemon keeps the `command_id`s and signaling ids in its database, so a restart doesn't accept a message again. Address updates carry a generation number, so an old one can't replace a newer one. Commands from notifications are bound to what the user saw: a stop to the turn's generation, a decision to the digest of the approval's input ([05-protocol](05-protocol.md#sealed-one-shot-messages)). A Live Activity's Stop names the host and session the app verified, and the turn's `gen` from the content shown, which isn't verified: a wrong `gen` can only make the daemon refuse the stop ([08-notifications](08-notifications.md#buttons)).

**Limits.** Sealed messages are encrypted to a static box key, so they have no forward secrecy: whoever later gets a box private key can read every message to it recorded before. The construction authenticates the sender (by the signature inside) but doesn't stop replays or late delivery: freshness, expiry and de-duplication are the receiver's checks above, made by the application, not by HPKE.

## Local listener, pairing and the gateway

- **Local listener.** Anyone on the same network can connect to the daemon's port. Before the handshake completes, the daemon accepts nothing but handshake messages, within the limits in [04-transport](04-transport.md#limits). A device handshake needs a paired, non-revoked device key. A pairing handshake is accepted only while a ticket is open.
- **Pairing.** `T` is never sent to any server: the QR code carries it from the Mac's screen to the phone. The pairing handshake proves knowledge of it, and the confirmation at the Mac decides. The daemon takes up at most one pairing per ticket, from either path. The live ticket has at most one reservation, for one attempt and `sign_key`. A `pair.offer` reserves it only after its seal, its proof, its `reply` address and its `ice` all check out. Only a valid `m3` on that attempt's data channel, or a local pairing handshake that proves `T` first, uses the ticket up. A release concerns only that ticket and attempt: if the attempt closes first (an answer the gateway refuses leaves it open until its deadline), the ticket is open again. If that pairing fails or drops, a new ticket is needed ([05-protocol](05-protocol.md#signaling-messages)). Anyone holding the QR code can still use up a ticket; the confirmation at the Mac protects enrollment. The pairing address in the QR code lets only holders of `T` push to the Mac app, and expires with the ticket.
- **Gateway.** The gateway authorizes pushes, not devices: a push needs a binding, which proves the recipient's app receives pushes at the token, an address signed by the recipient, and a request signed by the sender that the address names ([04-transport](04-transport.md#push-gateway)). What a paired device may do is decided only by the daemon.

## Revocation

Revoking a device (in the Mac app, or `denrei devices revoke <name>`) marks it revoked, closes its channels and its internet attempts at once, drops its push addresses, replaces the discovery key, ends its Live Activities ([08-notifications](08-notifications.md#withdrawal)), and makes the daemon ignore its sealed messages and offers. What it asked for and that hasn't taken effect is dropped: its instructions still queued are discarded (`prompt.state` `discarded`, saying the device was revoked; one being handed to a `Stop` hook isn't delivered), its `starting` launches are cancelled and what they started is stopped, a bound launch of its whose first prompt isn't queued yet loses that prompt, and the results of its sealed messages kept for its next channel are deleted. Sessions it launched that are already bound are left running: they are the user's sessions, at the PC and from other devices, and the revoked device can no longer reach them. Instructions it had delivered and decisions it had made stand ([03-session-lifecycle](03-session-lifecycle.md#transitions)). The revocation and the work it drops are stored in one transaction: if that write fails, the revocation fails. Ending its Live Activities is best effort: the ends are sent after that write, and one not yet sent when the daemon stops isn't sent later. The device still holds the Mac app's address for it, so it can make the Mac app receive pushes until that address expires (at most 30 days); they are ignored, and rate limited by the gateway.

## Unsafe modes

denrei refuses sessions that would run device instructions without any check:

- Claude Code: `permission_mode` is `bypassPermissions`.
- Codex: the approval policy is `never` (it arrives as `bypassPermissions`), or the sandbox is off according to the rollout's latest `turn_context` (`danger-full-access`, a disabled profile, or unrestricted file-system access), or the sandbox can't be verified at all: the session has no rollout (`--ephemeral`), or it can't be read, records no sandbox settings, or records ones denrei doesn't know ([02](02-agent-adapters.md#codex)). This check fails closed: only settings known to keep a sandbox pass. It runs on every hook of a connected session and is repeated right before an instruction or a device's allow reaches Codex; an allow that fails it is handed back to the PC, not recorded as allowed.

rc on is refused for such sessions, and a session that switches into such a mode while connected is set to rc off. `allowUnsafeModes = true` in the config disables this check; `denrei doctor` reports it. Modes such as `acceptEdits` and `auto` are allowed. Within their scope, device instructions run without asking.

## Masking

Everything that leaves the daemon is masked before it is stored in the event log or sealed: events, push payloads and Live Activity content. Matches are replaced with `[REDACTED]`:

- PEM private key blocks
- Token shapes: `xox[abprs]-…`, `ghp_…`, `github_pat_…`, `sk-…`, `AKIA[0-9A-Z]{16}`, `Authorization: Bearer …`
- `redact.extraPatterns` from the config

Masking limits what the phone shows, but it misses secrets the patterns don't match; the channel is encrypted either way. Images (attachments, the agent's images and their previews) can't be masked and are sent as they are; so are the routing fields of attachment objects.

## Fuzzing

Everything that parses input from outside the daemon has property tests that run under `cargo test` on the stable toolchain ([proptest](https://docs.rs/proptest), with no failure files written). Each test runs a bounded number of generated cases, so it fits in the normal test run. Inputs are arbitrary, and also valid ones with one part changed, so that they get past the first checks. Every test checks that no generated input makes the code panic; what a test checks besides is given below:

- **Wire formats** (`crates/denrei-proto/tests/fuzz.rs`):
  - frame headers: a length is taken exactly when it is within the limit; frames read back as written;
  - data channel messages: a frame split into messages comes back whole, and arbitrary or changed messages are handled;
  - ids and keys, also a real id or key changed in one place: a key that still parses is an uncompressed point;
  - `ice`, from arbitrary text and from a valid one with a field replaced: one that is taken reads back the same from its own encoding; candidates from arbitrary text;
  - signed addresses with a field of the body replaced: refused; push bodies, push requests and the application messages, from arbitrary JSON;
  - a channel record, a handshake or resumption message (`m2`, `m3`, `r2`, `r3`) or a sealed message changed in any byte is refused, and so is a record cut short; after a refused record, the real one still opens.
- **Hook input** (`crates/denrei-daemon/src/engine/tests/fuzz.rs`):
  - sequences of hooks from both agents, made from recorded Codex inputs and from Claude-shaped inputs with keys removed, replaced or added, and arbitrary JSON; a Codex sandbox reads as safe, so Codex sessions get turned on;
  - the transcript and rollout readers, on records of the shapes they read with arbitrary values, and arbitrary lines, from offsets at and inside line boundaries; the `turn_context` reader, on sandbox settings in their shapes or not;
  - the control socket's request parser, with each kind of request and arbitrary fields.
- **Sealed pushes** (`crates/denrei-daemon/src/push/tests.rs`, `any_push_is_handled`): pushes of any shape, sealed messages with arbitrary contents, and fresh commands with arbitrary fields. Each such command that fits in a push gets a stored result, whether it is run or refused. Launch and attachment commands are left out, since they start processes or write files.
- **Hook slimming** (`crates/denrei/src/hook.rs`): input of any shape, with long multi-byte text, in both agents' response shapes. No field is left over its limit. Without masking, what is kept of a command's output is its end, within the limit, and Codex's exit code line stays; output left out because the whole input is too large is named in `denrei_omitted`.

A longer run, from `daemon/`, sets the number of cases:

```
PROPTEST_CASES=100000 cargo test -p denrei-proto --test fuzz
PROPTEST_CASES=5000 cargo test -p denrei-daemon fuzz
PROPTEST_CASES=500 cargo test -p denrei-daemon any_push_is_handled
PROPTEST_CASES=20000 cargo test -p denrei fuzz
```

Coverage-guided fuzzing (`cargo fuzz`) needs a nightly toolchain, so it isn't part of the repository. The property tests above name the entry points such a harness would call.

## Threats and mitigations

| # | Threat | Mitigation | Residual risk |
| --- | --- | --- | --- |
| T1 | Someone on the network path reads or changes traffic | End-to-end channel on every path. The host key is pinned at pairing, and device keys are checked against the daemon's own list | Metadata (T13) |
| T2 | A stranger sends commands | Only paired, non-revoked device keys can open channels or send sealed messages. The local listener accepts only handshakes before authentication | — |
| T3 | The QR code leaks during pairing | 5-min single-use ticket. Confirmation on the Mac with the device name and fingerprint | The user presses `y` without checking |
| T4 | A lost or stolen phone | Optional app lock (Face ID). Notification actions require the phone to be unlocked. `denrei devices revoke` from the Mac | Until revoked, an unlocked phone can control the Mac |
| T5 | A replayed command | `command_id` de-duplication. Record sequence numbers. Time window for sealed messages | — |
| T6 | Another local user, or a process of another user, talks to the control socket | Socket in a `0700` directory. The peer uid is checked | Malware running as the same user (the host is already compromised) |
| T7 | Prompt injection drives the agent | The agent's own permissions and sandbox. Approvals show the full command and diff. Unsafe modes are refused | Actions allowed by `auto` or `acceptEdits` run without asking |
| T8 | An approval looks different from what will run | The full tool input is shown, never a summary of it. Inputs too large to show are not answerable on the device (`displayable: false`) | The agent-written Bash `description` in progress lines may be misleading; it is never used for approvals |
| T9 | Secrets in output reach the phone or the lock screen | Masking. Notifications use the iOS preview settings. Minimal Live Activity content ([ADR-0008](../adr/0008-minimal-live-activity-content.md)): the agent, the masked label and state, and at the `standard` level the masked directory and tool names; never commands, paths, prompts or replies | Masking can miss things. Live Activity content is plaintext to the gateway and APNs, and shows on the lock screen |
| T10 | Launches from a compromised phone | Only directories from the agent history; a concurrency limit; unsafe modes refused | Same power as T4 |
| T11 | Host keys stolen from disk | `0600` files in a `0700` directory (Keychain optional). `denrei doctor` checks the permissions | A thief with the keys can impersonate the host to devices until they are rotated |
| T12 | Flooding the local listener or the gateway | Local: limits on unauthenticated connections and a 5 s handshake deadline. Gateway: signed addresses and requests, a rate limit per recipient, Cloudflare protections | Availability only |
| T13 | Metadata exposure | No content passes through any server. Discovery tags change daily and only paired devices can recognize them (the host name and IP address of the Mac are still visible on the local network). Live Activity detail is set per device | The gateway sees APNs tokens and public keys in addresses (linking a host to its devices), and the time and size of each push. Apple sees the same for APNs. The STUN server sees the source address of every path it is asked from, and when. For example, a probe on the physical interface of a Mac with a split-tunnel VPN shows the ISP's address. A paired peer learns the candidates signaled to it: server-reflexive addresses and global host addresses, including those of interfaces ICE doesn't select. Server-reflexive candidates are sent without their related (local) address, and private host addresses are never signaled, so LAN addresses stay private. Per-attempt certificates don't link attempts. The local network sees that some `_denrei._tcp` service is there. On the local TCP path, `m1` carries the `device_id` in the clear, and `r1` the `device_id` and the `channel_id`, and the `device_id` stays the same: someone who sees that traffic can tell that the same device connects, on other days and networks too. On WebRTC they are inside DTLS |
| T14 | Unwanted pushes to a known APNs token | A push needs a binding (proof that the token's app receives there) and an address its owner signed for the sender. Payloads must be sealed and signed by a paired key; others are ignored. The gateway rate-limits per recipient | A revoked device can push until its address expires (30 days). The gateway's operator holds the APNs key and can push visible alerts and Live Activity states with any text to tokens it has seen; it can't forge sealed content, and approval actions appear only on verified content ([08-notifications](08-notifications.md#actions)) |
| T15 | A network that blocks direct connections is used to deny service | Personal Hotspot puts the phone and the Mac on one network, with no server involved | No remote access from such networks |
| T16 | Signaled candidates make one side send UDP to a third party, or to the other side's own network (reflection) | Only server-reflexive and global host candidates are signaled and accepted; private, unique local, loopback, link-local, shared (100.64/10), multicast and every other address in IANA's special-purpose registries are dropped on receipt. `denrei-rtc` enforces the rest at the datagram layer, below str0m, on every datagram str0m emits. A datagram to an address outside the signaled classes is sent only to an address that has sent the attempt an authenticated Binding request (peer-reflexive). An attempt uses at most 16 distinct (socket, remote address) tuples, or it closes. A rolling budget of 1,280 datagrams in any 60 s toward any one address, across all attempts, covers every STUN datagram, requests and responses alike, and every datagram before the channel opens; datagrams beyond it are dropped. Binding responses must come from the address the request went to, on the same socket. DTLS and data go only to a pair that answered authenticated checks ([04-transport](04-transport.md#ice)), so after open DTLS records are outside the budget. Received DTLS reaches str0m only from a (socket, address) tuple that completed an authenticated check, so an unrelated host can't end a pending handshake with a plaintext alert. ICE passwords and STUN transaction ids come from the operating system's random source, and every check and response carries `MESSAGE-INTEGRITY` keyed by the password, so a guessed transaction id can't produce a response that is accepted | A paired peer, or the holder of a pairing QR code, can still make the other side send up to that budget of STUN datagrams to a public address it names. Nothing goes to a private address unless that address itself sent an authenticated check |
| T17 | A same-user process uses device launches: it submits a launch's marker first, or swaps a candidate directory | Launch commands only from paired devices. The marker carries a 160-bit secret no device or log sees, used once, and binding needs the launch's directory. Restart cleanup signals only a process whose pid, start time, executable and marker match | A same-user process that reads the agent's command line (`ps`) has the secret; a directory replaced by a symlink after the daemon's last check is where the agent starts (same user) |
| T18 | A Codex `exec` left over from before a restart changes itself while it is being stopped | Before each signal, its pid, start time, executable and the marker in its command line are checked again; its process group is signalled only while it leads it, or once no process has its pid | An `exec` that replaces itself with the same executable without the marker after `SIGTERM` still gets `SIGKILL`, also through its original group; one that replaces itself with another program after `SIGTERM` counts as gone, so cleanup reports success while a child of it may still hold the thread |
| T19 | An agent session reads images sent to another session, or denrei's attachment files are swapped | `Read` of an attachment is allowed only for its own session, by file identity (device and inode, whatever the path's spelling), and only while the file at its stored name still has that identity, its size and a single link; reads of other files in the attachments directory are denied for every session. Files are `0600` in a `0700` directory, created only by the daemon. Uploads are bound to the device that sent them, and sessions to the attachments they used | Other tools (Bash `cat`, MCP tools) aren't checked, and a same-user process can read the files. A same-user process could also replace a file between denrei's check and the agent's read; the directory is the user's own (`0700`) |
| T20 | The gateway changes what a Live Activity shows, or the turn its **Stop** names | Live Activity content is plaintext by design ([ADR 0008](../adr/0008-minimal-live-activity-content.md)). **Stop** goes only to the host and session the app recorded for the activity, and when the app knows the session's current turn (its channel is up and caught up) it stops only that turn, and only when it is the one the content names; otherwise the host stops only the turn the content names ([07-ios-app](07-ios-app.md#live-activities-and-widgets)) | A gateway can make a Live Activity's Stop interrupt the session's current turn |

## Audit log

The daemon writes `~/Library/Logs/denrei/audit.jsonl` and rotates it after 30 days. It records pairing and revocation; rc on and rc off; commands from devices (instructions shortened to 200 characters); approvals and their decisions (who, how, the tool and a summary); launches; and rejected commands with the reason.
