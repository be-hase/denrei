# ADR-0035: The iPhone app connects through the device core in Rust

- Status: Accepted
- Date: 2026-12-28
- Amends [ADR-0031](0031-an-android-app-on-a-rust-core.md) (the iPhone app no longer has a device side of its own) and [ADR-0012](0012-webrtc-with-str0m.md) (the app reaches `denrei-rtc` through the device core)

## Context

Both apps have the device's side of the protocol: pairing, finding a Mac, the handshake and the record layer, resumption, choosing between the paths, signaling, unpairing. The Android app has it in Rust (`denrei-device`), the iPhone app in Swift (DenreiKit). ADR-0031 left the Swift one, since it worked and users would gain nothing from a move. Since then [ADR-0033](0033-one-app-core-in-rust.md) put everything between the connection and the screens in one core for both, and the connection is the largest part that is still written, tested and corrected twice. A conversation window in the Mac app, or an app on another desktop, would need it too.

## Decision

- The iPhone app pairs, connects, sends and unpairs through `denrei-device`, over a C interface in `denrei-ios`: `open` with the keys and the stored Macs, `call` with a command as JSON, and callbacks for its events and for what it needs of iOS.
- What belongs to iOS stays in Swift: Bonjour, the network's changes, HTTPS to the gateway, the signing key in the Secure Enclave, and storing the Macs, in the files and Keychain items there were. No Mac is paired again for it.
- When to connect, and to which Mac, stays the app's.
- The core's sockets take the place of Network.framework's on the local path.

## Alternatives

- **Both implementations, held together by the end-to-end checks.** What there was. Each change to the protocol is made twice, and a mistake in one of them shows in one app only.
- **Network.framework under the core.** Its connections would be handed to the core as a stream of bytes. It handles moves between networks, but the channel is resumed on a new connection anyway when the network changes, which is quick, and each platform would have a transport of its own again.
- **A binding generator (UniFFI).** As in ADR-0033: one call that takes and gives JSON needs none.

## Consequences

- A change to the device's side is made once, and checked once against a daemon (`scripts/device-e2e.py`).
- DenreiKit keeps the messages the app writes and reads itself, the keys and the notifications. Its handshake, channels, pairing and relay client are gone, and `denrei-rtc` has no C interface of its own.
- iOS shows its question about the local network for Bonjour, which the app still does. The core is told when access is denied, and waits for it.
- A connection's errors come as the core's codes, and `denrei-app` has their words. An error of the system's is told in the system's English words.
