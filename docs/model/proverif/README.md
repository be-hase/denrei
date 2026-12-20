# ProVerif models of the cryptographic protocol

[ProVerif](https://bblanche.gitlabpages.inria.fr/proverif/) models of the security-critical parts of `denrei/1`, as specified in [06-security](../../spec/06-security.md) and [05-protocol](../../spec/05-protocol.md): the channel handshake in both modes, pairing, the record layer's keys, channel resumption, sealed messages, and what a revocation must stop. Each property is checked for any number of hosts, devices, sessions and messages, except in revocation.pv, which is one host and three devices around a single revocation. The session lifecycle and the bookkeeping of the record layer have their own models in [the parent directory](../README.md).

| File | Models | Queries |
| --- | --- | --- |
| [denrei.pvl](denrei.pvl) | The library: primitives, labels, and the host's and device's processes, shared by all models | — |
| [handshake.pv](handshake.pv) | `denrei-hs/1` in device and pairing mode, the pair request with its proof of possession, the comparison of the fingerprint words, the `paired` answer, records in both directions | 12 (H1 to H6b, P1 to P3), and 4 `reach:` |
| [fs.pv](fs.pv) | Forward secrecy of the same: every long-term key and ticket leaks after the sessions | 7 (F1 to F5c) |
| [resume.pv](resume.pv) | Channel resumption, `r1` to `r4`, of channels made in either mode | 7 (R1 to R5b), and 2 `reach:` |
| [sealed.pv](sealed.pv) | Sealed messages in both directions, and `pair.offer` | 7 (S1 to S7), and 3 `reach:` |
| [revocation.pv](revocation.pv) | Handshakes, resumptions and sealed commands after a revocation, including work in flight when it happens, with and without a new pairing of the same key | 4 (V1 to V4), and 9 `reach:` |

[check.sh](check.sh) lists each model's queries in the order the file asks them, with the result expected for each, and the 23 weakened variants ([below](#weakened-variants)).

## Running it

ProVerif 2.05: `opam install proverif`, or build the source from its site with OCaml (`./build -nointeract` leaves out the interactive simulator). Then, from this directory:

```sh
./check.sh              # every model, then every weakened variant
./check.sh --models     # the models only
./check.sh --variants   # the weakened variants only
./check.sh handshake    # one model, or one variant by name (several may be given)
proverif -lib denrei.pvl handshake.pv    # one model by hand, with ProVerif's full output
```

`check.sh` compares every result with the expected one and the whole query formula with the one it is listed for.

- **What it catches.** A query that is changed, reordered or replaced is caught. It reads the formulas as ProVerif prints them, so a name that means something else than it reads, such as a constant where a variable belongs, is not.
- **Failure.** It exits non-zero on any difference, missing result, failed run or run of its own that didn't finish.
- **One copy.** It takes one copy of the models when it starts and runs every job from that, so an edit while it runs can't leave its results covering a mixture.
- **Settings.** `PROVERIF` names the binary (default: `proverif` on `PATH`), `JOBS` the number of runs at once (default 4), and `OUT` a directory to keep ProVerif's logs in (default: a new temporary directory, which is left in place when the script ends).
- **Time and memory.** On a laptop everything takes a few minutes with four runs at a time (3 to 6, depending on what else the machine is doing; the models alone about 2). The slowest single run, the `keep-pairing-channel` variant, takes about 2 minutes and up to about 2 GB of memory, so four at a time want memory to match.

## The attacker

The network and the relay gateway are one Dolev-Yao attacker: it sees every message, and can drop, change, replay, reorder and invent them, over any path. Besides, at any time, it can be given any host's signing or box key, any device's signing or box key, and any pairing ticket (someone else sees the QR code). Each query names the secrets whose leak may break it; the others may leak. So the attacker can run its own Mac, which honest devices pair with and talk to, and devices whose keys it has. Every key also signs anything the attacker likes under another label, which stands for grants, relay requests and the host's proof over the gateway's challenge.

**The out-of-band channels.** Pairing relies on two things the attacker can't do:

- The link in the QR code reaches the phone unchanged: the device pins the host's keys it names. The attacker may read it (the ticket leaks), but not replace it.
- The user compares the six words shown at the Mac with the ones on the phone in their hand, and confirms only when they match. In the model the phone's words are a table only honest devices write, and the host adds the device only if it finds its own TH3 there.

The model compares TH3 itself, not the 48 bits the six words carry, and the phone's words are one table rather than one phone session the user is looking at. For the words alone that is close enough: an attacker who pairs with a leaked ticket learns TH3 only from the host's `m2`, which it cannot influence afterwards, so each guess at a word match costs it a handshake with the host, within the ticket's 5 minutes, at about 2^-48 a try. The gap is wider when the host's signing key has leaked as well, since that attacker can search for a matching transcript offline; P1 is therefore stated under exact comparison, not under the words.

## Queries

Expected and obtained results are the same. `reach:` queries ask whether the end of each exchange can be reached at all, so that nothing below holds vacuously; they are false when it can. In revocation.pv they also ask it of the device paired again with the same key, in its new enrollment (`reach:b-...`), and of each check made across the revocation for a device that keeps its enrollment (`reach:straddle-...`), so the checks of V1 to V3 are not a blanket refusal. Each is a witness for the one event it names, not for every query under every leak the queries allow. ProVerif's injective agreement (`inj-event(A) ==> inj-event(B)`) says that each `A` has its own earlier `B` with the same parameters.

| Query | Says | Result |
| --- | --- | --- |
| H1 | Device mode: each channel the host accepts is one the named device made in this handshake, with the same transcript and keys. The device's key must be secret; the host's needn't (no key compromise impersonation) | true |
| H2 | Both modes: when the device opens the first host record, the host accepted the same transcript and keys, in the same mode, for this device. Only the host's key must be secret: a leaked device key or ticket doesn't let anyone impersonate the host | true |
| H3 | A valid `m2` comes from the host, for this very exchange, unless the host's signing key leaked | true |
| H4 | Pairing mode: each pairing channel the host accepts was made by a device holding the ticket, unless the ticket leaked | true |
| H5a | What the device sends stays secret unless the host's key leaked, from the records it sends right after `m3`, before it has heard from the host, on | true |
| H5b, H5c | What the host sends stays secret, unless the device's key leaked (device mode) or that ticket leaked (pairing mode) | true |
| H6a, H6b | Every record a side opens was sealed by its peer, for this channel, this direction, this `seq` and this `ack`: no reflection, and no splicing between channels. H6a is the device in either mode, unless the host's signing key leaked; H6b the host in device mode, unless the device's leaked (either leak lets its holder be the peer) | true |
| P1 | The host adds a device, with its signing and box keys, only if that device asked for it in this very channel, even when the ticket, the device's key and the host's key leaked. It rests on the comparison, which the model takes as exact (see above): with the host's key leaked, the six words are weaker than the model's TH3 | true |
| P2 | Before the words are compared, a pair request naming an honest device's key comes from that device, for this channel, unless its key leaked | true |
| P3 | A fresh value the host sends after the words matched, which stands for the `paired` answer, stays secret, whatever leaked | true |
| F1 to F4 | As H5 and P3, with every host and device signing key, every device box key and every ticket leaking after the sessions | true |
| F5a to F5c | `k_d2h`, `k_h2d` and `resume` of a channel the device accepted stay secret under the same leaks | true |
| R1 | Each time the host switches a channel to a new transport, the device asked for it in this exchange, with the same channel secret and `next_d`, unless the device's key leaked | true |
| R2 | Each time the device takes `r4`, the host switched in this exchange, unless the host's key leaked | true |
| R3 | `macH` comes from the host that keeps the channel, with the channel's secret, in this exchange, unless the host's signing key leaked | true |
| R4 | A channel the host switches is one this device made with this host in device mode: the same channel id and the same resumption secret. Unless the device's signing key leaked, in which case its holder can make channels in its name | true |
| R4b | The same from the host's side, with nothing excepted: every channel it switches is one it accepted itself in device mode, with this channel id and secret. It keeps no pairing channel, so no pairing channel is ever resumed | true |
| R5a, R5b | The resumption secret of a channel stays secret from an attacker given every long-term key once the sessions are over (phase 1), unless the peer's signing key was given to it in phase 1's stead, as `LeakDev` or `LeakHost`, which the model allows at any time while the sessions run | true |
| S1 | A command the host accepts was sealed by that device, for this host and this enrollment, unless the device's signing key leaked | true |
| S2 | Each command the host accepts was sealed once (injective) | **false**, as specified: the seal doesn't stop replays, the receiver's records of `command_id`s and signaling ids do (06, "Limits") |
| S3, S5 | Sealed content stays secret unless the recipient's box key leaked | true |
| S4 | A reply the device accepts was made by its host, for this device, unless the host's signing key leaked | true |
| S6, S7 | Every `pair.offer` the host accepts was made by a holder of the ticket, with the attempt and both keys that holder chose; one that names an honest device's key was made by that device, even when the ticket leaked, unless that device's signing key leaked. Neither is injective, so the message that arrives may be a copy of one sent earlier | true |
| V1 to V3 | At the host's checks, after a revocation, nothing from the revoked enrollment is accepted: no handshake, no resumption (the resumption secrets of the revoked device's channels are the attacker's) and no sealed command, even when the device was paired again with the same key, and whether the exchange starts after the revocation or was in flight when it happened | true |
| V4 | A sealed command the host accepts after the revocation was sealed for that enrollment by the device itself, as long as its signing key is its own (the stolen device's is the attacker's). That covers the device paired again (its new enrollment) and the device left alone (its unchanged one) | true |

## Weakened variants

Each variant removes one protection, and the query that depends on it must fail: the models see the attacks these protections stop. `check.sh` requires that query's result to be false (an attack was found) and, as for a model, that every result still belongs to the query it is listed for; the other queries' results are not required to stay as they were, since removing a protection may well change them.

| Variant | Weakened | Fails |
| --- | --- | --- |
| `sig-no-transcript` | `sigD` covers only the device id | H1 |
| `no-id-check` | The host takes any of its devices' keys, not the one `m1`'s device id names | H1 |
| `th2-no-did` | TH2 leaves out `device_id`: the host takes the device for another one | H2 |
| `th2-no-mode` | TH2 leaves out `mode`: a device-mode handshake passes for a pairing | H2 |
| `mac-no-transcript` | `macD` covers only the device's share | H4 |
| `one-key` | Both directions share one key: a record comes back to its sender | H6a |
| `proof-no-transcript` | The proof of possession covers no transcript | P2 |
| `no-words` | Nobody compares the words: whoever saw the QR code gets added | P1 |
| `static-dh` | The host's DH share comes from its long-term key | F1 |
| `tr2-no-nd`, `tr2-no-nh` | TR2 leaves out one side's nonce: an old resumption is replayed | R2, R1 |
| `macd-no-next` | `macD` doesn't cover `next_d` | R1 |
| `done-as-host` | `macA` is computed like `macH`: `r2` is reflected as `r4` | R2 |
| `keep-pairing-channel` | A pairing channel of a device already in the host's list is kept as a resumable channel | R4b |
| `sig-no-host` | The signature in a sealed message leaves out the host: a malicious host forwards a command to another | S1 |
| `offer-unsigned` | The signature of a `pair.offer` isn't checked | S7 |
| `offer-no-box-key` | The ticket proof leaves out the box key: with the device's key and the host's box key leaked, the box key the answer goes to is changed | S6 |
| `hs-stale-list` | After a revocation the host still looks up its old list | V1 |
| `resume-any-enrollment` | A resumption checks that the device is still paired, but not that the channel was made in the enrollment it holds now | V2 |
| `sealed-any-enrollment` | A sealed command's `enrollment` isn't checked | V3 |
| `register-no-recheck` | A handshake in flight at the revocation isn't checked again before its channel is kept | V1 |
| `switch-no-recheck` | A resumption in flight at the revocation isn't checked again before the channel moves | V2 |
| `act-no-recheck` | A sealed command opened before the revocation isn't checked again before it acts | V3 |

## Abstractions

- **ECDH** is a Diffie-Hellman equational theory (`(g^x)^y = (g^y)^x`). Points off the curve are refused by the specification. That P-256 ECDH uses only the x-coordinate (so `P` and `-P` give the same secret) isn't modelled; every share is in the signed transcript, or in HPKE's key schedule.
- **SHA-256, HMAC and HKDF** are random oracles: no collisions, also for the 16-byte ids and, as above, the words. Byte strings that are concatenated are modelled as tuples. That is faithful because the fields have fixed lengths or lengths in front, and the inputs of the three resumption MACs differ in length as well as in label.
- **ECDSA** signatures are unforgeable and may be changed to their other form of `s` by anyone, which `lowS` undoes in TH3. A key made to fit an existing signature (which ECDSA allows) isn't modelled; it doesn't help, since every signed string names its signer's id (`host_id` or `device_id`), and verifiers take the key from a pinned link or their own list, or check that the key has that id. Signatures in other contexts carry other labels, all longer than TH2 and TH3 or starting with `denrei-`.
- **AES-GCM** is an ideal AEAD. The attacker chooses `seq`, `ack`, `next_h` and `next_d`, so in the model a side can be made to seal two plaintexts under one key and `seq`; the ideal AEAD hides both. Real AES-GCM needs each nonce once, which the implementations' counters and byte-for-byte retransmission give, and which the model of the record layer checks. H5, H6 and F1 to F4 rest on that.
- **HPKE** base mode is the DH with the recipient's key, a key schedule over the DH result, `enc`, the recipient's key and `info`, and one AEAD encryption.
- **One revocation, three effects.** revocation.pv covers the checks that decide whether a channel is kept, whether a channel moves to a new transport, and whether a sealed command acts.
  - **The rest of a revocation.** What a revocation does besides (ending the channels it holds and its internet attempts, dropping its queued work) is the daemon's, and is in the model of the session lifecycle and the daemon's tests.
  - **The host's switch** is one step here: the daemon commits the move with the engine locked and the channel's own task then adopts the new transport, checking the deadline and that no later resumption has moved the channel, before it writes `r4`. That second pair of checks is state, left out as below.
- **State** the symbolic model can't express is left out: single use of a ticket, the reservation of a ticket by a `pair.offer`, refusing a `seq` twice, `command_id` and signaling id records, expiry and time windows, and which of two resumptions came later. Queries therefore hold without that state, except S2, which needs it. revocation.pv is the exception: it models the host's record of a device before and after a revocation as two tables, and the daemon's second check before each effect, so that work in flight across the revocation is covered.
- **The `pair.offer`** is modelled up to the host's acceptance of the offer: the ticket proof over the attempt and both keys, all three of which S6 and S7 name.
  - **The relay** around it is left out: the pairing grant, the request's signature with the pairing relay key and the gateway's checks add nothing S6 and S7 rely on, and the attacker may send any offer straight to the host.
  - **The handover** from an accepted offer to the data channel it belongs to is state, left out as above; what happens on that channel is the pairing handshake, which handshake.pv covers. So no query joins the two: that the channel's `m1`, its `m3` and the keys in its `pair` request are the ones the offer reserved is checked by the daemon and its tests, not here.
- **A device's own bookkeeping** is left out: it is given its enrollment, its host's keys and the host's box key, rather than taking them from a `paired` or `welcome` message and storing them.
- **The `paired` answer** is modelled as one fresh secret per pairing, not as the host's discovery key, which is host-wide and also goes to the host's other devices. Nor is the device's side of that answer modelled (checking the host id and box key against the pinned link, and storing the enrollment).
- **The version byte** of `m1` and `r1` is not modelled, and is not in TH2 or TR2 either: today the labels `denrei-hs/1` and `denrei-resume/1` stand in for it, so a later version must use its own labels (and keep `denrei/1` for the record AAD) for the transcripts to stay version-bound.
- **The device may try to resume any channel it holds**, which is the stronger attacker: the host keeps only device-mode channels, so a pairing channel can never be resumed, as the specification requires.
- **Enrollments** are public values. In sealed.pv the attacker picks them (two hosts may hold the same one); in revocation.pv the new one differs from the old, as a later `added_at` does.
- **Equal signing and box keys** are refused by pairing on both sides; the model gives every party separate keys.
- **The records** are modelled for keys, directions and channel binding only: acknowledgements, gaps and retransmission are in the model of the record layer.
- **Not modelled**: privacy (the handshake's identifiers, discovery tags), WebRTC below the data channel, the relay gateway's own checks (grants, relay requests, the host's proof), and denial of service.
