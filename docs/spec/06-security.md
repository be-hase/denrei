# 06. Security

Related ADRs: [0005](../adr/0005-p256-identities-and-e2e.md), [0009](../adr/0009-direct-connections-only.md), [0011](../adr/0011-official-builds-and-push-gateway.md), [0012](../adr/0012-webrtc-with-str0m.md), [0013](../adr/0013-mac-distribution.md), [0017](../adr/0017-signaling-through-a-relay.md), [0018](../adr/0018-reaching-a-mac-through-another-mac.md)

Denrei turns taps on a phone into code running on a Mac. Its security rests on three things:

1. Only paired devices can send commands, and only the Mac app can pair a device.
2. Nobody between the devices and the Mac can read or change channel content or sealed messages.
3. The agents' own permission systems stay in force.

The first holds against the user's other programs only in a build signed with a team identifier (Denrei for Mac), where the daemon checks that pairing and the Mac app's requests come from the app itself. Any process of the user can still read the daemon's state, end sessions and revoke devices, and can write the daemon's database and config file, which are the user's own files. A build that isn't signed with a team identifier, such as one made with `cargo build`, trusts every process of the user with everything the control socket offers ([Control socket](#control-socket)).

This document is where the keys, pairing, the channel handshake and resumption, sealed messages and the threat model are defined. The paths and the relay are in [04-transport](04-transport.md), and the format of every message in [05-protocol](05-protocol.md).

## Assets

| Asset | Examples |
| --- | --- |
| Code execution on the host | Commands run by the agents as the user, file changes |
| Secrets on the host | SSH keys, tokens, agent login data, source code |
| Conversation content | Prompts, replies, diffs, command output, images |
| Keys | Host keys and device keys ([Keys](#keys)) |
| The Mac app itself | What the official Denrei for Mac installs and updates to: the update signing key, the Developer ID identity ([Updates of Denrei for Mac](#updates-of-denrei-for-mac)) |

## Trust boundaries

Each party below is trusted for some things and not for others. Only the two ends of a channel are trusted with its content.

```
[iPhone: Denrei app, Secure Enclave] ⇄ direct path (local TCP or WebRTC) ⇄ [Mac: Denrei app, daemon] ⇄ [agents running as the user]
        trusted                     untrusted network                      trusted                constrained by their own settings

[relay gateway (Cloudflare Worker)]       untrusted for content, trusted for availability
[STUN server]                             untrusted; sees public IP addresses only
[Mac's router (PCP, NAT-PMP)]             untrusted; asked for a port mapping (04-transport, Port mapping)
[website, GitHub Releases] → Mac app      untrusted; serve the appcast and the updates, which must be signed (Updates of Denrei for Mac)
```

The channel never passes through a server. The offers that set up the internet path, and a device's unpairing, pass through the relay gateway as sealed messages, and the Mac's replies come back the same way ([04-transport](04-transport.md#relay)). The gateway's operator, Cloudflare and the STUN server see metadata ([T13](#threats-and-mitigations)). None of them can read or change channel content or sealed messages.

## Keys

Every host and device is identified by a P-256 signing key. Each side also has a separate box key that sealed messages are encrypted to.

| Key | Algorithm | Where | Use |
| --- | --- | --- | --- |
| Host signing key | P-256 ECDSA | PKCS#8 PEM. A build signed with a team identifier keeps it in the user's login keychain, as a generic-password item (service `denrei host_sign`, account the data directory's path). Other builds keep it in `~/Library/Application Support/denrei/host_sign.pem`, `0600`, in the daemon's `0700` data directory. `denrei init` creates it ([Host key storage](#host-key-storage)) | Handshakes; grants and the proof on the relay connection; sealed messages |
| Host box key | P-256 ECDH | Beside the signing key: the keychain item `denrei host_box`, or `host_box.pem` with the same protection | Receiving sealed messages from devices |
| Discovery key | 32 random bytes | Daemon database; on devices, a Keychain item per host | Local discovery tags ([04-transport](04-transport.md#discovery)). It protects only privacy on the local network |
| Device signing key | P-256 ECDSA | **Secure Enclave**. Its wrapped form, which only that Secure Enclave can use, is a Keychain item (`kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`) in the app's keychain access group (the extensions have no access to it). Without a Secure Enclave (the simulator), a software key in the same item | Handshakes; relay requests; sealed messages |
| Device box key | P-256 ECDH | Keychain (same access class and group) | Opening the replies hosts seal to the device |
| Device notification key | P-256 ECDH | Keychain (same access class), in a group the app shares with its notification extension. On Android, with the box key | Opening what a notification says. It is apart from the box key, so the extension can open nothing else |
| Gateway notification key | P-256 ECDH | Gateway secret `NOTIFY_KEY`; its public key is built into the apps | Opening the push tokens in notification addresses ([04-transport](04-transport.md#notification-addresses)) |
| APNs signing key | P-256 ECDSA (Apple's) | Gateway secret `APNS_KEY` | Sending through APNs |
| FCM service account key | RSA (Google's) | Gateway secret `FCM_KEY` | Sending through FCM |
| Pairing relay key | P-256 ECDSA | Derived from the ticket `T` on both sides, never stored ([Pairing](#pairing)) | Relay requests of a `pair.offer` |
| Channel keys | AES-256-GCM | Memory only | Records |
| Limit key | HMAC-SHA-256, at least 32 bytes | Gateway secret `LIMIT_KEY` | Naming the gateway's counters of client addresses, hosts and tokens, so they hold none of these ([04-transport](04-transport.md#requests)) |
| Update signing key | Ed25519 (Sparkle's EdDSA) | The login keychain of the Mac that publishes releases, or a password manager instead, and one exported copy kept off that Mac; the official Mac app holds its public key (`SUPublicEDKey`) | Signing the Mac app's updates ([Updates of Denrei for Mac](#updates-of-denrei-for-mac)) |

- **Ids.** `host_id` and `device_id` are the first 16 bytes of SHA-256 over the compressed public signing key, written in lowercase base32 without padding (26 characters). They identify themselves: anyone can check that an id belongs to a key.
- **One curve.** Hosts and devices use P-256 for all their keys, so the device signing key can live in the Secure Enclave ([ADR-0005](../adr/0005-p256-identities-and-e2e.md)). Only the update signing key, which is Sparkle's, is Ed25519.
- **Signatures** are ECDSA P-256 with SHA-256, 64 bytes, `r || s`. Verifiers accept either form of `s`, because the Secure Enclave doesn't produce low-S signatures and requiring them would reject devices. A transcript that covers a signature hashes its low-S form ([Channel handshake](#channel-handshake)).
- **Public keys** travel as 65-byte uncompressed SEC1, `04 || x || y`, everywhere: in handshakes, pairing links and messages, grants and sealed messages (`enc` included). Every receiver refuses other encodings (compressed, hybrid) and points that aren't on the curve.
- **Separate keys.** A side's signing key and box key are different keys, so no key both signs and decrypts. Pairing refuses a device whose box key is its signing key, and a device refuses a pairing link whose box key is the host's signing key.
- **No backups.**
  - **Data directory.** At start the daemon asks Time Machine to leave its data directory (`~/Library/Application Support/denrei`: the database, with the discovery key, and the host key files of a build that keeps them there) out of backups, and logs a warning if it can't. The directory is never to be restored or copied to another Mac ([08-setup-and-operations](08-setup-and-operations.md#backups)).
  - **Why.** A restored copy would bring back discovery keys that devices have moved past, and a copied one that holds the key files would give two Macs the same host identity.
  - **Login keychain.** The login keychain, where a signed build keeps the host keys, is not excluded: Time Machine and Migration Assistant carry it with the rest of the user's account, encrypted under the keychain's password. A Mac restored or migrated that way, with the same data directory path, has the host identity without the database, so its devices aren't paired with it and pair again.
  - **Devices.** On devices, the Keychain items are `ThisDeviceOnly`, and the shared files are excluded from backups.
- **No rotation.** `denrei init` never replaces existing host keys, since that would orphan every device: it says that they exist and leaves them as they are. A new host identity means removing the keys (the two keychain items, or the two key files), running `denrei init` again and pairing every device again.
- **No export.** No command prints or exports the private keys. The CLI shows only the host id, and the daemon only the public keys, where the protocol carries them.

### Host key storage

Where the daemon keeps the host keys depends on how its executable is signed:

| Build | Where |
| --- | --- |
| Signed with a team identifier (Denrei for Mac, Debug builds signed by a team included) | The user's login keychain, named explicitly rather than the default keychain or the search list. Each key is a generic-password item whose service is `denrei host_sign` or `denrei host_box` and whose account is the canonical path of the data directory, so a `DENREI_HOME` elsewhere never finds this Mac's keys. The item is created by the signed `denrei` executable (the daemon, or `denrei init`), so its access list trusts that code alone: another program that asks for it makes macOS ask the user first |
| Unsigned, or signed ad hoc (`cargo build`, a Debug build signed to run locally) | `host_sign.pem` and `host_box.pem` in the data directory, `0600`. Such a build refuses to create key files when the login keychain already holds a signed build's keys for the same data directory, since they would be a second identity |
| A signature that can't be read | Neither: the daemon doesn't start, and `denrei init` fails |

- **Moving files into the keychain.** A signed build whose keychain has no signing key, and that finds a signing key file in the data directory (left by an unsigned build of an earlier setup), moves both key files at the daemon's start:
  1. It adds both keys to the keychain.
  2. It reads them back and compares them.
  3. Only then does it overwrite each file with zeros and remove it. Only a regular file with a single name is overwritten; a link is only removed.

  A start cut short is finished at the next one: every file left beside the keychain's keys is checked before any is removed. A regular file that holds the keychain's key, or zeros from an overwrite cut short, is removed. Anything else (another key, a link) stops the daemon with an error naming it, since only the user can choose between two identities.
- **A keychain that can't be read.** When the keychain is locked, refuses access, or can't be searched, the daemon stops with an error that says so. New keys are never made in that case: they would unpair every device.
- **New keys** are made only when there is no signing key, in the keychain or in a file (a box key alone, left by an interrupted run, is replaced). `denrei init` checks whether keys exist without reading them, so it causes no keychain prompt; making them runs under a lock that the daemon's move into the keychain also takes.
- **What remains.** Another program of the user can still ask for the items; macOS then asks the user, who may allow it. A `denrei` executable re-signed so that it no longer meets the requirement the items recorded (another team, another bundle ID) gets the same prompt. Moving the data directory (another `DENREI_HOME`, a renamed home folder) changes the account the keys are looked up by: none are found there, and the Mac app's `denrei init` makes a new identity.

## Pairing

Pairing adds a device's keys to the daemon and pins the host's keys on the device. A one-time ticket `T`, carried by a QR code from the Mac's screen to the phone, authenticates the new device; the user's comparison of six words decides: the pairing exists only once it is confirmed both at the Mac and on the device, in either order.

1. **Ticket and link.** The Mac creates a one-time ticket and shows it as a QR code and a link.
   - **Who asks.** On the Mac, the Mac app's **Pair a New Device** window asks the daemon for a ticket. In a build that isn't signed with a team identifier, `denrei pair` in a terminal can too; a signed daemon takes pairing only from the Mac app ([Control socket](#control-socket)).
   - **The ticket.** The daemon opens a ticket only while its local listener runs. It creates a 32-byte random secret `T`, valid for 5 minutes. There is one open ticket per host: a new one replaces it.
   - **Announcing.** The daemon announces the pairing tag on the local network ([04-transport](04-transport.md#discovery)).
   - **Pairing grant.** While the daemon runs its relay connection and pairing over the internet is on, it also signs a pairing grant that expires with the ticket ([04-transport](04-transport.md#grants)). The grant's sender is the **pairing relay key**, a P-256 key derived from the ticket, so only a holder of `T` can send under it:
     - private scalar = `HKDF-SHA-256(salt = "denrei-pair-relay/1", ikm = T, info = counter, 32)`, read as a big-endian integer;
     - `counter` is a single byte counting up from 0 until the scalar is between 1 and n − 1.

   The Mac shows a QR code containing:

   ```
   denrei://pair?v=2&host=<host_id>&hk=<host signing public key>&bk=<host box public key>&t=<T>&g=<pairing grant>
   ```

   Keys and `T` are base64url without padding. `g` is the grant's `body` and `sig` joined by a `.`; it is absent when the daemon issues no pairing grant, and pairing then works only on the local network. **Copy Link** below the QR code copies a link with the same content, for pairing an iPad that can't scan a screen.
2. **Connection.**
   - **Reading the link.** The app scans the QR code, or takes the link pasted into its pairing screen, and checks that `host` is the id of `hk` and that `bk` isn't `hk`. A link opened from outside the app (the system camera, another app, a web page) first shows a step that asks whether to pair with the Mac that shows it, and nothing goes on the network until the user taps **Continue**.
   - **Local network.** It looks for the pairing tag on the local network (for up to 10 s).
   - **Internet.** If the tag hasn't appeared after 2 s, or a local candidate fails, and the link has `g`, it also tries the internet path: it sends a `pair.offer` through the relay under the pairing grant, in a request signed with the pairing relay key, and gets the answer in the reply. The offer carries the device's keys and an HMAC with `T`, which the daemon checks before it starts ICE ([05-protocol](05-protocol.md#pairoffer)).
   - **Handshake.** On either path the app runs the pairing handshake ([below](#channel-handshake)) with the host key from the QR code pinned, so nobody on the path can intercept.
   - **Winner.** The first path whose handshake the daemon takes wins the ticket; the app knows which from the daemon's first message on it (`pair.host`), and closes the other.
3. **Request.** Inside the new channel, within 30 s, the device sends its name, model, signing and box public keys, and a proof of possession: `Sign(device_sign, "denrei-pair/1" || TH3)`. The host checks that the signing key's id is the `device_id` the handshake used, the proof, that the two keys differ, and, after a `pair.offer`, that they are the keys the offer carried.
4. **Confirmation.** The user compares six words shown on both screens, and confirms on both.
   - **What is shown.** Once the request checks out, the daemon names its Mac to the device (`pair.host`). The Mac shows the device name and the fingerprint in the Mac app (or in the terminal for `denrei pair`), and the app shows the same words under the Mac's name, with **Words match** and **Cancel**. When the Mac's name reads as that of a Mac already paired with another id (compared without regard to case, accents, width and spaces), the app shows a warning naming that Mac before **Words match**.
   - **The fingerprint** is six words: bytes 0 to 5 of `SHA-256("denrei-fingerprint/1" || TH3)`, each an index into the 256 words of [`protocol/fingerprint-words.txt`](../../protocol/fingerprint-words.txt), so 48 bits.
   - **Deciding.** The user confirms at the Mac and taps **Words match** on the device, in either order; the device sends its decision on the channel (`pair.confirm`). The side that confirmed first waits for the other: the Mac says "Waiting for the iPhone…" with **Cancel**, the app "Waiting for the Mac…". A confirmation at the Mac can still be cancelled there while the device hasn't confirmed.
   - **Ending.** A cancel on either side, the Mac's pairing window closing, the device's connection ending, or 5 minutes passing since the request ends the attempt on both sides, with nothing stored. The other side says so ("Cancelled on the iPhone.", "Cancelled on the Mac.", "The pairing timed out."). The 5 minutes run from the request, whoever is slower to read the words; the ticket is used up either way. A pairing still running on a replaced ticket can't add its device.
5. **Answer.** Only once both have confirmed does the daemon add the device and answer `paired` with the host's details (within 20 s, or the enrollment is taken back).
   - **What the app stores.** The host's id, pinned signing key, box key, name, discovery key (with its epoch), the device's grant for the relay, and the device's enrollment (`added_at`, [Sealed messages](#sealed-messages)). The app takes a `paired` only after its own user confirmed.
   - **A cancel that crosses the answer.** When the device's user cancels just as the Mac's user confirms, the `paired` may already be on its way. The app then waits a moment for it, and if it comes, unpairs the device again ([Unpairing](#unpairing)), so the Mac drops it too. The same goes for a host the app couldn't store.
   - **Pairing again.** A device paired again with the same key gets a new enrollment, and the channels of the one it replaces end.

Someone who sees the QR code and pairs first doesn't succeed without the confirmation at the Mac, because the Mac shows *their* device name and fingerprint. The other way round, a pairing link from someone else's Mac (sent in a message, or shown on a web page) gets the phone to pair with that Mac only if the user continues past the first step and then taps **Words match** without having seen the words on a Mac of their own; a name that reads as one already paired gets a warning first. Neither side keeps a pairing the other didn't confirm.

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
- **Checks.** The device verifies `sigH` with the pinned host key. The host verifies `sigD` with the device's key from its own database, checks that the key's id is the `device_id` of `m1`, and rejects revoked devices: one whose latest enrollment was revoked completes the handshake only to be told so, with `unpaired` as the one message on that channel, and no other message is taken from it ([Unpairing](#unpairing)). In pairing mode the host checks `macD` in constant time, against the open ticket (or, over the internet path, the ticket the attempt's `pair.offer` reserved).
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

**Proof and binding.**

- **Proof.** `macD` proves that the device holds the channel's secret, which only the two ends of the handshake derived; `macH` and `macA` prove the same of the host. All three cover fresh nonces from both sides, so an exchange seen on the path can't be replayed, and their labels differ, so none can be reflected as another.
- **Binding.** The host accepts `r1` only for a channel it keeps whose `device_id` is the one in `r1`, and only while that device is still paired with the enrollment, signing key included, that made the channel. Over the internet path the attempt must also be a device-mode attempt of the same device, offered in its current enrollment, as for `m1` ([04-transport](04-transport.md#signaling)).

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

Sealed messages are one-shot messages, for when no channel exists. They travel through the relay, a device's message in a request and the host's in the reply ([04-transport](04-transport.md#relay)), so the gateway carries them but can't read or change them.

| Direction | Use | Construction |
| --- | --- | --- |
| Device → host | Sealed commands, signaling (`rtc.offer`, `pair.offer`, `unpaired`) | HPKE base mode (RFC 9180), suite DHKEM(P-256, HKDF-SHA256), HKDF-SHA256, AES-256-GCM, to the host box key. `info = "denrei-sealed/1" || host_id || device_id`, empty `aad`. The plaintext is signed by the device |
| Host → device | Replies: command results, signaling (`rtc.answer`, `rtc.reject`, `unpaired`, `unpaired.ack`) | Same suite, to the device box key. `info = "denrei-push/1" || host_id || device_id`. The plaintext is signed by the host |
| Host → device | What a notification says ([04-transport](04-transport.md#what-a-notification-says)) | Same suite, to the device's notification key. `info = "denrei-notify/1" || host_id || device_id`. The plaintext is signed by the host |

The plaintext is `len (u32, big-endian) || payload || Sign(sender, info || payload)`, and the sealed message is `enc (65, uncompressed) || ciphertext`. The receiver checks the signature with the key of the party named in `info`: the device for messages to the host, the host for messages to a device.

A `pair.offer` comes from a device the host doesn't know yet. Its signature is checked with the `sign_key` it carries, whose id must be the `device_id` in `info`. It is accepted only for the open ticket and with a valid HMAC proof of `T`, and the pairing that follows must use the same keys. The pairing handshake then proves knowledge of `T` again, bound to the transcript.

**Enrollment.** A device's signing key can outlive its enrollment: it can be revoked and paired again with the same key. So every sealed message a paired device sends carries `enrollment`, the `added_at` of the enrollment it was paired with (from `paired` or `welcome`), inside the signed payload. The daemon refuses one whose `enrollment` isn't the device's current one ([05-protocol](05-protocol.md#sealed-one-shot-messages)), so a message sealed before a revocation can't act on the enrollment after it. `pair.offer` is the exception: it makes the enrollment, and is bound to the ticket instead. From a device whose latest enrollment was revoked, only unpairing is taken, for that enrollment ([Unpairing](#unpairing)). The host's `unpaired` names the enrollment too, and the device acts on it only for the enrollment it holds.

**Replays and freshness.** HPKE doesn't stop replays; the receivers do:

| Message | Check |
| --- | --- |
| Commands (`cmd`) | `command_id` de-duplication per sender, kept in the daemon's database, so a restart doesn't accept a command again. `sent_at` within the last 10 minutes, and at most a minute ahead of the daemon's clock (for a device clock that runs ahead) |
| Notifications | A request by its time, 5 minutes, and at a hub also by its `id` ([04-transport](04-transport.md#notifications)). The device keeps the `event`s it has shown for two days, at most 256, and shows one again without a sound. For one older than two days it shows the fixed text. Nothing acts on a notification but a tap, which opens the session it names |
| Signaling | A random 16-byte `id` and `expires`, at most 10 minutes (plus a minute for clocks) ahead. Each side keeps the ids it has taken until they expire, at least 10 minutes, and at most 4,096 of them; while that many are kept, new messages are dropped. The daemon keeps them in its database, so a restart doesn't accept a message again |

Sealed commands are also bound to what the user saw: a stop to the turn's generation, a decision to the digest of what the approval showed ([05-protocol](05-protocol.md#sealed-one-shot-messages)).

**The relay request.** A sealed message travels inside a relay request that the sender signs with its own signing key, under a grant the host signed ([04-transport](04-transport.md#requests)). The gateway checks those signatures; the daemon checks the seal and the signature inside, and takes a device's message only under that device's own grant. The relay request's signature lets the gateway refuse strangers; it adds nothing the receiver relies on.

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
| `denrei-pair-relay/1` | HKDF salt of the pairing relay key | [Pairing](#pairing) |
| `denrei-pair-offer/2` | The HMAC proof of `T` in a `pair.offer` | [05-protocol](05-protocol.md#pairoffer) |
| `denrei-sealed/1`, `denrei-push/1` | HPKE `info` and the signature inside, device → host and host → device (the replies) | [Sealed messages](#sealed-messages) |
| `denrei-local/1`, `denrei-local-pair/1` | Discovery tags and the pairing tag | [04-transport](04-transport.md#discovery) |
| `denrei-relay-grant/1`, `denrei-relay-request/1`, `denrei-relay-host/1` | Grants, relay requests, and the host's proof on its relay connection | [04-transport](04-transport.md#canonical-forms) |
| `denrei-notify-address/1`, `denrei-notify-request/1` | Notification addresses and requests | [04-transport](04-transport.md#notifications) |
| `denrei-notify-token/1` | HPKE `info` of the token in an address | [04-transport](04-transport.md#notification-addresses) |
| `denrei-notify/1` | HPKE `info` and the signature inside of what a notification says | [Sealed messages](#sealed-messages) |
| `denrei-notify-hub/1`, `denrei-notify-hub-reply/1` | HPKE `info` of a notification handed to a hub, and the exported key of the hub's answer | [04-transport](04-transport.md#through-a-hub-to-the-gateway) |
| `denrei-limit-ip/1`, `denrei-limit-host/1`, `denrei-limit-token/1` | The gateway's counters of client addresses, hosts and tokens | [04-transport](04-transport.md#canonical-forms) |

## Local listener, pairing and the gateway

These are the ways in for someone who isn't paired, and what each one accepts.

- **Local listener.** Anyone on the same network can connect to the daemon's port. The listener is on every interface, but a connection whose source address is outside the Mac's own networks (as over routed IPv6, or from beyond a VPN) is closed at accept, before anything is read ([04-transport](04-transport.md#local-path)). Before the handshake completes, the daemon accepts nothing but handshake and resumption messages, within the limits in [04-transport](04-transport.md#limits). A device handshake needs a paired, non-revoked device key. A pairing handshake is accepted only while a ticket is open.
- **Pairing.** `T` is never sent to any server: the QR code carries it from the Mac's screen to the phone. The gateway sees only the pairing relay key's public key, derived one way from it. The pairing handshake proves knowledge of it, and the confirmations at the Mac and on the device decide. The daemon takes up at most one pairing per ticket, from either path:
  - The live ticket has at most one reservation, for one internet attempt and `sign_key`. A `pair.offer` reserves it only after its grant, its seal, its proof and its `ice` all check out.
  - Only a valid `m3` on that attempt's data channel, or a local pairing handshake that proves `T` first, uses the ticket up. A local pairing that wins closes the reserved attempt.
  - A release concerns only that ticket and attempt: if the attempt closes first, the ticket is open again. If that pairing fails or drops, a new ticket is needed ([05-protocol](05-protocol.md#signaling-messages)).
  - Anyone holding the QR code can still use up a ticket; the confirmation at the Mac protects enrollment. The pairing grant in the QR code lets only holders of `T` send through the relay to the Mac, and expires with the ticket.
- **Gateway.** The gateway authorizes relay requests, not devices. A request needs a grant the host signed for the sender's key, and the sender's signature ([04-transport](04-transport.md#requests)). What a paired device may do is decided only by the daemon: under a device's grant it takes only messages sealed and signed by that device, for its current enrollment.

## Control socket

The daemon's control socket ([01-architecture](01-architecture.md#local-control-socket)) is how the CLI and the Mac app reach it. Only the user's processes can connect: the socket is `0600` in the `0700` data directory, and the daemon drops a connection whose peer uid isn't the user's.

**Who may do what.** Requests fall in two groups:

| Open to any process of the user | Only the Mac app, in a signed build |
| --- | --- |
| The `hook` request, which does nothing; the CLI commands `ping`, `status`, `local`, `internet`, `off`, `devices.list`, `devices.revoke`, `devices.rename`, `resume.list` and `resume.release`. They read state, take access away (`resume.release` takes a device's conversation away from it, which any terminal of the user can do by opening the conversation), or rename a device; none adds a device or grants access | `pair` and its `pair_confirm`, every `app` request (the menu's status), any other CLI command, and the development client's `client` |

The `hook` request stays open because the agents run the older `denrei hook` that sends it, which can't be tied to a signature. The daemon reads nothing of it ([02-agent-adapters](02-agent-adapters.md#the-agent-plugins)).

**The peer check.** A daemon signed with a team identifier lives in the app, at `<App>.app/Contents/Helpers/denrei`.

- At start it finds the app around itself, checks that the app's signature is issued by Apple to the same team, and that its code identifier is its `CFBundleIdentifier`. From those it makes the requirement `anchor apple generic and certificate leaf[subject.OU] = "<team>" and identifier "<bundle ID>"`. The app meets it, and other code only if the same team signed it with the same identifier.
- For a request of the second group, the daemon looks up the process at the other end by the audit token the kernel recorded when it connected (`LOCAL_PEERTOKEN`), never by pid or path, and checks its running code against the requirement (`SecCodeCopyGuestWithAttributes`, `SecCodeCheckValidity`). The check is made once per connection, on its first line.
- A refused request gets a one-line answer, such as "pairing is done from the Denrei for Mac menu bar app in signed builds", and the connection closes.
- The Mac app opens its control connections close-on-exec, so no program it starts inherits one.

| The daemon's signature | Peer check | Logged at start | `denrei doctor` |
| --- | --- | --- | --- |
| A team identifier, in an app it can verify | On | info | `ok    control socket` |
| A team identifier, but no app it can verify around it (not in `Contents/Helpers`, an app of another team, an app whose code identifier isn't its bundle ID) | Every request of the second group is refused | error | `FAIL  control socket`, with the reason |
| None, or ad hoc (`cargo build`, a Debug build signed to run locally) | Off: any process of the user may make every request | warning | `WARN  control socket` |

**The development client.** The `client` request, which lets a process stand in for a device without pairing, and `denrei dev-client`, which uses it, exist only in builds with the Cargo feature `dev-client` (which `e2e-unsignaled-classes` turns on too). Such a build says so in its log at start. `scripts/check-release-build.sh` refuses a binary built with it, and the Mac app's Release build and `mac/scripts/release.sh` run that check.

**What remains.**

- The open commands let a process of the user read the daemon's state, end sessions (`denrei end`), and revoke or rename devices. In a signed build it can't add a device, and so can't send a device's commands, such as the answer to an approval. With `resume.release` it can also take a launched Claude Code conversation away from its device: let go of the process, drop what is queued, interrupt the turn under way (naming it), and keep the conversation from starting while that process lives (for about 45 seconds at a time when the daemon can't tell the process by its pid and start time). A terminal of the user can do much the same by opening the conversation.
- A process of the user can change what the daemon works from. The database is the user's file: writing a device into it directly adds that device without any pairing. It can also edit the config file (for example `allow_unsafe_modes`), or stop the daemon and start the signed binary itself with other settings. The peer check guards the control socket, not these files.
- The app is found by the helper's path, and trusted as long as it is signed by the team. A process that controls the app can make its requests: a Debug build of the Mac app carries `get-task-allow`, so a debugger of the same user can attach to it; Release builds don't.
- A build that isn't signed with a team identifier has no peer check: any process of the user, an agent's command included, can open a pairing ticket and confirm it, which adds a device.

## Revocation

Revoking a device (in the Mac app's device list, or `denrei devices revoke <name or id>`), or the device unpairing itself ([Unpairing](#unpairing)), cuts it off at once and drops what it asked for that hasn't taken effect.

What it does:

- marks the device revoked, and makes the daemon ignore its sealed messages and offers, except for unpairing: through the relay, anything else it sends gets only the reply `unpaired` ([Unpairing](#unpairing));
- closes its channels and its internet attempts at once;
- replaces the discovery key (with the next epoch), so the revoked device can't recognize the host on the local network; the other devices get the new key at once on their channels, and in their next `welcome`;
- discards its instructions still queued (`prompt.state` `discarded`, saying the device was revoked; one being handed over isn't delivered);
- cancels its `starting` launches and stops what they started; a bound launch of its whose first prompt isn't queued yet loses that prompt;
- closes no terminal at the Mac for it any more: one it asked to have closed, now or once it is idle (`session.take_over`, or `launch.start` with `take_over`), stays open unless it was signalled already;
- deletes the results of its sealed messages kept for its next channel.

What it leaves:

- Sessions it launched that are already bound keep running: they are the user's sessions, at the PC and from other devices, and the revoked device can no longer reach them.
- Instructions it had delivered and decisions it had made stand ([03-session-lifecycle](03-session-lifecycle.md#transitions)).

The revocation and the work it drops are stored in one transaction: if that write fails, the revocation fails. The device still holds its grant, which the gateway honors until it expires (at most 90 days after the device's last connection): its relay requests still reach the daemon, which takes from them only unpairing and answers the rest with `unpaired`, and the gateway rate-limits them.

The daemon logs each revocation: "revoked a device" for one at the Mac, "a device unpaired itself" for one the device asked for. A device that unpaired itself on its channel loses its access at once; that channel ends right after the acknowledgement (at most 3 s later).

### Unpairing

Ending a pairing on one side tells the other, so neither keeps a pairing the other has dropped ([05-protocol](05-protocol.md#unpairing)).

**Forget on the device.** The app removes the Mac from its list at once, and keeps a pending unpairing for it, in the Keychain: the Mac's keys, the enrollment, the Mac's grant for the device, and what finds the Mac on the local network (its discovery key and the address it was last reached at). It then sends `unpaired`, signed by the device key and naming the enrollment: on the channel if one is open, or else through the relay and on the local network, until the Mac acknowledges it. The daemon revokes the enrollment exactly as `denrei devices revoke` does, and acknowledges it on the channel or in the relay's reply. An `unpaired` for another enrollment than the current one does nothing, so a replayed or delayed one can't remove a later pairing; the replay checks of signaling apply as well.

- **Through the relay.** While the app is in the foreground and holds a usable grant from the Mac, it sends `unpaired` through the relay: at once, then a minute after each try, doubling up to 6 hours, and never before the `Retry-After` the gateway asked for. A reply `unpaired.ack` for the enrollment ends it, and so does a reply `unpaired` for it (the Mac had removed the device already). Anything else (the Mac not connected to the relay, no reply, a refusal) settles nothing.
- **On the local network.** While the app is in the foreground, it also looks for the Mac on the local network (by its Bonjour tag, and at its last address) and, once it finds it, opens a channel only to send `unpaired` ([05-protocol](05-protocol.md#unpairing)). It tries when it comes to the foreground, when the network changes, when the Mac shows up with Bonjour while it waits (a Mac already showing as the wait begins doesn't end it), and otherwise every 30 s, doubling up to 10 minutes. The channel is authenticated as any other: the device handshake with the device key, which stays on the device (it is the device's own, used with every Mac), against the pinned host key. The internet path isn't tried: where the relay reaches the Mac, `unpaired` goes through it.
- **Right before sending.** Right before `unpaired` is sealed, on any path, the app checks again that it is still telling that Mac (not stopped, not past its time, not paired again). A Mac stored without an enrollment isn't told at all: nothing would tell its pairing from a later one.
- **Until when.** The pending unpairing ends when the Mac acknowledges it, on any path; when an authenticated `unpaired` from the Mac says it removed the device too, or a `welcome` names another enrollment (a later pairing: the forgotten one is gone there, and the later one isn't ended); when the user stops trying; or 30 days after Forget, or earlier once nothing can reach the Mac (no usable grant and nothing that finds it on the local network; in a build without a gateway, nothing that finds it). Thirty days is long enough for a Mac that is away (a laptop on a trip) to come back. Past that the Mac has likely moved on (a new address, a discovery key replaced at a revocation), and keeping the Mac's discovery key on the device any longer would only let it recognize that Mac on a network. Pairing the Mac again ends it at once, and a try under way that finds the Mac paired again sends nothing.
- **What goes with it.** The Mac's grant, discovery key and last address are kept only with a pending unpairing that is still telling the Mac, and are deleted with it.
- **Stopping.** The app lists each Mac it is still telling, with a way to stop trying. Stopping deletes the record at once, and the app says to revoke the device at the Mac (Paired Devices… in the Denrei menu), which keeps the device until then.
- **Cleartext.** A refusal in cleartext ("this device is not paired") settles nothing: it could come from anyone on the network. The app keeps trying until the record ends as above.

**Revoked at the Mac.** The daemon tells the device the next time the device reaches it; it sends nothing on its own. A device that connects gets `unpaired`, signed by the host key and naming the enrollment, on an authenticated channel: the daemon completes the device handshake for the revoked key and sends it as the first message. A device that sends anything else through the relay for that enrollment (an offer, a command) gets the same `unpaired` as the reply. Pairing the device again ends this. The device checks the message with the pinned host key and its enrollment, removes the Mac as **Forget** does (without sending an `unpaired` of its own), acknowledges it on a channel, and says that the Mac removed it. A device that never reaches the Mac again keeps the Mac in its list until its user removes it.

**Authenticated and cleartext refusals.** Only an authenticated `unpaired` removes a Mac by itself. A handshake `abort` such as "this device is not paired" is cleartext, which anyone on the path can send: the app shows it, and offers **Forget** to remove the Mac, but doesn't act on it alone ([07-ios-app](07-ios-app.md#lifecycle)).

## Unsafe modes

Denrei refuses sessions that would run device instructions without any check:

| Agent | Refused when |
| --- | --- |
| Claude Code | `permission_mode` is `bypassPermissions` |
| Codex | No permission mode was chosen, and the thread's own approval policy never asks or isn't one Denrei knows, or its sandbox is off (`danger-full-access`), isn't one Denrei knows, or lets it write outside the session's directory; or, with any mode, its permission profile can't be kept ([02-agent-adapters](02-agent-adapters.md#settings)) |

- The Codex check fails closed: only settings known to ask and to keep a sandbox pass. It runs before each turn the daemon starts, and each turn names the policy and the sandbox that passed. An instruction it refuses is dropped, with why.
- A Claude Code process that reports such a mode is ended, with a notice to the devices.
- `allow_unsafe_modes = true` in the `[attach]` section of the config ([08-setup-and-operations](08-setup-and-operations.md#configuration)) disables these checks.
- Modes such as `acceptEdits` and `auto` are allowed. Within their scope, device instructions run without asking.
- **Past conversations and resuming.** A paired device can list the agent's past conversations in a candidate directory and resume one ([02-agent-adapters](02-agent-adapters.md#past-conversations)). What it gets is bounded: an id, a title of at most 80 characters, a time and two flags for each, at most 25 a page. The daemon reads, off the engine lock and within a time limit, only what it needs for that: Claude Code's transcripts of that directory and of the worktrees agents made of its repository (only regular files, in project directories that aren't links, under a `projects/` that isn't one, 1 MiB and 64 lines of the start of each for its directory, and 256 KiB of the end of those on the page; a link put in place of one of them between its check and its read isn't seen, but a read stays inside the user's own files either way), `claude agents --json --all`, and Codex's index of threads through a `codex app-server` of its own run with hooks off, which writes nothing. A conversation's content doesn't go to the device this way, but for its title, which may be made of its first prompt and is masked ([Masking](#masking)). A conversation is resumed only in the candidate directory it ran in (or a linked Git worktree of its repository that an agent made, checked against the repository's own record of it, not only by its path), with its id passed only in the form of a UUID, after the agent says it doesn't run (and, for Codex, its rollout wasn't written to in the last 2 minutes), and while no earlier launch of it is still stopping what it started; it binds only to that conversation's own session.
- **Closing a terminal's Claude Code.** A paired device can have the daemon end Claude Code in a terminal at the Mac, to go on with its conversation ([02-agent-adapters](02-agent-adapters.md#closing-a-terminal-for-a-device)). It can end nothing else: only the process the daemon itself showed it, named by an HMAC no device can make up, and only while the session record and the system say that it is the user's own interactive Claude Code with that conversation: its program is Claude Code's, by its path, and it has a controlling terminal. It gets one `SIGTERM`, alone. A program of the user's that writes a false record could have one of the user's own processes ended that way, which it can do itself.
- **The ChatGPT app's log.** While the daemon has a Codex thread open, it reads the newest lines of the ChatGPT app's log (`~/Library/Logs/com.openai.codex`, regular files only, at most 1 MiB of a file at once) for the threads that app couldn't open since another Codex has them, and lets go of those ([02-agent-adapters](02-agent-adapters.md#given-back-to-the-app)). It takes the thread's id, in the form of a UUID, and nothing else: no line is kept or sent to a device, and Denrei's own log gets the id alone. A program of the user's that writes a false line there can have an open thread let go of, once nothing runs in it. The next instruction opens it again.
- **The shell's variables.** The agents the daemon starts have the variables of the user's shell, tokens included, as they have in a terminal ([02-agent-adapters](02-agent-adapters.md#the-shells-variables)). The Mac app hands them to the daemon on its input: they are in no file, no argument and no log. What an agent prints of them is masked for devices as any output is ([Masking](#masking)).
- **The daemon's Claude Code processes.** A Claude Code session launched or resumed from a device runs as `claude -p` in the daemon's process ([02-agent-adapters](02-agent-adapters.md#claude-code-1)). Print mode skips Claude Code's workspace trust dialog, so it runs only in a candidate directory (one Claude Code's own history shows it ran in) or the directory of a conversation of it. Its permission settings and the user's rules stay in force: every request it makes goes to a device as an approval, and one devices can't show is denied, never allowed. It always starts with an explicit `--permission-mode`, checked against the configuration at each start, so Claude Code's own configuration (a `defaultMode` of `bypassPermissions`) never picks it; before the first instruction, its answer to `initialize` must name a version of at least 2.1.354 and a mode the daemon allows, or it is ended, and the same holds for every mode it reports later. The daemon's `PreToolUse` hook is registered through `initialize` for every tool call, so the attachment checks ([T19](#threats-and-mitigations), [Attachments](02-agent-adapters.md#attachments)) apply whatever Claude Code's rules allow without asking; a read whose file couldn't be looked up in time is denied, not left to those rules. Its environment is the daemon's without Claude Code's own variables, so it has whatever credentials and settings the daemon's environment has. It leads a process group of its own, which ends with it and with the daemon: as the daemon stops, and, after a daemon that was killed, at its next start. The group is signalled only while the daemon can tell it is still its own: before the exited process is reaped. After a restart it isn't the daemon's child, so no group is signalled: the process is looked up again right before each signal, and signalled alone, only while it has the pid and the start time the daemon kept; a pid that can't be looked up isn't signalled, and its conversation stays held (`leftover`) rather than counting as free. What it started that outlived it is left alone, as after any crash: only the process writes the conversation. After a restart, no conversation is shown free (and no command given) until the watcher has looked for it. A window remains between that look and the signal, in which the process may end and its pid go to a new process: macOS has no handle that names one process for good (Linux's pidfd), so it is kept short, not closed. Only while the conversation is free (`released`) does the daemon give a device the command to open it at the Mac, and nothing the daemon does makes it free while a process it doesn't run is known to have it open (an End of a session open at the Mac leaves it `mac`), so the user isn't led to run two processes on one conversation; one opened there anyway is seen by its session record. A terminal's hooks of a conversation the daemon runs still get the attachment check (T19). Right before a start, records that can't be read count as a conversation that may be open at the Mac: nothing starts. They are read again the same way before the daemon shows a conversation free or gives the command, and records that can't be read then give no command. The app shows the command only while it is connected to the Mac, since what it last heard may be out of date. A command copied while the conversation was free can still be run after a device took it up again; Claude Code's own warning about a conversation open in another terminal, and the watcher, which lets go of the daemon's process within 2 seconds (or after its turn), are what is left then.
- **Default permission mode.** A Claude Code session started with no mode chosen runs in the mode a terminal of the Mac starts in, which is `auto` unless the user's settings say otherwise ([02-agent-adapters](02-agent-adapters.md#settings), [ADR-0030](../adr/0030-default-is-the-terminals-mode.md)): Claude Code's classifier then decides on most calls, and few approvals come to the device. It is never `bypassPermissions`.
- **Launch settings.** A device can choose a launched session's model, effort and permission mode ([02-agent-adapters](02-agent-adapters.md#settings)). They become arguments of the agent's command, so each is checked against a fixed list (a model name against letters, digits and `.-_:[]`, never starting with `-`; a Codex effort level may also be one of the catalog `codex debug models` prints for the model, if it is lowercase letters, digits, `-` and `_`, never starting with `-`) and passed as its own argument, never through a shell. `bypassPermissions` is refused unless `allow_unsafe_modes` is set, and the app never offers it. Codex takes only `manual`, `plan` and `auto`, never full access. Each turn the daemon starts on a Codex thread names its approval policy, reviewer and sandbox ([02-agent-adapters](02-agent-adapters.md#settings)), all made by the daemon, never taken from the thread, so the turn runs with what was checked whatever the thread was changed to at the Mac. It also names its working directory and runtime workspace roots, the session's directory alone, gives each of the thread's environments that directory, and names its model, effort and collaboration mode, so nothing another client set for later turns widens what it may write or changes its mode: with a mode chosen, `on-request`, the reviewer (`user`, or Codex's automatic review for `auto`), and a read-only sandbox if the thread has one, else workspace-write of the session's directory alone, with no extra writable place (`auto` always runs workspace-write). In `auto`, the automatic review allows what needs more than the sandbox, and devices aren't asked. Where the user's configuration starts conversations with a permission profile of their own, the turn names that profile in place of a sandbox, so what it denies stays denied; it is checked as a thread's own sandbox is, and a thread another client gave another such profile is refused. With no mode chosen the turn names the thread's own policy and sandbox, as Codex reported them when the daemon opened the thread, with the reviewer `user`, and the daemon refuses the turn unless the policy asks for approval (`untrusted`, `on-request`) and the sandbox is read-only, or workspace-write whose extra writable places are all inside the session's directory (`/`, the home directory or anything outside it fails; anything else, or nothing reported, fails closed). `/compact` is checked the same way, its settings set on the thread before it runs, and the thread read again right before: it runs only when each setting, as Codex last reported it, is as set, and the read finds the same model and effort, the session's directory (its identity checked, not only its path), and the environments set, each with that directory as its working directory and only workspace root; anything changed or not reported drops it. With `allow_unsafe_modes` set, the check of the policy and sandbox before a turn is off, so such a launch runs with whatever the configuration says (full access, or the approval policy `never`, included); `/compact`'s settings are still set and verified as above, with the thread's own policy and sandbox as the ones set. A session that arrives in an unsafe mode anyway is refused at binding.
- **Turns started at the Mac on a shared Codex thread** are the Mac user's, under the settings their terminal gave them, as any turn there is. The daemon mirrors them and relays their approvals, which a device may answer first, as it may for a terminal session ([ADR-0016](../adr/0016-approvals-wait-until-the-user-is-at-the-mac.md)); it doesn't check or change their settings, and what a device can't be shown in full, or doesn't answer, stays the terminal's. The daemon reads the thread right before each instruction and doesn't send one into a turn that runs. What is left is the moment between that read and Codex taking the `turn/start`: a turn the terminal starts in it takes the instruction as more input for itself, under that turn's settings, and Codex answers the `turn/start` with that turn's id. Such a turn is the device's only when its first user message names the instruction, and the Mac's when it names another client or none; that message settles it whatever the turn was taken to be before, a turn stored across a restart included. One whose first message the daemon never saw is unsure, and in an unsure turn, or any not settled yet, the daemon answers nothing for the Mac (it declines nothing, and leaves questions and what it can't show to the terminal, telling devices) and sends no device's stop of it. A turn shown as the device's that its first message makes the Mac's shows again under a generation of its own, so a stop or a decision meant for the device's instruction never reaches it. A device's instruction can so run with the Mac's settings only when someone at the Mac starts a turn in that moment. The Mac user can also change a running turn's reviewer or environments (`turn/settings/update`), as they can for any turn at their terminal.
- **The directory of a Claude Code conversation** is the one its launch keeps, by inode with its canonical path (APFS never gives an inode out twice, and the number of a device may change with a restart of the Mac): the one `launch.start` read, then the one its turns run in (a worktree Claude Code made). It is compared right before each start of a process, and of a fork for a side question or `/context`: a link or another directory at its path starts nothing. A launch that keeps none takes the directory it next starts in. What remains is a directory replaced between that check and the start.
- **The directory of a driven Codex thread** is the one the launch keeps from when it bound: its inode, with its canonical path, stored with the launch. A worktree is made only of the directory `launch.start` read, checked right before `git worktree add`, and must be of that directory's repository. Each open of the thread (after it was let go of when idle, a connection made again in place, a restart of the daemon) compares the directory at that path with what is stored, never with a fresh look, right before the thread is opened and again on Codex's answer, and so does the last step before each `turn/start` and `thread/compact/start` (after every round trip that precedes it): the same path with no link on the way, and the same directory. A project moved and a link or another directory left at its path refuses the instruction ("the conversation's directory isn't the one it ran in any more"), so the path each turn names as its directory and only workspace root is the one that was checked. What remains is a directory replaced between that last check and Codex's start of the turn.
- **Device decisions on a shared Codex thread.** A device's allow goes to Codex only after a final check (rc on from the same `rc on`, the same turn, not stopping), and once it is recorded; a stop or rc off between the tap and the answer withholds it. A request is offered to devices only when all of it can be shown (its command, or the change its item showed, made exactly from the item's files and hunks, with no additional permissions, network context or extra writable root) and it can be answered with allow or deny; in a turn of the daemon's any other is declined. Several clients answer one request and the first answer counts, and Codex doesn't say whose did: the daemon records a device's decision as what counted only when the item's end agrees with it, as decided at the PC when it shows the other answer, and as expired otherwise. The end tells which answer counted, not whose it was: when the Mac gave the same answer first, the device's is recorded as the one that counted. Questions in a turn of the daemon's are declined with an error, never answered empty, and those of the Mac's turns are left to the terminal.
- **Slash commands.** A command a device names becomes text for the model, in an instruction, or for Claude Code's `/compact` an instruction the daemon's process runs as typed ([02-agent-adapters](02-agent-adapters.md#slash-commands)). Its name is 1 to 128 letters, digits and `-_.:`, never starting with `-`, and its arguments at most 2,000 characters without control characters; the prompt is one argument, never through a shell. The daemon reads a session's commands with `claude -p` only in that session's own directory, since `-p` skips Claude Code's workspace trust dialog, and with hooks off and no MCP server started. To tell which custom commands the model may invoke, it reads a command's file only if it is a regular file under the project's, configuration or plugin directory, reached one part at a time without following a link (so no link on the way, nor one swapped in, leads out), opened without blocking, and its front matter with a YAML parser that expands no alias. Before a command runs in it, the session's directory is checked by identity (its device and inode, its path resolving to itself), and a mismatch is refused. A directory replaced within one step, between its check and the command started there, isn't detected; nor is one replaced at the same path during a list read, or before a command file's root directory is opened. What `/context` and `/usage` say is masked like any event.
- **Side questions and built-ins that read the session's directory.** Side questions (`side.ask`, `/btw`), `/diff` and Codex's `/review` run in the session's own directory with the user's own configuration, as the agent or Git in the user's terminal there would: a paired device can already have the agent run anything there, so what that configuration loads and runs isn't kept out. What is kept out is cheap and real. A side question to Claude Code has no tool. To Codex it is a turn on an ephemeral fork of the thread that may run commands in a read-only sandbox without network, and nothing else: its MCP servers, connectors, web search, subagents and hooks are off, a rule of the user's doesn't let a command out of the sandbox, and a fork of which Codex doesn't confirm each of these isn't asked. It may read any file the user can, but for what the user's own permission profile denies. Neither raises an approval, and answers are masked, the parts shown as they are written too ([Side chats](02-agent-adapters.md#side-chats)). Where no process answers, Claude Code runs on a fork of the session that is never written, with no tool for the model (`--tools=`), hooks off and no MCP server; Claude Code still loads the directory's settings and context (its project settings, a credential helper they name, `CLAUDE.md`, memory), as a session there does. Its question goes after a fixed first line, so it never reads as a command or an option. `/diff` runs `git` with no pager, no external diff, no text conversion, no file system monitor, no optional locks (the index isn't rewritten) and no `GIT_` variable of the daemon's own, in a process group killed when it is given up. The repository's own configuration and attributes otherwise apply: a clean or process filter they name runs, and a partial clone may fetch the objects it lacks. Its working tree must be the session's directory or one above it, told by identity, so a `core.worktree` pointing elsewhere isn't read. Untracked files are read under it without following a link (the root included), regular files only, and only the start of each; the diff is bounded in bytes and time. Codex's `/review` runs on an app-server of the daemon's own with hooks off, on a thread that is never written, read-only and asking nothing (`sandbox: read-only`, or the user's own permission profile made to write nowhere, `approvalPolicy: never`), and the daemon refuses any request the app-server makes of it. That sandbox is the review turn's: the app-server loads the user's Codex configuration, and the MCP servers it enables start as the user, outside it. Codex's `/compact` runs on Codex's local app-server, which already holds the session's thread, and names the thread only in the form of a UUID. Each checks the session's directory first, and `/diff` checks its identity after too. What they say is masked like any event.

## Masking

Masking keeps common secret shapes off the phone. Events are masked before they are stored in the event log, and so is what a background task wrote, before it is kept or sent ([02-agent-adapters](02-agent-adapters.md#background-tasks-on-a-device)). Some command results aren't masked: launch candidate paths and vocabulary terms are the user's own names and go as they are, over a channel only ([05-protocol](05-protocol.md#launching), [05-protocol](05-protocol.md#vocabulary)). Titles are masked wherever a device gets them: a title may be made of a prompt (Claude Code's own, a launch's first instruction, Codex's first prompt). The titles of past conversations (`launch.history`) and a session's stored `title` are masked as they were read, before they are trimmed, cut to their length or their first line is taken, so neither a cut, a trim nor a line break can leave part of a secret that no longer matches; the title a resume gives Claude Code (`--name`) is taken the same way, and a launch's title is made of its masked first instruction; a session's summary is an event, and is masked again. Matches are replaced with `[REDACTED]`:

| Pattern | Matches |
| --- | --- |
| `-----BEGIN … PRIVATE KEY-----` to `-----END … PRIVATE KEY-----` | PEM private key blocks |
| `xox[abprs]-…` | Slack tokens |
| `ghp_…`, `gho_…`, `ghu_…`, `ghs_…`, `ghr_…`, `github_pat_…` | GitHub tokens |
| `sk-…` | API keys of that shape |
| `AKIA[0-9A-Z]{16}` | AWS access key ids |
| `Authorization: Bearer …` (any case) | The token; the `Authorization: Bearer ` prefix is kept |
| `[redact] extra_patterns` in the config | Regular expressions of the user's own |

The exact expressions, with their minimum lengths, are in `daemon/crates/denrei-daemon/src/redact.rs`. Ids and protocol values in a message (such as session and launch ids) are left alone, so a custom pattern can't break them; a tool's input and other content are masked whatever their keys. An approval whose change masking alters (a patch or edit with a line holding masked text) is still offered: the device shows the change as not all shown (`diff_partial`) and warns before Allow, the same for every agent and every approval path, Codex's driven threads included.

Masking limits what the phone shows, but it misses secrets the patterns don't match; the channel is encrypted either way. Images (attachments, the agent's images and their previews) can't be masked and are sent as they are, as are videos, and so are the files that a reply names, when a device opens them ([05-protocol](05-protocol.md#files-a-reply-names)); so are the routing fields of attachment objects.

## Updates of Denrei for Mac

The official Denrei for Mac updates itself with Sparkle ([ADR-0013](../adr/0013-mac-distribution.md)). It fetches the appcast from the website (`https://denrei.hsbrysk.dev/appcast.xml`, GitHub Pages) and the update, a zip of the app, from GitHub Releases. Neither is trusted for what the app installs. Sparkle extracts the zip into a folder of its own and checks the app in it, and installs it only in one of two cases:

- **Signed with the update key.** The zip's EdDSA signature, which the appcast item gives, verifies with the running app's update key (`SUPublicEDKey`, in its `Info.plist`, under its Developer ID signature). The new app's code signature must then be valid too.
- **Signed by the same team.** The new app meets the running app's designated requirement: signed with Developer ID by the same team, with the same bundle ID. This is how an update brings a new update key, when the old one is lost or leaked ([08-setup-and-operations](08-setup-and-operations.md#the-update-signing-key)). In this case the zip must also verify with the new app's key.

Sparkle itself lets an update that passes the first check change the team too. `publish.sh` is stricter: the zip must verify with the new app's own key, and the previous release's apps must accept it by one of the two checks, so a release changes the key or the team, never both.

Other rules:

- **Settings left off.** Two settings would close the second case: checking the signature before extraction (`SUVerifyUpdateBeforeExtraction`), and requiring a signed appcast (`SURequireSignedFeed`). For a zip, either would leave no way to change the key, so losing it would strand every installed app. `release.sh` checks that both stay off.
- **No installer packages** (`SUAllowsPackageUpdates` off), and **no lower build numbers**: Sparkle refuses an update that would lower the app's.
- **The appcast isn't signed.** Whoever can change it can offer an old release or none, and change the text the update window shows (the version and the release notes), but can't make the app install a zip that fails both checks.
- **Transport.** The appcast URL must be `https`, which `release.sh` checks, and GitHub Releases serves the zips over `https`. What the app installs rests on the checks above, not on the transport.
- **Gatekeeper.** A first install, from Homebrew or the zip, is checked by Gatekeeper: the app is notarized, with its ticket stapled, and signed with Developer ID. Sparkle takes an update out of quarantine, so Gatekeeper doesn't check it again; the checks above are what an update must pass. `publish.sh` publishes only a zip that passes `release.sh`'s checks and Gatekeeper's, whose signature verifies with the app's own key, and that the previous release's apps accept.
- **What the app sends.** The update check is a plain `GET` with Sparkle's `User-Agent` (`denrei/<version> Sparkle/<version>`), `Accept`, `Accept-Encoding` and the user's preferred languages (`Accept-Language`). The app turns the system profile off before its first check, whatever its preferences say.

What each party can do:

| Who controls | Can | Can't |
| --- | --- | --- |
| The website or its DNS | Withhold updates (serve an old appcast, or none), change the update window's text, and see who checks (T13) | Make the app install anything: the zips must pass the checks |
| The GitHub account or repository | Withhold or delete releases, replace a zip, change the website through its workflow | The same: a replaced zip fails the checks |
| The update signing key, or the team's Developer ID identity, with the website or the GitHub account | Make every installed app offer code of its choice at its next check, and install it when the user accepts or the app installs updates by itself | — |
| The update signing key, or the Developer ID identity, alone | Sign code (the identity: apps that a first install accepts) | Reach installed apps, which fetch only the appcast on the website and the zips it names |

- **The key.** It is kept in the login keychain of the Mac that publishes releases, with one exported copy off that Mac, never in the repository or in a build ([08-setup-and-operations](08-setup-and-operations.md#the-update-signing-key)). A lost or leaked key is replaced by a release signed with the same Developer ID team that carries a new key; a leaked key stays usable against apps that haven't installed that release yet.
- **The team.** The Developer ID identity is the second key: an update that changes both the team and the key reaches no installed app, so a release changes at most one of them, and `publish.sh` refuses one that the previous release's apps would refuse.
- **Builds without it.** A build without `SUFeedURL` and `SUPublicEDKey`, such as one built from source with the defaults, starts no updater and checks nothing.

## Fuzzing

The Rust code that parses input from outside the daemon has property tests, which run under `cargo test` on the stable toolchain ([proptest](https://docs.rs/proptest), with no failure files written). Each test runs a bounded number of generated cases, so it fits in the normal test run. Inputs are arbitrary, and also valid ones with one part changed, so that they get past the first checks. Every test checks that no generated input makes the code panic; what a test checks besides is given below.

- **Wire formats** (`crates/denrei-proto/tests/fuzz.rs`):
  - frame headers: a length is taken exactly when it is within the limit; frames read back as written;
  - data channel messages: a frame split into messages comes back whole, and arbitrary or changed messages are handled;
  - ids and keys, also a real id or key changed in one place: a key that still parses is an uncompressed point;
  - `ice`, from arbitrary text and from a valid one with a field replaced: one that is taken reads back the same from its own encoding; candidates from arbitrary text;
  - signed grants with a field of the body replaced: refused;
  - relay request bodies, relay messages, grants, signaling and the application messages, from arbitrary JSON;
  - a channel record, a handshake or resumption message (`m2`, `m3`, `r2`, `r3`) or a sealed message changed in any byte is refused, and so is a record cut short; after a refused record, the real one still opens.
- **Agent events** (`crates/denrei-daemon/src/engine/tests/fuzz.rs`):
  - sequences of events of sessions the daemon runs with both agents, in the shapes their drivers give them with keys removed, replaced or added, and arbitrary JSON;
  - the transcript and rollout readers, on records of the shapes they read with arbitrary values, and arbitrary lines, from offsets at and inside line boundaries;
  - the control socket's request parser, with each kind of request and arbitrary fields.
- **`denrei hook`** (`crates/denrei/src/hook.rs`): any arguments and any input, bytes that aren't text included. There is no output unless the prompt is Denrei's own command.

A longer run, from `daemon/`, sets the number of cases:

```
PROPTEST_CASES=100000 cargo test -p denrei-proto --test fuzz
PROPTEST_CASES=5000 cargo test -p denrei-daemon fuzz
PROPTEST_CASES=20000 cargo test -p denrei fuzz
```

The parsers of network bytes in `denrei-proto` and `denrei-rtc` also have bounded [Kani proofs](../model/kani.md), which cover every input up to a stated size. The STUN and port mapping (PCP, NAT-PMP) answers in `denrei-rtc` are covered by those proofs and by unit tests, not by property tests. Coverage-guided fuzzing (`cargo fuzz`) needs a nightly toolchain, so it isn't part of the repository. The property tests above name the entry points such a harness would call.

## Threats and mitigations

| # | Threat | Mitigation | Residual risk |
| --- | --- | --- | --- |
| T1 | Someone on the network path reads or changes traffic | End-to-end channel on every path. The host key is pinned at pairing, and device keys are checked against the daemon's own list | Metadata (T13) |
| T2 | A stranger sends commands | Only paired, non-revoked device keys can open device channels or send commands, and a sealed message must name the device's current enrollment; a pairing channel or `pair.offer` needs the open ticket. The local listener serves only peers on the Mac's own networks, and accepts only handshakes before authentication. In a signed build only the Mac app can pair a device, and no release build lets a local process stand in for one ([Control socket](#control-socket)) | A build that isn't signed with a team identifier lets any process of the user pair a device, and in any build a process of the user can write a device into the database (T6) |
| T3 | The QR code leaks during pairing, or a pairing link leads the phone to someone else's Mac | 5-minute single-use ticket. Confirmation on the Mac with the device name and fingerprint. On the phone, a link opened from outside the app asks before anything is sent; the Mac is stored only after **Words match**, and a name that reads as a paired Mac's gets a warning ([Pairing](#pairing)) | The user confirms without comparing the words |
| T4 | A lost or stolen phone | Optional app lock (Face ID, Touch ID or the passcode), which also covers the app in the app switcher. Revocation from the Mac app or `denrei devices revoke` | Until revoked, an unlocked phone can control the Mac |
| T5 | A replayed command or signaling message | `command_id` de-duplication and a 10-minute `sent_at` window for commands; ids and `expires` for signaling, both kept across restarts; request ids and a 60 s window at the relay. Record sequence numbers on channels | — |
| T6 | Another local user, or another program of the same user, uses the control socket | Socket `0600` in the `0700` data directory. The peer uid is checked on every connection. A signed daemon takes pairing and the Mac app's requests only from the app itself, checked by its code signature through the connection's audit token; the development client exists only in development builds ([Control socket](#control-socket)) | Any process of the user, the agents' own commands included, can read the daemon's state, end sessions, revoke or rename devices, and take a launched Claude Code conversation away from its device (`resume.release`: its queue dropped, its turn interrupted). It can also write the daemon's database and config file: a device written into the database is paired without any check. In a build that isn't signed with a team identifier it can also open a pairing ticket and confirm it, which adds a device |
| T7 | Prompt injection drives the agent | The agent's own permissions and sandbox. Approvals show the full command and diff. Unsafe modes are refused unless the config allows them. In a signed build the agent's commands can't pair a device or answer approvals through the control socket (T6) | Actions allowed by `auto` or `acceptEdits` run without asking. Commands the agent runs as the user have what T6 leaves to any process of the user |
| T8 | An approval looks different from what will run | The full tool input is shown, never a summary of it. One whose input is too large to show gets no approval on the device: it is denied, or left to the terminal in a Codex turn begun there. Characters that don't show, or that change the order of others, are shown by their codes, with a warning ([07-ios-app](07-ios-app.md#characters-that-dont-show)). A decision is bound to the digest of what was shown | The agent-written Bash `description` in progress lines may be misleading; it is never used for approvals. Letters that look like others aren't pointed out |
| T9 | Secrets in output reach the phone | Masking ([Masking](#masking)). The agents' output reaches the phone only over channels, never through a server | Masking can miss things |
| T10 | Launches from a compromised phone | Only directories from the agent history, and only conversations of the agent's history that ran there, to resume; a concurrency limit (`max_launched`); unsafe modes refused; settings only from fixed lists (or a model name of a narrow set of characters, and a Codex effort level of its catalog, of lowercase letters, digits, `-` and `_`), each passed as its own argument | Same power as T4. A permission mode such as `auto` or `acceptEdits` chosen from the phone lets that session's tools run without asking within its scope |
| T11 | Host keys stolen from disk | A signed build keeps them in the login keychain, readable without a prompt only by the signed `denrei`. Other builds keep `0600` files in the `0700` data directory, which the daemon asks Time Machine to leave out of backups ([Host key storage](#host-key-storage)) | In a build that isn't signed with a team identifier, any process of the user, the agents' own commands included (and a sandboxed command that may read the user's files), can read the files. In a signed build, a program the user allows at the keychain prompt can read them, and the login keychain goes into backups (T21). A thief with the keys can impersonate the host to devices, and read sealed messages sent to it, recorded before or after, until the host gets new keys and every device pairs again |
| T12 | Flooding the local listener or the gateway | Local: only peers on the Mac's own networks, at most 16 unauthenticated connections, a 5 s handshake deadline, frames of at most 512 KiB ([04-transport](04-transport.md#limits)). Gateway: 600 requests and host connections a minute per client address before any signature is checked, then a grant and a signed request; per sender, 30 requests a minute and 4 waiting; per host, 16 waiting ([04-transport](04-transport.md#requests)) | Availability only. Traffic spread over many addresses still costs signature checks, and a holder of a grant can keep its host's places busy within its own limits |
| T13 | Metadata exposure | No channel content passes through any server, and sealed messages are opaque to the gateway. Discovery tags change daily and only paired devices can recognize them (the host name and IP address of the Mac are still visible on the local network). The gateway's counters are named by an HMAC of the client address, and its production deployment keeps no request logs | See [T13 in detail](#t13-in-detail) |
| T14 | A stolen grant, or requests to a known host key | A grant names one sender key, and the gateway forwards only requests signed by it, to the host that signed the grant. The daemon takes only messages sealed and signed by the paired device in its current enrollment, and of a revoked one only its unpairing. Anyone can open a relay connection for a host key, but only the key's holder can prove it ([04-transport](04-transport.md#relay)) | The gateway honors a revoked device's grant until it expires (up to 90 days after the device last connected): its requests reach the daemon, which takes only its unpairing and answers anything else with `unpaired`, and count against that sender's limits. Whoever holds a device's grant and its signing key is that device (T4). Whoever holds the host key can take over the host's relay connection (T11) |
| T15 | A network that blocks direct connections is used to deny service | Personal Hotspot puts the phone and the Mac on one network, with no server involved | No remote access from such networks |
| T16 | Signaled candidates make one side send UDP to a third party, or to the other side's own network (reflection) | See [T16 in detail](#t16-in-detail) | A paired peer, or the holder of a pairing QR code, can still make the other side send up to the budget of STUN datagrams to a public address it names. Nothing a peer signals makes either side send to a private address unless an authenticated check came from that address (the daemon's port-mapping requests go to its own default gateway). A check's source address isn't proven: such a peer knows the attempt's ICE password, and where the networks between pass a forged source address, it can make the other side send STUN, within the budget, to a host on that side's own network |
| T17 | A same-user process uses device launches: it poses as a launched session, or swaps a candidate directory | Launch commands only from paired devices (local clients only in builds with the `dev-client` feature and with `dev_local_clients`, for development). No launch binds to a session that shows up by itself: a Claude Code launch binds at once, to the process the daemon starts under an id it chose, and a Codex launch to the thread Codex's app-server answers its `thread/start` with. | The resident Codex app-server takes any client of the user's: a same-user process can start turns on a launched thread or answer its approvals first, as a terminal can; a directory replaced by a symlink after the daemon's last check is where the agent starts (same user) |
| T18 | A Claude Code process left from before a killed daemon's restart is replaced by another while the daemon ends it | Only the process with the stored pid and start time is signalled, and only that process, never a group; it is looked up again right before each signal ([03-session-lifecycle](03-session-lifecycle.md#daemon-restart)) | What it started that outlived it is left running; the conversation counts as free once no process has that pid and start time |
| T19 | An agent session reads images sent to another session, or Denrei's attachment files are swapped | In a Claude Code session, `Read` of an attachment is allowed only for its own session, by file identity (device and inode, whatever the path's spelling), and only while the file at its stored name still has that identity, its size and a single link; reads of other files in the attachments directory are denied for every session (the daemon's `PreToolUse` callback in each process it runs). Files are `0600` in a `0700` directory, created only by the daemon. Stills of a video are attachments like it. Uploads are bound to the device that sent them, and sessions to the attachments they used | A Codex session can open an image attached to another session: Codex gives its clients no way to refuse a tool call, so its `view_image` isn't checked, nor are its shell commands. A Claude Code conversation opened in a terminal at the Mac isn't checked either: the callback is only in the processes the daemon runs, and there Claude Code's own permission rules decide. In those processes too, other tools (Bash `cat`, MCP tools) aren't checked. A same-user process can read the files, and so can any agent session at the Mac. A same-user process could also replace a file between Denrei's check and the agent's read; the directory is the user's own (`0700`) |
| T20 | The gateway drops, delays, replays or forges relayed messages, or stands in for a host's connection | Sealed messages are signed inside by the sender's identity key and opened with pinned keys, so a reply opens only if the Mac sealed it. Replays are refused by message ids, `command_id` and time windows (T5). A relay connection proves the host key over a fresh challenge bound to the gateway's origin | The gateway can deny the internet path and unpairing through the relay: drop or delay offers and replies, or answer that the Mac is offline. It learns what [T13](#t13-in-detail) lists |
| T21 | Host or device state is restored from a backup or copied to another machine | The daemon asks Time Machine to leave its data directory out of backups (it logs a warning if it can't). On devices, keys and host locators are `ThisDeviceOnly` Keychain items (the signing key can't leave the Secure Enclave, where there is one), and shared files are excluded from backups | A manual copy of the data directory (with the key files of a build that keeps them there) gives two Macs the same host identity, and brings back old discovery keys; such a Mac pairs its devices again ([08-setup-and-operations](08-setup-and-operations.md#backups)). A signed build's host keys are in the login keychain, which Time Machine and Migration Assistant carry: a Mac restored or migrated that way, with the same data directory path, has the host identity but none of its devices, and one migrated while the old Mac still runs shares its identity |
| T22 | A tampered update of Denrei for Mac: a changed appcast or zip on the website or GitHub, or a network attacker | An update installs only if its zip is signed with the update key, or the app in it is signed by the same Developer ID team with the same bundle ID; `https`; no installer packages; no lower build numbers ([Updates of Denrei for Mac](#updates-of-denrei-for-mac)) | The website, GitHub or the network can withhold updates, keep an app on an old release, or change the update window's text. Whoever holds the update signing key or the team's Developer ID identity and also controls the website or the GitHub account can make the apps offer and install any code |
| T23 | A hub relays a channel to a Mac on its network ([04-transport](04-transport.md#through-a-hub)) | The handshake and records run end to end between the device and the target, the device pinning the target's host key; the hub takes offers only from its paired devices, only while its owner has turned the role on, and forwards only to addresses inside its own interfaces' prefixes, over a connection bound to that interface | The hub sees when the channel runs, its frame sizes and timing, the handshake's clear fields and the target's address, and can drop or delay frames; a paired device can have it try any TCP port on its network; the target's traffic leaves its network through the hub, past that network's controls |
| T24 | A process that isn't the terminal's Claude Code is ended for a device (its record outlived it, and its pid went to another) | The process is signalled only while it is the user's, started in the second the record says, runs Claude Code in a terminal, and is the one the device was shown; it is looked up again right before the one signal, which goes to it alone. In doubt nothing is signalled ([02-agent-adapters](02-agent-adapters.md#closing-a-terminal-for-a-device)) | The time between the last look and the signal: macOS has no handle that names one process for good |
| T25 | A page on the Mac that a reply names holds hostile code (an agent copied it from somewhere), and a device opens it; or a device asks for files of its own choosing | A device can read only the files that a reply in the log names, of a few types, and what a page needs from its own directory, of fixed types, links followed and nothing hidden ([05-protocol](05-protocol.md#files-a-reply-names)). The page runs in the system's web view, in a process of its own: it can't reach the app, its keys, the channel or other files of the device, has no camera, microphone or location, and leaves nothing behind when it closes. It can't go to another page: a link the user taps opens in the browser | The page can load from the web and send there what it holds: its own content, and the images, styles and scripts beside it whose names it knows (a frame of another site in it can ask for those too). It is what opening it in a browser at the Mac allows, or less. The web's servers see the device's address |
| T26 | Another app on the phone draws over an approval, so that the user's tap allows it | iOS lets no app draw over another. On Android, other apps' windows are hidden while an approval is shown, or, before Android 12, touches on it that come through one are ignored ([10-android-app](10-android-app.md)). Approvals can ask for the biometric too | An accessibility service the user turned on can read the screen and tap. Before Android 12, a window over another part of the screen can still mislead |

### T13 in detail

What each observer learns. No channel content passes through any server:

| Observer | Learns |
| --- | --- |
| Gateway | When each host is connected to the relay and from which address; the host and sender keys in grants (linking a host to its devices); the time, size and source address of each request, and the sender's device id before its sealed message; the size of each reply. Production keeps none of it in logs; its counters are named by an HMAC of the client address under `LIMIT_KEY`, and live only in memory |
| STUN server | The source address of every path it is asked from, and when. For example, a probe on the physical interface of a Mac with a split-tunnel VPN shows the ISP's address |
| A paired peer | The candidates signaled to it: server-reflexive addresses and global host addresses, including those of interfaces ICE doesn't select. Server-reflexive candidates are sent without their related (local) address, and private host addresses are never signaled, so LAN addresses stay private. Per-attempt certificates don't link attempts |
| The local network | That some `_denrei._tcp` service is there, and the Mac's host name and IP address. On the local TCP path, `m1` carries the `device_id` in the clear, and `r1` the `device_id` and the `channel_id`, and the `device_id` stays the same: someone who sees that traffic can tell that the same device connects, on other days and networks too. On WebRTC they are inside DTLS |

### T16 in detail

`denrei-rtc` enforces these rules ([04-transport](04-transport.md#ice)):

- **Signaled classes.** Only server-reflexive and global host candidates are signaled and accepted. Private, unique local, loopback, link-local, shared (100.64/10), multicast and every other address in IANA's special-purpose registries are dropped on receipt.
- **Datagram layer.** `denrei-rtc` enforces the rest at the datagram layer, below str0m, on every datagram str0m emits. A datagram to an address outside the signaled classes is sent only to an address that has sent the attempt an authenticated Binding request (peer-reflexive). The request authenticates the peer, not its source address: a peer that forges a private source address can make the other side send STUN there, within the budget below.
- **Tuples.** An attempt uses at most 16 distinct (socket, remote address) tuples, or it closes.
- **Budget.** A rolling budget of 1,280 datagrams in any 60 s toward any one address, across all attempts, covers every STUN datagram, requests and responses alike, and every datagram before the channel opens; datagrams beyond it are dropped. DTLS and data go only to a pair that answered authenticated checks, so after the channel opens DTLS records are outside the budget.
- **Responses.** Binding responses must come from the address the request went to, on the same socket.
- **DTLS sources.** Received DTLS reaches str0m only from a (socket, address) tuple that completed an authenticated check, so an unrelated host can't end a pending handshake with a plaintext alert.
- **Randomness.** ICE passwords and STUN transaction ids come from the operating system's random source, and every check and response carries `MESSAGE-INTEGRITY` keyed by the password, so a guessed transaction id can't produce a response that is accepted.

## Audit log

Planned: the daemon doesn't write it yet. Until it does, the operational log (`daemon.jsonl`, [08-setup-and-operations](08-setup-and-operations.md#logs)) records some of these events, without content.

The daemon is to write `~/Library/Logs/denrei/audit.jsonl` and rotate it after 30 days. It records:

- pairing and revocation;
- rc on and rc off;
- commands from devices (instructions shortened to 200 characters);
- approvals and their decisions (who, how, the tool and a summary);
- launches;
- rejected commands, with the reason.
