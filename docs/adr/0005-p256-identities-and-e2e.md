# ADR-0005: P-256 identities and an end-to-end channel

- Status: Accepted. Reviewed on 2026-12-16 ([Q11](../open-questions.md#q11-review-of-the-channel-protocol))
- Date: 2026-12-14

## Context

The device key authorizes code execution on the Mac. On iOS, the Secure Enclave can hold a key that can't be extracted, but only for P-256. Ed25519 and X25519 would be the usual choice for a new protocol, and Noise is the usual framework, but standard Noise has no P-256 suite. Apple's CryptoKit and Rust's RustCrypto crates both support P-256 ECDSA, ECDH, HKDF, AES-GCM and HPKE (RFC 9180).

## Decision

- Identities are P-256 keys. The device signing key is kept in the Secure Enclave.
- Channels use a SIGMA-style handshake: ephemeral P-256 ECDH, both sides sign the transcript with their identity keys, keys come from HKDF-SHA256, and records use AES-256-GCM with sequence numbers as nonces.
- One-shot messages (notification actions, push payloads) use HPKE base mode with DHKEM(P-256), signed inside.
- Pairing pins the host key from a QR code and is confirmed on the Mac with a fingerprint of the handshake: six words, compared on both sides ([06-security](../spec/06-security.md#pairing)).
- Everything is specified with test vectors that the Rust and Swift implementations share.

## Consequences

- A stolen device can't have its signing key copied; revocation still needs the Mac.
- The handshake is custom, so it needs a careful review and test vectors. The review before 1.0 changed details of the protocol, and kept the handshake ([Q11](../open-questions.md#q11-review-of-the-channel-protocol)); ProVerif models check it ([docs/model](../model/proverif/README.md)).
- Hardware-accelerated AES-GCM on Apple devices.
