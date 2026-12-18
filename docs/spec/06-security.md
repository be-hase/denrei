# 06. Security

Related ADRs: [0005](../adr/0005-p256-identities-and-e2e.md), [0008](../adr/0008-minimal-live-activity-content.md), [0009](../adr/0009-direct-connections-only.md), [0011](../adr/0011-official-builds-and-push-gateway.md), [0012](../adr/0012-webrtc-with-str0m.md)

denrei turns taps on a phone into code running on a Mac. Its security rests on three things: only paired devices and the user's own processes on the Mac (through the daemon's control socket) can send commands; nobody between the devices and the Mac can read or change the traffic; and the agents' own permission systems stay in force.

This document is where the keys, pairing, the channel handshake and resumption, sealed messages and the threat model are defined. The paths and the push gateway are in [04-transport](04-transport.md), and the format of every message in [05-protocol](05-protocol.md).

## Assets

| Asset | Examples |
| --- | --- |
| Code execution on the host | Commands run by the agents as the user, file changes |
| Secrets on the host | SSH keys, tokens, agent login data, source code |
| Conversation content | Prompts, replies, diffs, command output, images |
| Keys | Host keys, device keys, and the gateway's APNs key and gateway key ([Keys](#keys)) |

## Trust boundaries

Each party below is trusted for some things and not for others. Only the two ends of a channel are trusted with its content.

```
[iPhone: denrei app, Secure Enclave] ⇄ direct path (local TCP or WebRTC) ⇄ [Mac: denrei app, daemon] ⇄ [agents running as the user]
        trusted                     untrusted network                      trusted                constrained by their own settings

[push gateway] → [Apple APNs] → app       untrusted for content, trusted for availability
[STUN server]                             untrusted; sees public IP addresses only
[Mac's router (PCP, NAT-PMP)]             untrusted; asked for a port mapping (04-transport, Port mapping)
```

The channel never passes through a server. Notifications and the actions taken on them pass through the push gateway and APNs as sealed messages, and Live Activities as minimal plaintext ([ADR-0008](../adr/0008-minimal-live-activity-content.md)). The gateway's operator, Apple and the STUN server see metadata ([T13](#threats-and-mitigations)). None of them can read or change channel content or sealed payloads.

## Keys

Every host and device is identified by a P-256 signing key. Each side also has a separate box key that sealed messages are encrypted to.

| Key | Algorithm | Where | Use |
| --- | --- | --- | --- |
| Host signing key | P-256 ECDSA | `~/Library/Application Support/denrei/host_sign.pem`: PKCS#8 PEM, `0600`, in the daemon's `0700` data directory. `denrei init` creates it | Handshakes; owner of the Mac app's binding; push addresses and push requests; sealed messages |
| Host box key | P-256 ECDH | `host_box.pem`, beside the signing key, with the same protection | Receiving sealed messages from devices |
| Discovery key | 32 random bytes | Daemon database; on devices, a Keychain item per host | Local discovery tags ([04-transport](04-transport.md#discovery)). It protects only privacy on the local network |
| Device signing key | P-256 ECDSA | **Secure Enclave**. Its wrapped form, which only that Secure Enclave can use, is a Keychain item (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`) in the keychain access group the app shares with its notification extensions. Without a Secure Enclave (the simulator), a software key in the same item | Handshakes; owner of the app's bindings; push addresses and push requests; sealed messages |
| Device box key | P-256 ECDH | Keychain (same access class and group). Not in the Secure Enclave until the Notification Service Extension is known to be able to use one there for HPKE ([Q13](../open-questions.md)) | Decrypting pushes in the Notification Service Extension |
| Channel keys | AES-256-GCM | Memory only | Records |
| APNs key | P-256 (`.p8`, ES256 tokens) | Gateway secret `APNS_KEY_P8` | Sending pushes to APNs ([04-transport](04-transport.md#push-gateway)) |
| Gateway key | Ed25519 | Gateway secret `GATEWAY_KEY` | Signing bindings. The bind-challenge key `K_bind` and the key of the rate-limit counters are derived from it ([04-transport](04-transport.md#bindings)) |

- **Ids.** `host_id` and `device_id` are the first 16 bytes of SHA-256 over the compressed public signing key, written in lowercase base32 without padding (26 characters). They identify themselves: anyone can check that an id belongs to a key.
- **One curve.** Hosts and devices use P-256 for all their keys, so the device signing key can live in the Secure Enclave ([ADR-0005](../adr/0005-p256-identities-and-e2e.md)). Only the gateway key, which signs bindings, is Ed25519.
- **Signatures** are ECDSA P-256 with SHA-256, 64 bytes, `r || s`. Verifiers accept either form of `s`, because the Secure Enclave doesn't produce low-S signatures and requiring them would reject devices. A transcript that covers a signature hashes its low-S form ([Channel handshake](#channel-handshake)).
- **Public keys** travel as 65-byte uncompressed SEC1, `04 || x || y`, everywhere: in handshakes, pairing links and messages, push objects and sealed messages (`enc` included). Every receiver refuses other encodings (compressed, hybrid) and points that aren't on the curve.
- **Separate keys.** A side's signing key and box key are different keys, so no key both signs and decrypts. Pairing refuses a device whose box key is its signing key, and a device refuses a pairing link whose box key is the host's signing key.
- **No backups.** At start the daemon asks Time Machine to leave its data directory (`~/Library/Application Support/denrei`: the database, with the discovery key, and the host keys) out of backups, and logs a warning if it can't. The directory is never to be restored or copied to another Mac ([09-setup-and-operations](09-setup-and-operations.md#backups)). A restored copy would bring back discovery keys and push address generations that devices have moved past, and a copied one would give two Macs the same host identity. On devices, the Keychain items are `ThisDeviceOnly`, and the shared files are excluded from backups.
- **No rotation.** `denrei init` refuses to replace existing host keys, since that would orphan every device. A new host identity means removing the key files, running `denrei init` again and pairing every device again.

## Pairing

Pairing adds a device's keys to the daemon and pins the host's keys on the device. A one-time ticket `T`, carried by a QR code from the Mac's screen to the phone, authenticates the new device; the user's comparison of six words at the Mac decides.

1. **Ticket and link.** On the Mac, the Mac app's **Pair a Device** window (or `denrei pair`) asks the daemon for a ticket. The daemon opens a ticket only while its local listener runs. It creates a 32-byte random secret `T`, valid for 5 minutes. There is one open ticket per host: a new one replaces it. The daemon announces the pairing tag on the local network ([04-transport](04-transport.md#discovery)). When the Mac app has a binding for its APNs token, the daemon also signs a pairing push address that expires with the ticket. That address's sender is the **pairing push key**, a P-256 key derived from the ticket, so only a holder of `T` can push with the address:
   - private scalar = `HKDF-SHA-256(salt = "denrei-pair-push/1", ikm = T, info = counter, 32)`, read as a big-endian integer;
   - `counter` is a single byte counting up from 0 until the scalar is between 1 and n − 1.

   The Mac shows a QR code containing:

   ```
   denrei://pair?v=2&host=<host_id>&hk=<host signing public key>&bk=<host box public key>&t=<T>&pa=<pairing push address>
   ```

   Keys and `T` are base64url without padding. `pa` is the address's `body` and `sig` joined by a `.`; it is absent when the Mac app has no binding, and pairing then works only on the local network. A copyable link with the same content is shown below the QR code, for pairing an iPad that can't scan a screen.
2. **Connection.** The app scans the QR code and checks that `host` is the id of `hk` and that `bk` isn't `hk`. It looks for the pairing tag on the local network (for up to 10 s). If the tag hasn't appeared after 2 s, or a local candidate fails, and the link has `pa` and the app has its own `ios` push address for the Mac's answer, it also tries the internet path: it sends a `pair.offer` through the gateway, signed with the pairing push key. The offer carries the device's keys and an HMAC with `T`, which the daemon checks before it starts ICE ([05-protocol](05-protocol.md#signaling-messages)). On either path the app runs the pairing handshake ([below](#channel-handshake)) with the host key from the QR code pinned, so nobody on the path can intercept. The first path whose handshake the daemon takes wins the ticket; the app knows which from the daemon's first authenticated record, and closes the other.
3. **Request.** Inside the new channel, within 30 s, the device sends its name, model, signing and box public keys, its push addresses for the host, and a proof of possession: `Sign(device_sign, "denrei-pair/1" || TH3)`. The host checks that the signing key's id is the `device_id` the handshake used, the proof, that the two keys differ, and, after a `pair.offer`, that they are the keys the offer carried.
4. **Confirmation.** The Mac shows the device name and the fingerprint in the Mac app (or in the terminal for `denrei pair`), and the app shows the same words. The fingerprint is six words: bytes 0 to 5 of `SHA-256("denrei-fingerprint/1" || TH3)`, each an index into the 256 words of [`protocol/fingerprint-words.txt`](../../protocol/fingerprint-words.txt), so 48 bits. The user compares them and confirms, within 5 minutes. Only then is the device added. The ticket is used up either way. A pairing still running on a replaced ticket can't add its device.
5. **Answer.** The daemon answers `paired` with the host's details (within 20 s, or the enrollment is taken back), and the app stores the host: id, pinned signing key, box key, name, discovery key (with its epoch), the Mac app's push address for the device, and the device's enrollment (`added_at`, [Sealed messages](#sealed-messages)). A device paired again with the same key gets a new enrollment, and the channels of the one it replaces end.

Someone who sees the QR code and pairs first doesn't succeed without the confirmation, because the Mac shows *their* device name and fingerprint.

## Channel handshake

The handshake `denrei-hs/1` authenticates both ends of a channel and derives its keys. It runs over any transport ([04-transport](04-transport.md)) and is a SIGMA-style signed ephemeral Diffie–Hellman. In device mode the device proves its paired signing key; in pairing mode it proves knowledge of the ticket `T`.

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

Wire format. Each message starts with a type byte, so handshake messages and records share one stream. Keys are 65-byte uncompressed SEC1, signatures 64-byte raw `r || s`, and `mode` is one byte, `0` for a device and `1` for pairing:

```
m1     01 | version (1 byte, value 1) | mode (1) | device_id (16) | eD (65) | nD (32)
m2     02 | eH (65) | nH (32) | sigH (64)
m3     03 | sigD (64), or macD (32) when pairing
abort  0f | reason (UTF-8), during the handshake only
```

The records that follow are specified in [05-protocol](05-protocol.md#records).

- **Signing.** `Sign(key, m)` is ECDSA P-256 with SHA-256 over `m`. TH2 and TH3 are already hashes, so the signature hashes the 32-byte value again: `sigH` signs SHA-256(TH2). Implementations must not pass TH2 as a prehashed digest.
- **Low S.** `lowS(sig)` is `r || min(s, n − s)`. Either form of `sigH` verifies, and both give the same TH3, so a changed `s` on the path changes neither the keys nor the fingerprint.
- **Checks.** The device verifies `sigH` with the pinned host key. The host verifies `sigD` with the device's key from its own database, checks that the key's id is the `device_id` of `m1`, and rejects revoked devices. In pairing mode the host checks `macD` in constant time, against the open ticket (or, over the internet path, the ticket the attempt's `pair.offer` reserved).
- **Mode and version.** `mode` is in the transcript, so a pairing handshake can't be passed off as a device handshake or the reverse. The version byte isn't: the labels `denrei-hs/1` and `denrei-resume/1` stand for it, so a later version must change them ([Labels](#labels)). The host answers an `m1` of another version with an `abort` that names it.
- **Key confirmation.** The host sends no application data before `m3` is verified. The first record each side decrypts confirms that the peer derived the same keys. For the device, the channel counts as established only at the first host record it authenticates: before it, `sigH` shows the host took part, but not that it accepted `m3`. When paths race, a device-mode channel wins once `m3` is sent, and the device sends `hello` on it; a pairing channel wins only at that first record ([04-transport](04-transport.md#choosing-a-path)).
- **Aborts.** A cleartext `abort` is accepted only while the handshake runs (in place of `m2`, `r2` or `r4`). On an established channel, close reasons travel inside records, so nobody on the path can forge them.
- **Forward secrecy.** Ephemeral keys give forward secrecy. Channel keys are never stored.
- **Resumption.** A channel made by a device handshake can be resumed on another transport ([below](#channel-resumption)); a pairing channel can't.

### Channel resumption

Resumption moves an established channel to another transport without a new handshake: from the local path to the internet path or back, or onto a new connection after the old one broke. It works while the daemon process that made the channel still runs and keeps it. The record keys and sequence numbers carry on, and each side sends again what the other hasn't acknowledged ([05-protocol](05-protocol.md#records)).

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
r1     05 | version (1 byte, value 1) | device_id (16) | channel_id (16) | nD (32)
r2     06 | nH (32) | next_h (u64) | macH (32)
r3     07 | next_d (u64) | macD (32)
r4     08 | macA (32)
```

- `u64` is 8 bytes big-endian, on the wire and in the MAC inputs.
- `next_h` is the host's `ack` for the device's records when it writes `r2`: the next `seq` it expects of the device. `next_d` is the device's `ack` for the host's records when it writes `r3` ([05-protocol](05-protocol.md#records)). Records the peer sends again from there that the side already holds are duplicates, and dropped.
- `resume` is the channel's resumption secret from the handshake (above). It is used only for these MACs and never encrypts anything.

**Proof and binding.** `macD` proves that the device holds the channel's secret, which only the two ends of the handshake derived; `macH` and `macA` prove the same of the host. All three cover fresh nonces from both sides, so an exchange seen on the path can't be replayed, and their labels differ, so none can be reflected as another. The host accepts `r1` only for a channel it keeps whose `device_id` is the one in `r1`, and only while that device is still paired with the enrollment, signing key included, that made the channel. Over the internet path the attempt must also be a device-mode attempt of the same device, offered in its current enrollment, as for `m1` ([04-transport](04-transport.md#signaling)).

**Order.** The exchange counts as a handshake for the limits ([04-transport](04-transport.md#limits)): it must finish within 5 s, and until `r3` is verified the connection counts as unauthenticated.

1. The device checks `macH`, then that `next_h` is at most the number of records it has sent, and only then sends `r3`.
2. The host verifies `macD` in constant time, and checks `next_d` the same way.
3. As one step, with the engine's device records locked, the host checks again that it still keeps the channel, that the 10-minute window hasn't passed, that the device's enrollment and key are unchanged, and that no later resumption of the channel that it answered has moved the channel already (so a late `r3` from an abandoned attempt can't move it back). It then hands the new transport to the channel, registered with the device, so that a revocation from then on ends it.
4. The channel's task takes the new transport before anything else it has to do, and before it reads the old transport again: a record it was already taking in from the old one is the last. If it takes it only after the 5 s, the device has given that transport up: the task lets it go too, and the channel waits for another resumption.
5. That move is the host's switch. From then on the host reads and writes the channel only on the new transport, and closes the old one if it is still open: records still arriving on it are not read, and frames still queued for it are dropped (the records among them are sent again on the new one). An error on the old transport after the move can't end the channel.
6. Only then does the host send `r4`, followed by the records it sends again and new ones. The device sends records on the new transport only after `r4`.

**One at a time.** A device has at most one resumption of a channel in progress: it closes a transport it tried to resume on before it tries another. The host takes one `r1` per connection.

| Device's situation | What it does |
| --- | --- |
| Before sending `r3`, the resumption fails (a wrong `macH`, a broken transport, the 5 s passing) | Closes only the new transport. The old one, if still open, goes on carrying the channel |
| Has sent `r3` (its switch) | Can't tell whether the host has moved the channel, so it stops using the old transport and closes it |
| Has sent `r3`, and no valid `r4` comes within the 5 s (an `abort`, a wrong `r4`, a broken transport) | Closes the new transport too and keeps the channel. It resumes again with a new `r1` (fresh nonces) on another transport: the host either moved the channel to a transport that is now closed, or kept it on the old one, closed as well, and either way waits for a resumption |
| Gets an `abort` answering `r1` (the host doesn't keep the channel), or an authenticated error | Gives the channel up. After an `abort` answering `r1`, it may run `m1` on the same transport if it is still open |

**Refusal.**

- The host answers `r1` with a cleartext `abort` when it doesn't keep the channel (unknown, past the window, ended), when the channel isn't one of the `device_id` in `r1`, when the device's enrollment changed, and when the version isn't 1. After such an `abort` the transport stays open: the device may send `m1` on it, within the same 5 s, for a new channel. A second `r1` on it is refused, and the transport closed.
- The host answers `r3` with an `abort` and closes the transport when `macD` is wrong, or when the checks before switching fail. When `next_d` is above what it has sent, it also ends the channel.
- A device that finds `macH` wrong closes the transport and keeps the channel. One whose `next_h` is above what it has sent ends its channel.
- Once the device has given the channel up, it makes a new channel with a full handshake on that transport or another, and fills the gap with `hello` ([05-protocol](05-protocol.md#hello)). Someone on the path can force that by forging an `abort`, as they could by breaking the connection.

**Nonces.** Records keep their keys and sequence numbers, so each record is sealed once. A side keeps the bytes of each record it sent until the peer acknowledges it, and sends exactly those bytes again, never a new record under a used sequence number. A side that has lost its records (the app was terminated) can't resume, and makes a new channel.

**What the daemon keeps** per channel, in memory only, all of it outliving the transport:

- the channel id, the device id and its enrollment;
- the record keys and sequence state, and the resumption secret;
- the records it sent and hasn't seen acknowledged (about 8 MiB at most, [05-protocol](05-protocol.md#records));
- the messages it received that its application hasn't yet taken in;
- the channel's application state: its event cursors, what it was sent and is waiting for.

The channel goes on while it has no transport: events are sealed and kept until the window is full, and the session catches up from the event log after that.

**What ends it.** A channel without a transport is kept for 10 minutes from when the daemon saw its transport end; then it ends. It also ends:

- when the daemon stops;
- when the device is revoked, paired again or its key changes;
- on an authenticated error in the record layer, such as an `ack` above what was sent. (After `hello`, an application message that can't be parsed gets a `bad_request` result, and the channel goes on);
- when a side can't send again what the other asks for;
- when the channel reaches its limit of 2^32 records or 64 GiB of plaintext per direction ([05-protocol](05-protocol.md#records));
- when the daemon keeps 4 channels of the device without a transport and a fifth one loses its own: the one that lost it first ends.

What can't be authenticated (a record that doesn't decrypt, a malformed frame, a broken or silent connection) closes only the transport: the channel stays and can be resumed. So does a gap, a record that decrypts with a `seq` above the next expected ([05-protocol](05-protocol.md#records)): the records before it were lost with a transport, and the resumption sends them again. An ended channel can't be resumed.

**Failed opens.** A transport closes at the first record that fails to open, and the channel goes on only on a transport the device resumes it on, after an authenticated exchange of fresh nonces. So someone without the channel's secret gets at most one forged record per transport the device opens, whatever they send. AES-GCM accepts a forged record with probability about ℓ / 2^128 for a record of ℓ blocks, at most about 2^-113 for the largest record. A channel sees far fewer than 2^32 transports, so its keys stay well within the integrity bound.

### Verification

The handshake, channel resumption, record layer and sealed messages are specified with test vectors ([05-protocol](05-protocol.md#test-vectors)), and were reviewed for 1.0 ([Q11](../open-questions.md)). They are also modeled: [ProVerif models](../model/proverif/README.md) of the handshake in both modes, pairing, the channel keys, resumption, sealed messages and revocation; a [Quint model](../model/README.md) of the record layer's bookkeeping; and bounded [Kani proofs](../model/kani.md) of the parsers of network bytes.

## Sealed messages

Sealed messages are one-shot messages, for when no channel exists. They travel as pushes ([04-transport](04-transport.md#push-gateway)), so the gateway and APNs carry them but can't read or change them.

| Direction | Use | Construction |
| --- | --- | --- |
| Device → host | Notification actions, Live Activity buttons, signaling (`rtc.offer`, `pair.offer`, `push.addresses`, `address.ack`) | HPKE base mode (RFC 9180), suite DHKEM(P-256, HKDF-SHA256), HKDF-SHA256, AES-256-GCM, to the host box key. `info = "denrei-sealed/1" || host_id || device_id`, empty `aad`. The plaintext is signed by the device |
| Host → device | Notification content, the references of Live Activities the daemon starts, signaling (`rtc.answer`, `rtc.reject`, `host.address`, `address.ack`) | Same suite, to the device box key. `info = "denrei-push/1" || host_id || device_id`. The plaintext is signed by the host |

The plaintext is `len (u32, big-endian) || payload || Sign(sender, info || payload)`, and the sealed message is `enc (65, uncompressed) || ciphertext`. The receiver checks the signature with the key of the party named in `info`: the device for messages to the host, the host for messages to a device.

A `pair.offer` comes from a device the host doesn't know yet. Its signature is checked with the `sign_key` it carries, whose id must be the `device_id` in `info`. It is accepted only for the open ticket and with a valid HMAC proof of `T`, and the pairing that follows must use the same keys. The pairing handshake then proves knowledge of `T` again, bound to the transcript.

**Enrollment.** A device's signing key can outlive its enrollment: it can be revoked and paired again with the same key. So every sealed message a paired device sends carries `enrollment`, the `added_at` of the enrollment it was paired with (from `paired` or `welcome`), inside the signed payload. The daemon refuses one whose `enrollment` isn't the device's current one ([05-protocol](05-protocol.md#sealed-one-shot-messages)), so a message sealed before a revocation can't act on the enrollment after it. `pair.offer` is the exception: it makes the enrollment, and is bound to the ticket instead.

**Replays and freshness.** HPKE doesn't stop replays; the receivers do:

| Message | Check |
| --- | --- |
| Commands (`cmd`) | `command_id` de-duplication per sender, kept in the daemon's database, so a restart doesn't accept a command again. `sent_at` within the last 10 minutes, and at most a minute ahead of the daemon's clock (for a device clock that runs ahead) |
| Signaling | A random 16-byte `id` and `expires`, at most 10 minutes (plus a minute for clocks) ahead. Each side keeps the ids it has taken until they expire, at least 10 minutes, and at most 4,096 of them; while that many are kept, new messages are dropped. The daemon keeps them in its database, so a restart doesn't accept a message again |
| Push address updates | A generation number: an old address can't replace a newer one |

Commands from notifications are also bound to what the user saw: a stop to the turn's generation, a decision to the digest of what the approval showed ([05-protocol](05-protocol.md#sealed-one-shot-messages)). A Live Activity's **Stop** names the host and session the app recorded for the activity, and the turn's `gen` from the content shown, which isn't verified. A changed `gen` either names a turn that is no longer current, and the stop is refused, or names the current turn, which is then stopped ([T20](#threats-and-mitigations), [08-notifications](08-notifications.md#buttons)).

**Limits.** Sealed messages are encrypted to a static box key, so they have no forward secrecy: whoever later gets a box private key can read every message to it recorded before. The construction authenticates the sender (by the signature inside) but doesn't stop replays or late delivery: freshness, expiry and de-duplication are the receiver's checks above, made by the application, not by HPKE.

## Labels

Every hash, MAC, key derivation and signature input starts with its own label, so a value made for one purpose can't be used for another. A new version of a construction changes its labels.

| Label | Used in | Defined in |
| --- | --- | --- |
| `denrei-hs/1` | TH2 | [Channel handshake](#channel-handshake) |
| `denrei/1 d2h`, `denrei/1 h2d`, `denrei/1 channel id`, `denrei/1 resume` | HKDF-Expand of the channel keys, id and resumption secret | [Channel handshake](#channel-handshake) |
| `denrei/1` | Record additional data | [05-protocol](05-protocol.md#records) |
| `denrei-resume/1` | TR2 | [Channel resumption](#channel-resumption) |
| `denrei/1 resume host`, `denrei/1 resume device`, `denrei/1 resume done` | `macH`, `macD`, `macA` | [Channel resumption](#channel-resumption) |
| `denrei-pair/1` | Proof of possession in the pairing request | [Pairing](#pairing) |
| `denrei-fingerprint/1` | The fingerprint words | [Pairing](#pairing) |
| `denrei-pair-push/1` | HKDF salt of the pairing push key | [Pairing](#pairing) |
| `denrei-sealed/1`, `denrei-push/1` | HPKE `info` and the signature inside, device → host and host → device | [Sealed messages](#sealed-messages) |
| `denrei-local/1`, `denrei-local-pair/1` | Discovery tags and the pairing tag | [04-transport](04-transport.md#discovery) |
| `denrei-binding/1`, `denrei-push-address/1`, `denrei-push-request/1`, `denrei-bind/1`, `denrei-bind-confirm/1`, `denrei-bind-renew/1`, `denrei-bind-child/1` | Bindings, push addresses, push requests and bind messages | [04-transport](04-transport.md#canonical-forms) |

## Local listener, pairing and the gateway

These are the ways in for someone who isn't paired, and what each one accepts.

- **Local listener.** Anyone on the same network can connect to the daemon's port. Before the handshake completes, the daemon accepts nothing but handshake and resumption messages, within the limits in [04-transport](04-transport.md#limits). A device handshake needs a paired, non-revoked device key. A pairing handshake is accepted only while a ticket is open.
- **Pairing.** `T` is never sent to any server: the QR code carries it from the Mac's screen to the phone. The pairing handshake proves knowledge of it, and the confirmation at the Mac decides. The daemon takes up at most one pairing per ticket, from either path:
  - The live ticket has at most one reservation, for one internet attempt and `sign_key`. A `pair.offer` reserves it only after its seal, its proof, its `reply` address and its `ice` all check out.
  - Only a valid `m3` on that attempt's data channel, or a local pairing handshake that proves `T` first, uses the ticket up. A local pairing that wins closes the reserved attempt.
  - A release concerns only that ticket and attempt: if the attempt closes first (an answer the gateway refuses leaves it open until its deadline), the ticket is open again. If that pairing fails or drops, a new ticket is needed ([05-protocol](05-protocol.md#signaling-messages)).
  - Anyone holding the QR code can still use up a ticket; the confirmation at the Mac protects enrollment. The pairing address in the QR code lets only holders of `T` push to the Mac app, and expires with the ticket.
- **Gateway.** The gateway authorizes pushes, not devices. A push needs a binding, which proves the recipient's app receives pushes at the token; an address signed by the recipient; and a request signed by the sender that the address names ([04-transport](04-transport.md#push-gateway)). What a paired device may do is decided only by the daemon.

## Revocation

Revoking a device (in the Mac app's device list, or `denrei devices revoke <name or id>`) cuts it off at once and drops what it asked for that hasn't taken effect.

What it does:

- marks the device revoked, and makes the daemon ignore its sealed messages and offers;
- closes its channels and its internet attempts at once;
- drops its push addresses;
- replaces the discovery key (with the next epoch), so the revoked device can't recognize the host on the local network; the other devices get the new key at once on their channels, and in new push addresses;
- ends its Live Activities ([08-notifications](08-notifications.md#withdrawal));
- discards its instructions still queued (`prompt.state` `discarded`, saying the device was revoked; one being handed to a `Stop` hook isn't delivered);
- cancels its `starting` launches and stops what they started; a bound launch of its whose first prompt isn't queued yet loses that prompt;
- deletes the results of its sealed messages kept for its next channel.

What it leaves:

- Sessions it launched that are already bound keep running: they are the user's sessions, at the PC and from other devices, and the revoked device can no longer reach them.
- Instructions it had delivered and decisions it had made stand ([03-session-lifecycle](03-session-lifecycle.md#transitions)).

The revocation and the work it drops are stored in one transaction: if that write fails, the revocation fails. Ending its Live Activities is best effort: the ends are sent after that write, and one not yet sent when the daemon stops isn't sent later. The device still holds the Mac app's address for it, so it can make the Mac app receive pushes until that address expires (at most 30 days); the daemon ignores them, and the gateway rate-limits them.

## Unsafe modes

denrei refuses sessions that would run device instructions without any check:

| Agent | Refused when |
| --- | --- |
| Claude Code | `permission_mode` is `bypassPermissions` |
| Codex | The approval policy is `never` (it arrives as `bypassPermissions`); or the sandbox is off according to the rollout's latest `turn_context` (`danger-full-access`, a disabled permission profile, or unrestricted file-system access, including a writable `/`); or the sandbox can't be verified at all: the session has no rollout (`--ephemeral`), or it can't be read, records no sandbox settings, or records ones denrei doesn't know ([02-agent-adapters](02-agent-adapters.md#codex)) |

- The Codex check fails closed: only settings known to keep a sandbox pass. It runs on every hook of a connected session and is repeated right before an instruction or a device's allow reaches Codex; an allow that fails it is handed back to the PC, not recorded as allowed.
- rc on is refused for such sessions, and a session that switches into such a mode while connected is set to rc off, with a notice to the devices.
- `allow_unsafe_modes = true` in the `[attach]` section of the config ([09-setup-and-operations](09-setup-and-operations.md#configuration)) disables these checks.
- Modes such as `acceptEdits` and `auto` are allowed. Within their scope, device instructions run without asking.

## Masking

Masking keeps common secret shapes off the phone and out of pushes. Events, push payloads and Live Activity content are masked before they are stored in the event log or sealed. Some command results aren't masked: launch candidate paths and vocabulary terms are the user's own names and go as they are ([05-protocol](05-protocol.md#launching), [05-protocol](05-protocol.md#vocabulary)). Matches are replaced with `[REDACTED]`:

| Pattern | Matches |
| --- | --- |
| `-----BEGIN … PRIVATE KEY-----` to `-----END … PRIVATE KEY-----` | PEM private key blocks |
| `xox[abprs]-…` | Slack tokens |
| `ghp_…`, `gho_…`, `ghu_…`, `ghs_…`, `ghr_…`, `github_pat_…` | GitHub tokens |
| `sk-…` | API keys of that shape |
| `AKIA[0-9A-Z]{16}` | AWS access key ids |
| `Authorization: Bearer …` (any case) | The token; the `Authorization: Bearer ` prefix is kept |
| `[redact] extra_patterns` in the config | Regular expressions of the user's own |

The exact expressions, with their minimum lengths, are in `daemon/crates/denrei-daemon/src/redact.rs`. Ids and protocol values in a message (such as session and launch ids) are left alone, so a custom pattern can't break them; a tool's input and other content are masked whatever their keys.

Masking limits what the phone shows, but it misses secrets the patterns don't match; the channel is encrypted either way. Images (attachments, the agent's images and their previews) can't be masked and are sent as they are; so are the routing fields of attachment objects.

## Fuzzing

The Rust code that parses input from outside the daemon has property tests, which run under `cargo test` on the stable toolchain ([proptest](https://docs.rs/proptest), with no failure files written). Each test runs a bounded number of generated cases, so it fits in the normal test run. Inputs are arbitrary, and also valid ones with one part changed, so that they get past the first checks. Every test checks that no generated input makes the code panic; what a test checks besides is given below.

- **Wire formats** (`crates/denrei-proto/tests/fuzz.rs`):
  - frame headers: a length is taken exactly when it is within the limit; frames read back as written;
  - data channel messages: a frame split into messages comes back whole, and arbitrary or changed messages are handled;
  - ids and keys, also a real id or key changed in one place: a key that still parses is an uncompressed point;
  - `ice`, from arbitrary text and from a valid one with a field replaced: one that is taken reads back the same from its own encoding; candidates from arbitrary text;
  - signed addresses with a field of the body replaced: refused;
  - push bodies, push requests, signaling and the application messages, from arbitrary JSON;
  - a channel record, a handshake or resumption message (`m2`, `m3`, `r2`, `r3`) or a sealed message changed in any byte is refused, and so is a record cut short; after a refused record, the real one still opens.
- **Hook input** (`crates/denrei-daemon/src/engine/tests/fuzz.rs`):
  - sequences of hooks from both agents, made from recorded Codex inputs and from Claude-shaped inputs with keys removed, replaced or added, and arbitrary JSON; a Codex sandbox reads as safe, so Codex sessions get turned on;
  - the transcript and rollout readers, on records of the shapes they read with arbitrary values, and arbitrary lines, from offsets at and inside line boundaries; the `turn_context` reader, on sandbox settings in their shapes or not;
  - the control socket's request parser, with each kind of request and arbitrary fields.
- **Sealed pushes** (`crates/denrei-daemon/src/push/tests.rs`, `any_push_is_handled`): pushes of any shape, sealed messages with arbitrary contents, and fresh commands with arbitrary fields. Each such command that fits in a push gets a stored result, whether it is run or refused. Launch and attachment commands are left out, since they start processes or write files.
- **Hook slimming** (`crates/denrei/src/hook.rs`): input of any shape, with long multi-byte text, in both agents' response shapes. No field is left over its limit, and no character is split. Without masking, what is kept of a command's output is its end, within the limit, and Codex's exit code line stays; output left out because the whole input is too large is named in `denrei_omitted`.

A longer run, from `daemon/`, sets the number of cases:

```
PROPTEST_CASES=100000 cargo test -p denrei-proto --test fuzz
PROPTEST_CASES=5000 cargo test -p denrei-daemon fuzz
PROPTEST_CASES=500 cargo test -p denrei-daemon any_push_is_handled
PROPTEST_CASES=20000 cargo test -p denrei fuzz
```

The parsers of network bytes in `denrei-proto` and `denrei-rtc` also have bounded [Kani proofs](../model/kani.md), which cover every input up to a stated size. The STUN and port mapping (PCP, NAT-PMP) answers in `denrei-rtc` are covered by those proofs and by unit tests, not by property tests. Coverage-guided fuzzing (`cargo fuzz`) needs a nightly toolchain, so it isn't part of the repository. The property tests above name the entry points such a harness would call.

## Threats and mitigations

| # | Threat | Mitigation | Residual risk |
| --- | --- | --- | --- |
| T1 | Someone on the network path reads or changes traffic | End-to-end channel on every path. The host key is pinned at pairing, and device keys are checked against the daemon's own list | Metadata (T13) |
| T2 | A stranger sends commands | Only paired, non-revoked device keys can open channels or send sealed messages, and a sealed message must name the device's current enrollment. The local listener accepts only handshakes before authentication | — |
| T3 | The QR code leaks during pairing | 5-minute single-use ticket. Confirmation on the Mac with the device name and fingerprint | The user confirms without comparing the words |
| T4 | A lost or stolen phone | Optional app lock (Face ID, Touch ID or the passcode). Notification actions require the phone to be unlocked. Revocation from the Mac app or `denrei devices revoke` | Until revoked, an unlocked phone can control the Mac. A Live Activity's **Stop** works on a locked phone: it can interrupt a turn, nothing more |
| T5 | A replayed command or signaling message | `command_id` de-duplication and a 10-minute `sent_at` window for commands; ids and `expires` for signaling, both kept across restarts; generations for push addresses. Record sequence numbers on channels | — |
| T6 | Another local user, or a process of another user, talks to the control socket | Socket `0600` in the `0700` data directory. The peer uid is checked on every connection | Any process running as the same user, the agents' own commands included, can use the socket: send commands, and open a pairing ticket and confirm it, which adds a device |
| T7 | Prompt injection drives the agent | The agent's own permissions and sandbox. Approvals show the full command and diff. Unsafe modes are refused | Actions allowed by `auto` or `acceptEdits` run without asking |
| T8 | An approval looks different from what will run | The full tool input is shown, never a summary of it. Inputs too large to show are not answerable on the device (`displayable: false`). A decision is bound to the digest of what was shown | The agent-written Bash `description` in progress lines may be misleading; it is never used for approvals |
| T9 | Secrets in output reach the phone or the lock screen | Masking. Notifications use the iOS preview settings. Minimal Live Activity content ([ADR-0008](../adr/0008-minimal-live-activity-content.md)): the agent, the masked label and state, and at the `standard` level the masked directory and tool names; never commands, paths, prompts or replies | Masking can miss things. Live Activity content is plaintext to the gateway and APNs, and shows on the lock screen |
| T10 | Launches from a compromised phone | Only directories from the agent history; a concurrency limit (`max_launched`); unsafe modes refused | Same power as T4 |
| T11 | Host keys stolen from disk | `0600` files in the `0700` data directory, which the daemon asks Time Machine to leave out of backups | Any process running as the user, the agents' own commands included, can read the files. A thief with the keys can impersonate the host to devices, and read sealed messages sent to it, recorded before or after, until the host gets new keys and every device pairs again |
| T12 | Flooding the local listener or the gateway | Local: at most 16 unauthenticated connections, a 5 s handshake deadline, frames of at most 512 KiB ([04-transport](04-transport.md#limits)). Gateway: signed addresses and requests, 30 pushes a minute per token, limits on bind challenges per token and per client address ([04-transport](04-transport.md#bindings)) | Availability only |
| T13 | Metadata exposure | No channel content passes through any server, and sealed payloads are opaque to the servers they cross. Live Activity content is plaintext to the gateway and APNs (T9). Discovery tags change daily and only paired devices can recognize them (the host name and IP address of the Mac are still visible on the local network). Live Activity detail is set per device | See [T13 in detail](#t13-in-detail) |
| T14 | Unwanted pushes to a known APNs token | A push needs a binding (proof that the token's app receives there) and an address its owner signed for the sender. Payloads must be sealed and signed by a paired key; others are ignored. The gateway rate-limits per token | A revoked device can push until its address expires (30 days). The gateway's operator holds the APNs key and can push visible alerts and Live Activity states with any text to tokens it has seen; it can't forge sealed content, and approval actions appear only on verified content ([08-notifications](08-notifications.md#actions)) |
| T15 | A network that blocks direct connections is used to deny service | Personal Hotspot puts the phone and the Mac on one network, with no server involved | No remote access from such networks |
| T16 | Signaled candidates make one side send UDP to a third party, or to the other side's own network (reflection) | See [T16 in detail](#t16-in-detail) | A paired peer, or the holder of a pairing QR code, can still make the other side send up to the budget of STUN datagrams to a public address it names. Nothing a peer signals makes either side send to a private address unless that address itself sent an authenticated check (the daemon's port-mapping requests go to its own default gateway) |
| T17 | A same-user process uses device launches: it submits a launch's marker first, or swaps a candidate directory | Launch commands only from paired devices (local clients only with `dev_local_clients`, for development). The marker carries a 160-bit secret no device or log sees, used once, and binding needs the launch's directory. Restart cleanup signals only a process whose pid, start time, executable and marker match | A same-user process that reads the agent's command line (`ps`) has the secret; a directory replaced by a symlink after the daemon's last check is where the agent starts (same user) |
| T18 | A Codex `exec` left over from before a restart changes itself while it is being stopped | Before each signal, its pid, start time, executable and the marker in its command line are checked again; its process group is signalled only while it leads it, or once no process has its pid | An `exec` that replaces itself with the same executable without the marker after `SIGTERM` still gets `SIGKILL`, also through its original group; one that replaces itself with another program after `SIGTERM` counts as gone, so cleanup reports success while a child of it may still hold the thread |
| T19 | An agent session reads images sent to another session, or denrei's attachment files are swapped | `Read` of an attachment is allowed only for its own session, by file identity (device and inode, whatever the path's spelling), and only while the file at its stored name still has that identity, its size and a single link; reads of other files in the attachments directory are denied for every session. Files are `0600` in a `0700` directory, created only by the daemon. Uploads are bound to the device that sent them, and sessions to the attachments they used | Other tools (Bash `cat`, MCP tools) aren't checked, and a same-user process can read the files. A same-user process could also replace a file between denrei's check and the agent's read; the directory is the user's own (`0700`) |
| T20 | The gateway changes what a Live Activity shows, or the turn its **Stop** names | Live Activity content is plaintext by design ([ADR-0008](../adr/0008-minimal-live-activity-content.md)). **Stop** goes only to the host and session the app recorded for the activity. When the app knows the session's current turn (its channel is up and caught up), it stops only that turn, and only when it is the one the content names; otherwise the host stops only the turn the content names ([07-ios-app](07-ios-app.md#live-activities-and-widgets)) | A gateway can make a Live Activity's Stop interrupt the session's current turn |
| T21 | Host or device state is restored from a backup or copied to another machine | The daemon asks Time Machine to leave its data directory out of backups (it logs a warning if it can't). On devices, keys and host locators are `ThisDeviceOnly` Keychain items (the signing key can't leave the Secure Enclave), and shared files are excluded from backups | A manual copy of the data directory gives two Macs the same host identity, and brings back old discovery keys and address generations; such a Mac pairs its devices again ([09-setup-and-operations](09-setup-and-operations.md#backups)) |

### T13 in detail

What each observer learns. No channel content passes through any server:

| Observer | Learns |
| --- | --- |
| Gateway | APNs tokens and public keys in addresses (linking a host to its devices), the time, size and kind of each push, and the plaintext Live Activity content |
| Apple (APNs) | The APNs token, the time, size and kind of each push, the sender's id in sealed pushes, and the plaintext Live Activity content. Not the push addresses |
| STUN server | The source address of every path it is asked from, and when. For example, a probe on the physical interface of a Mac with a split-tunnel VPN shows the ISP's address |
| A paired peer | The candidates signaled to it: server-reflexive addresses and global host addresses, including those of interfaces ICE doesn't select. Server-reflexive candidates are sent without their related (local) address, and private host addresses are never signaled, so LAN addresses stay private. Per-attempt certificates don't link attempts |
| The local network | That some `_denrei._tcp` service is there, and the Mac's host name and IP address. On the local TCP path, `m1` carries the `device_id` in the clear, and `r1` the `device_id` and the `channel_id`, and the `device_id` stays the same: someone who sees that traffic can tell that the same device connects, on other days and networks too. On WebRTC they are inside DTLS |

### T16 in detail

`denrei-rtc` enforces these rules ([04-transport](04-transport.md#ice)):

- **Signaled classes.** Only server-reflexive and global host candidates are signaled and accepted. Private, unique local, loopback, link-local, shared (100.64/10), multicast and every other address in IANA's special-purpose registries are dropped on receipt.
- **Datagram layer.** `denrei-rtc` enforces the rest at the datagram layer, below str0m, on every datagram str0m emits. A datagram to an address outside the signaled classes is sent only to an address that has sent the attempt an authenticated Binding request (peer-reflexive).
- **Tuples.** An attempt uses at most 16 distinct (socket, remote address) tuples, or it closes.
- **Budget.** A rolling budget of 1,280 datagrams in any 60 s toward any one address, across all attempts, covers every STUN datagram, requests and responses alike, and every datagram before the channel opens; datagrams beyond it are dropped. DTLS and data go only to a pair that answered authenticated checks, so after the channel opens DTLS records are outside the budget.
- **Responses.** Binding responses must come from the address the request went to, on the same socket.
- **DTLS sources.** Received DTLS reaches str0m only from a (socket, address) tuple that completed an authenticated check, so an unrelated host can't end a pending handshake with a plaintext alert.
- **Randomness.** ICE passwords and STUN transaction ids come from the operating system's random source, and every check and response carries `MESSAGE-INTEGRITY` keyed by the password, so a guessed transaction id can't produce a response that is accepted.

## Audit log

Planned: the daemon doesn't write it yet. Until it does, the operational log (`daemon.jsonl`, [09-setup-and-operations](09-setup-and-operations.md#logs)) records some of these events, without content.

The daemon is to write `~/Library/Logs/denrei/audit.jsonl` and rotate it after 30 days. It records:

- pairing and revocation;
- rc on and rc off;
- commands from devices (instructions shortened to 200 characters);
- approvals and their decisions (who, how, the tool and a summary);
- launches;
- rejected commands, with the reason.
