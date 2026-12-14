# 06. Security

Related ADRs: [0005](../adr/0005-p256-identities-and-e2e.md), [0008](../adr/0008-minimal-live-activity-content.md)

rca turns taps on a phone into code running on a Mac. Its security rests on three things: only paired devices can send commands, nobody between the devices and the Mac can read or change the traffic, and the agents' own permission systems stay in force.

## Assets

| Asset | Examples |
| --- | --- |
| Code execution on the host | Commands run by the agents as the user, file changes |
| Secrets on the host | SSH keys, tokens, agent login data, source code |
| Conversation content | Prompts, replies, diffs, command output, images |
| Keys | Host keys, device keys, APNs key (in the relay) |

## Trust boundaries

```
[iPhone: rca app, Secure Enclave] ⇄ [Cloudflare: relay] ⇄ [Mac: daemon] ⇄ [agents running as the user]
        trusted                     untrusted for content     trusted         constrained by their own settings
                                    trusted for availability
[Apple APNs]: untrusted for content (payloads are sealed, except Live Activities)
```

The relay's operator (the owner's Cloudflare account) can see metadata: host and device ids, connection times, frame sizes, APNs tokens and Live Activity content. It can't read or change channel content or sealed payloads.

## Keys

| Key | Algorithm | Where | Use |
| --- | --- | --- | --- |
| Host signing key | P-256 ECDSA | `~/Library/Application Support/rca/keys/host_sign.pem` (`0600`; macOS Keychain as an option) | Handshakes, device list, relay auth |
| Host box key | P-256 ECDH | Same directory | Receiving sealed messages from devices |
| Device signing key | P-256 ECDSA | **Secure Enclave**, `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`, shared with the app's extensions through a keychain access group | Handshakes, relay auth, signed requests, sealed messages |
| Device box key | P-256 ECDH | Keychain (same access class and group) | Decrypting pushes in the Notification Service Extension |
| Channel keys | AES-256-GCM | Memory only | Records |

- `host_id` and `device_id` are the first 16 bytes of SHA-256 over the compressed public signing key, written in lowercase base32. They identify themselves: anyone can check that an id belongs to a key.
- P-256 is used everywhere so the device signing key can live in the Secure Enclave ([ADR-0005](../adr/0005-p256-identities-and-e2e.md)).
- Signatures are 64 bytes, `r || s`. Verifiers accept either form of `s`: the Secure Enclave doesn't produce low-S signatures, so requiring them would reject devices.

## Pairing

1. On the Mac, `rca pair` asks the daemon for a ticket. The daemon creates a 32-byte secret `T` and registers `SHA-256(T)` with the relay for 5 minutes (one open ticket per host). It prints a QR code containing:

   ```
   rca://pair?v=1&relay=<relay URL>&host=<host_id>&hk=<host signing public key>&t=<T>
   ```

   A copyable link with the same content is printed below the QR code, for pairing an iPad that can't scan a screen.
2. The app scans the QR code and checks that `host` matches `hk`. It connects to `/pair` with `SHA-256(T)` and runs the pairing handshake (below). The host key from the QR code is pinned, so the relay can't intercept.
3. Inside the new channel, the device sends its name, model, signing and box public keys, and a proof of possession: `Sign(device_sign, "rca-pair/1" || TH3)`. The host checks that the signing key's id is the `device_id` the handshake used.
4. The Mac's terminal shows the device name and a 6-word fingerprint of the handshake transcript. The app shows the same words. The user compares them and presses `y`. Only then is the device added and the signed device list uploaded to the relay. The ticket is consumed either way. A newer `rca pair` replaces the open ticket, and a pairing still running on the replaced one can't add its device.
5. The app stores the host (id, pinned key, relay URL, name) and registers its APNs token with the relay.

Someone who sees the QR code and pairs first doesn't succeed without the `y`, because the Mac shows *their* device name and fingerprint.

## Channel handshake

Version `rca-hs/1`, run over any transport ([04-transport](04-transport.md)). It is a SIGMA-style signed ephemeral Diffie–Hellman.

```
D → H  m1: version, mode, device_id, eD (ephemeral P-256), nD (32 bytes)
H → D  m2: eH, nH, sigH = Sign(host_sign, TH2)
           TH2 = SHA-256("rca-hs/1" || mode || host_id || device_id || eD || nD || eH || nH)
D → H  m3: sigD = Sign(device_sign, TH3)          TH3 = SHA-256(TH2 || sigH)
           (pairing: macD = HMAC-SHA-256(T, TH3) instead of sigD)

PRK      = HKDF-Extract(salt = TH3, ikm = ECDH(eD, eH))
k_d2h    = HKDF-Expand(PRK, "rca/1 d2h", 32)
k_h2d    = HKDF-Expand(PRK, "rca/1 h2d", 32)
channel  = HKDF-Expand(PRK, "rca/1 channel id", 16)
resume   = HKDF-Expand(PRK, "rca/1 resume", 32)
```

Wire format (each message starts with a type byte, so handshake messages and records share one stream; keys are 65-byte uncompressed SEC1, signatures 64-byte raw `r || s`):

```
m1     01 | version (1) | mode (0 device, 1 pairing) | device_id (16) | eD (65) | nD (32)
m2     02 | eH (65) | nH (32) | sigH (64)
m3     03 | sigD (64), or macD (32) when pairing
abort  0f | reason (UTF-8), during the handshake only
```

- The device verifies `sigH` with the pinned host key. The host verifies `sigD` with the device's key from its own database, checks that the key's id is the `device_id` of m1, and rejects revoked devices.
- `mode` is in the transcript, so a pairing handshake can't be passed off as a device handshake or the reverse.
- The host sends no application data before `m3` is verified. The first record each side decrypts confirms that the peer derived the same keys.
- A cleartext `abort` is accepted only while the handshake runs. On an established channel, close reasons travel inside records, so a relay can't forge them.
- Ephemeral keys give forward secrecy. Channel keys are never stored.
- **Channel resumption** (moving to another transport, or reconnecting within 10 min while the daemon process is still running): the device sends `channel` and the host answers with a fresh challenge. The device returns `HMAC(resume, "rca/1 resume" || challenge)`. The record state continues ([05-protocol](05-protocol.md#records)). Resumption secrets are kept in memory only.

The handshake, record layer and sealed messages are specified with test vectors ([05-protocol](05-protocol.md#test-vectors)), and get a review before 1.0 ([Q11](../open-questions.md)).

## Sealed messages

These are one-shot messages, for when no channel exists:

| Direction | Use | Construction |
| --- | --- | --- |
| Device → host | Notification actions, Live Activity buttons, share extension | HPKE base mode (RFC 9180), suite DHKEM(P-256, HKDF-SHA256), HKDF-SHA256, AES-256-GCM, to the host box key. `info = "rca-sealed/1" || host_id || device_id`. The plaintext contains the command and a device signature over `info || command` |
| Host → device | Push payloads | Same suite, to the device box key. `info = "rca-push/1" || host_id || device_id`. The plaintext is signed by the host |

The plaintext is `len (u32) || payload || Sign(sender, info || payload)`, and the sealed message is `enc (65) || ciphertext`. The receiver checks the signature with the key of the party named in `info`: the device for commands, the host for pushes. Replays are rejected by `command_id` de-duplication and by a 10-minute window on `sent_at`.

## Relay authorization

- The daemon's WebSocket: a challenge signed with the host signing key, checked against the key stored in `HostRoom`. The first connection stores the key; since `host_id` is derived from it, it can't be replaced.
- Device WebSockets and requests: signed with the device key, which must be in the current device list. The list is signed by the host over `"rca-devices/1" || host_id || list`, where `list` is the exact JSON text uploaded, and versioned: a version not above the stored one is rejected. Versions are integers below 2^53, so JavaScript compares them exactly, and a list naming a device twice is rejected.
- Pairing WebSocket: `SHA-256(T)` must match the open ticket. The relay never sees `T` itself, which keys the pairing MAC. The relay consumes the ticket when it admits a connection. If that connection drops before the daemon takes it up, the daemon announces the ticket again when it reconnects to the relay, so one more connection can try; the daemon pairs at most one connection per ticket, and once it has taken one up, a dropped pairing needs a new `rca pair`. The connection can only reach the daemon, at most one is open at a time, a new or closed ticket ends it, and it is closed after 10 minutes.
- A relay serves only the host ids in its `RCA_HOSTS` setting, so nobody else can use it or store data in it.
- Connections the relay closes (revoked, kicked, replaced, timed out) stop forwarding at once, before the close completes.
- Revoking a device (`rca devices revoke <name>`) uploads a new list, closes the device's connections and deletes its push tokens on the relay.

## Unsafe modes

rca refuses sessions that would run device instructions without any check:

- Claude Code: `permission_mode` is `bypassPermissions`.
- Codex: the approval policy is `never` (it arrives as `bypassPermissions`), or the sandbox is off according to the rollout's latest `turn_context` (`danger-full-access`, a disabled profile, or unrestricted file-system access).

rc on is refused for such sessions, and a session that switches into such a mode while connected is set to rc off. `allowUnsafeModes = true` in the config disables this check; `rca doctor` reports it. Modes such as `acceptEdits` and `auto` are allowed. Within their scope, device instructions run without asking.

## Masking

Everything that leaves the daemon is masked before it is stored in the event log or sealed: events, push payloads and Live Activity content. Matches are replaced with `[REDACTED]`:

- PEM private key blocks
- Token shapes: `xox[abprs]-…`, `ghp_…`, `github_pat_…`, `sk-…`, `AKIA[0-9A-Z]{16}`, `Authorization: Bearer …`
- `redact.extraPatterns` from the config

Masking reduces exposure on the phone. It is not a guarantee; the channel is encrypted either way.

## Threats and mitigations

| # | Threat | Mitigation | Residual risk |
| --- | --- | --- | --- |
| T1 | The relay or Cloudflare reads or changes traffic | End-to-end channel. The host key is pinned at pairing, and the device list is signed by the host | Metadata (T13) |
| T2 | A stranger sends commands | Only paired, non-revoked device keys can open channels or send sealed messages | — |
| T3 | The QR code leaks during pairing | 5-min single-use ticket. Confirmation on the Mac with the device name and fingerprint | The user presses `y` without checking |
| T4 | A lost or stolen phone | Optional app lock (Face ID). Notification actions require the phone to be unlocked. `rca devices revoke` from the Mac | Until revoked, an unlocked phone can control the Mac |
| T5 | A replayed command | `command_id` de-duplication. Record sequence numbers. Time window for sealed messages | — |
| T6 | Another local user, or a process of another user, talks to the control socket | Socket in a `0700` directory. The peer uid is checked | Malware running as the same user (the host is already compromised) |
| T7 | Prompt injection drives the agent | The agent's own permissions and sandbox. Approvals show the full command and diff. Unsafe modes are refused | Actions allowed by `auto` or `acceptEdits` run without asking |
| T8 | An approval looks different from what will run | The full tool input is shown, never a summary of it. Inputs too large to show are not answerable on the device (`displayable: false`) | The agent-written Bash `description` in progress lines may be misleading; it is never used for approvals |
| T9 | Secrets in output reach the phone or the lock screen | Masking. Notifications use the iOS preview settings. Minimal Live Activity content ([ADR-0008](../adr/0008-minimal-live-activity-content.md)) | Masking can miss things |
| T10 | Launches from a compromised phone | Only directories from the agent history; a concurrency limit; unsafe modes refused | Same power as T4 |
| T11 | Host keys stolen from disk | `0600` files in a `0700` directory (Keychain optional). `rca doctor` checks the permissions | A thief with the keys can impersonate the host to devices until they are rotated |
| T12 | Flooding the relay | Auth within 5 s, rate limits per device, Cloudflare protections | Availability only |
| T13 | Metadata exposure | Minimal metadata. No content in the relay. Live Activity detail is set per device | Timing and sizes are visible to the relay and to Apple |

## Audit log

The daemon writes `~/Library/Logs/rca/audit.jsonl` and rotates it after 30 days. It records pairing and revocation; rc on and rc off; commands from devices (instructions shortened to 200 characters); approvals and their decisions (who, how, the tool and a summary); launches; and rejected commands with the reason.
