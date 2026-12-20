# Bounded proofs of the parsers

[Kani](https://model-checking.github.io/kani/) proofs of the code that reads bytes from the network, in `daemon/crates/denrei-proto` and `daemon/crates/denrei-rtc`. Each covers every input up to a stated bound, where the property tests ([06-security](../spec/06-security.md#fuzzing)) sample a wider range.

Every proof shows that the code it runs doesn't panic, overflow an integer, or read outside a slice, along with the properties below. The proofs are in a `proofs.rs` beside each module (`handshake.rs` has `handshake/proofs.rs`), compiled only under `cfg(kani)`. They are about this code, and not about the protocol's design, for which there are the [other models](README.md).

## Running it

Kani 0.68 (`cargo install --locked kani-verifier@0.68.0`, then `cargo kani setup`, about 1.7 GB: part in `~/.kani`, the rest a nightly toolchain that rustup keeps beside the others). From `daemon/`:

```sh
cargo kani -p denrei-proto -Z stubbing -Z unstable-options -j 3 --output-format terse --harness-timeout 10m
cargo kani -p denrei-rtc -Z stubbing -Z unstable-options -j 3 --output-format terse --harness-timeout 10m

# One module, or one proof.
cargo kani -p denrei-proto -Z stubbing --harness handshake::proofs::open_classifies
```

All 52 proofs succeed (45 in `denrei-proto`, 32 of them in `handshake.rs`, and 7 in `denrei-rtc`), each within 5 minutes, and together in about 11 on an Apple silicon Mac with little else to do. `any_answer` takes the longest, about 2.5 to 4 minutes. On a Mac that is very busy the proofs take longer, and may need a longer limit. A proof that runs into its time limit or an unwinding limit counts as failed, not as proved. Each `kani::cover!` must be reported as satisfied: it shows that the proof reaches that case, so its assertions aren't empty there.

## What is proved

"Any" is every value of the type. "Up to *n* bytes" is every content of every length from 0 to *n*.

### Handshake and resumption (`handshake.rs`)

| Proof | Inputs | Shows |
| --- | --- | --- |
| `m1_peek`, `m1_respond` | `m1` up to 117 bytes | Taken only at 116 bytes with the right type, version and mode; the mode and the device id are read from their places; another version is told apart; the answer is a whole `m2` with the host's nonce |
| `m1_round_trip` | Any mode, id and nonce | The host reads back the mode and id the device sent |
| `m2_finish` | `m2` up to 163 bytes, each mode, with a key and with a ticket | Taken only whole (162 bytes), and after the signature in it was checked; `m3` has the length of its mode; an abort is told by its first byte alone, and its reason is the whole text decoded from all the rest (the decoding is stubbed, and gives any ASCII text of up to 3 characters) |
| `m3_finish` | `m3` up to 66 bytes, likewise | Taken only at the length of its mode, and after the proof in it passed the check that the mode asks for; a key's id must be the device id of the handshake (which `m1_respond` shows to be the one in `m1`) |
| `r1_respond`, `r2_finish`, `r3_finish`, `r4_check` | Each message up to one byte over its length, any sequence numbers | Taken only whole, and (from `r2` on) after the MAC in it was checked; a resume point above what was sent is refused, and only once the MAC was checked; `r2` and `r4` may be aborts |
| `r1_round_trip` | Any ids and nonce | The host reads back the ids the device sent |

Apart from aborts, the messages have fixed lengths, so one byte over is enough: a longer input differs only in a length that is compared once.

### Records (`handshake.rs`)

`holds` in the proofs states what is true of a channel between calls: its counters are within their limits, there are as many kept records as were sent and not acknowledged, and their sizes add up to the count of kept bytes. `a_new_channel_holds` shows it for a new channel. The proofs of opening, sealing, releasing and resending start from any channel for which it holds (within the bounds on kept records), and show that it still does: for releasing, once its caller has noted the acknowledgement.

| Proof | Inputs | Shows |
| --- | --- | --- |
| `record_header_lengths` | Any first 17 bytes (the rest zeros, which aren't looked at), any length up to 2 bytes over the largest record | Taken from 33 bytes up to the largest record; `seq` and `ack` are read from their places |
| `nonce_and_aad_are_injective` | Any two pairs of `seq` and `ack` | On one channel and in one direction, different `seq` gives a different nonce, and different `seq` or `ack` different additional data. (The two directions use the same nonces, under different keys) |
| `open_classifies` | Any channel with up to 3 kept records, a record of up to 35 bytes | The answer is exactly the one the proof works out from the header, the counters and whether the record decrypted. So a duplicate is dropped before it is decrypted, a gap is reported only for a record that decrypted, and the next record is refused if its `ack` is above what was sent. The next record moves the channel on by one and releases what it acknowledges. Everything else, a duplicate or an error, leaves the channel as it was |
| `seal_limits` | Any counters, any plaintext length | Exactly the record size limit, then the window, then the limits on records and bytes under one key, without overflow; `fits` is the size and the window of messages. The queue itself is empty here: only its count of bytes is any |
| `seal_advances_ack_only`, `seal_advances_message` | Any channel with 1 kept record, plaintexts of 0 and 2 bytes | It fails only as the limits say or when the encryption does; the record is encrypted with the next `seq` and kept as it was sent, after the others, and `seq` moves on by one; a failure changes nothing, so the next call uses the same `seq` |
| `release_keeps_the_rest` | Any channel with up to 3 kept records, any `next` up to what was sent | Exactly the records below `next` are forgotten; the others stay, unchanged and in order |
| `resend_refuses` | Any channel with up to 3 kept records, any `next` above what was sent | Refused, changing nothing |
| `resend_copies_*` (13) | Any channel with up to 3 kept records, any `next` up to what was sent: a proof for each number of records and of those below `next`, and three of these again with the queue wrapped around its buffer | It releases once, up to `next`, gives a copy of each record from `next` on, in order, and keeps those |

Three things are bounds here, and the proofs say nothing beyond them.

- **The kept records** are few, and 1 to 3 bytes long where real ones have 33 or more: the code only copies, counts and drops them.
- **Their queue** (a `VecDeque`) has room for 3 before it grows, and starts at the first place of its buffer or at the third, from which it wraps around; for `resend_copies_*`, the wrapped cases are 2 of 2, 3 of 3 and 2 of 3 records. Larger buffers and other places are up to the standard library to treat alike.
- **The plaintexts** have up to 2 bytes when opening, and 0 or 2 when sealing.

The sequence numbers and byte counts have no bound but `holds`.

### Framing, sealed messages, ids and signed fields (`local.rs`, `sealed.rs`, `ids.rs`, `signed.rs`)

| Proof | Inputs | Shows |
| --- | --- | --- |
| `frame_len_checks_every_header` | Every 4-byte header | Taken exactly up to 512 KiB |
| `take_frame_takes_one_whole_frame` | Up to 9 received bytes | A header over the limit is refused before its payload is waited for; nothing is taken until the frame is whole; what follows it stays |
| `frames_round_trip` | Payloads up to 3 bytes | A frame comes back as it was encoded |
| `sealed_parts`, `plaintext_parts` | Up to 256 bytes, any announced length | The parts are exactly the message; an announced length that isn't the payload's is refused |
| `ids_have_one_lowercase_form` | Every text of 26 ASCII characters | A text that is taken encodes back to itself in lowercase |
| `ids_round_trip` | Every id | It is read back from its text of 26 characters |
| `lp_fields_do_not_run_together` | Two pairs of ASCII texts up to 2 bytes each | Length-prefixed fields give the same bytes only if every field is the same |

The fingerprint's words have no proof: a unit test checks that the list has 256 different words, and the code takes the word at the place that the whole byte gives.

### Internet path (`rtc.rs` in `denrei-proto`, and `stun.rs` and `portmap.rs` in `denrei-rtc`)

| Proof | Inputs | Shows |
| --- | --- | --- |
| `every_ipv4_address`, `every_ipv6_address` | Every address | Exactly the address ranges written out in the proof are refused; they include every private, loopback, link-local, multicast and IPv4-mapped one |
| `ports_are_canonical_decimals` | ASCII texts up to 6 characters | A port is taken only in its one decimal form, from 1 to 65535 |
| `admit_keeps_the_limits` | Any message length up to one over the limit, any flags and times, any amount already held up to the limit; the payloads, which aren't looked at, are zeros | A message is let through exactly if it has a length and flags that are allowed, starts a frame when none is under way or goes on with one, less than 10 s after that frame's first, and takes it no further than 512 KiB |
| `two_messages_give_the_frame` | Frames up to 4 bytes, cut anywhere, the second message less than 10 s after the first | `push` gives the frame back whole, and leaves nothing behind |
| `header_of_any_datagram` | Up to 24 bytes | The STUN type and transaction id are read from their places; nothing that starts like DTLS is taken as STUN |
| `mapped_address_of_any_answer` | Up to 52 bytes | An address is taken only from a success response to this transaction, and is the one of its first `XOR-MAPPED-ADDRESS`, whatever other attributes come before it |
| `xor_address_of_any_value` | Attribute values up to 29 bytes (28 fit in the datagrams above) | Only the two families, at their lengths, give an address |
| `xor_address_gives_every_address_back` | Every address, port and transaction id | The address is decoded as RFC 8489 encodes it |
| `verify_of_any_check` | Up to 60 bytes, any key up to 256 bytes | Accepted only if the message is as long as it says, and its last two attributes are a `MESSAGE-INTEGRITY` and a `FINGERPRINT` with the computed values; a message with only these two is accepted |
| `any_answer` | A PCP or NAT-PMP answer up to 64 bytes, any state of the mapping (in which it is due for renewal by its expiry, and no NAT-PMP answer held is zero), any time, from any IPv4 address | The outcome and the mapping after it are exactly those that the proof works out from the answer. So only answers of the gateway to this socket, in the protocol in use, change anything, except that NAT-PMP is turned to when PCP is still being asked and is answered with "version not supported", in NAT-PMP's form, or in PCP's as a whole MAP answer to this request (our nonce, protocol and port, 60 to 1100 bytes in whole words) with a version other than ours; every other PCP answer, a grant or a refusal, counts only as such a whole answer, with our version; an address or port of zero is never taken (a NAT-PMP address of zero is ignored once there is one); a grant that is taken lasts as long as it says from the answer that gave it, and is due for renewal at half of that, but a second after the grant at the least (a first one under a minute ends the mapping, whatever comes after it, and so does one that has run out when NAT-PMP's address comes); while there is a mapping, a refusal counts only if the mapping notes a request made since the last grant (the proof starts from any value of that note and shows that a grant clears it; that a request sets it is for the unit tests; nothing in a refusal says which request it answers, so one delayed for that long counts too); once NAT-PMP granted the port, other answers about it are ignored until the next renewal, so the same one again adds no time; a refused renewal leaves what is mapped as it is, due only at its expiry, and a late grant doesn't take it up again. One answer at a time: what happens at a due time isn't covered |
| `retries_come_later` | Any time before any expiry | The time computed for the next try of a renewal is later than now, and at the expiry at the latest |

Times are any within 136 years of one origin, to the nanosecond. STUN messages longer than 52 and 60 bytes, PCP answers with more options than fit in 64, and the copying of payloads over 4 bytes are beyond the bounds.

## What is stubbed

- **Cryptography**: signatures, ECDH, SHA-256, the HMACs, AES-GCM, key derivation, and the CRC of `FINGERPRINT`. A check answers yes or no as Kani likes, but always no to a tag or signature of the wrong length, as the real ones do. What is computed is arbitrary bytes of the right length; encrypting adds 16 bytes and decrypting removes them. The keys in the proofs are placeholders that no code under proof reads.
- **The additional data** in `open_classifies` and `seal_advances_*`, which has its own proof.
- **Releasing** in `resend_copies_*`, which has its own proof, and in `resend_refuses`, to show that nothing is released.
- **The text of an abort's reason**, decoded by the standard library: any ASCII text of up to 3 characters here.

Nothing is proved about the cryptographic libraries, then, nor about the transcripts, nonces, additional data and keys that are passed to them: the test vectors and [proverif/](proverif/README.md) are for that. Memory is assumed not to run out.

## What is left out

- **JSON**, and what is checked after it was parsed: `serde_json` is too large to prove through.
- **`Candidate::parse`**, except its port: it splits text and parses an IP address with the standard library. The property tests cover it.
- **The tuple check and the budgets** in `guard.rs`: they are lookups in hash maps, which Kani can't handle in reasonable time. Unit tests cover them.
- **str0m**: it reads ICE, DTLS and SCTP itself.
- **Public keys**: whether a point is on the curve is for the `p256` crate.
