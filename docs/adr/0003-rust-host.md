# ADR-0003: Rust for the daemon and the hook client

- Status: Accepted, amended by [ADR-0010](0010-mac-app-runs-the-daemon.md) and [ADR-0012](0012-webrtc-with-str0m.md), and by [ADR-0025](0025-no-agent-plugins.md) on 2026-12-23: the hook client does nothing
- Date: 2026-12-14

## Context

The host side is a long-running daemon (a local listener, WebRTC, SQLite, crypto, a state machine) plus a hook client that starts for every hook call of every session. A hook client in Node.js would need a Node runtime that Codex's app-server environment can find. That environment doesn't inherit the shell's `PATH`, so a lot of lookup logic would be needed. Node also can't read the peer uid of a Unix socket, so a token file would be needed to authenticate local callers.

Go was considered for its mature WebRTC library (pion). This project's WebRTC needs are data channels only.

## Decision

Write the daemon, the hook client and the CLI in Rust, as one binary `denrei`, in a Cargo workspace with a separate protocol crate (`denrei-proto`).

## Consequences

- The hook client starts in milliseconds, and the plugins only need to find one binary.
- The peer uid is checked with `getpeereid`, so no token file is needed.
- Strong typing for the state machine and the protocol. Established crates for crypto (`p256`, `aes-gcm`, `hkdf`, `hpke`), SQLite (`rusqlite`) and async (`tokio`).
- The workspace also holds the daemon's library (`denrei-daemon`) and the internet path (`denrei-rtc`) ([01-architecture](../spec/01-architecture.md#repository-layout)).
- WebRTC is str0m, in a crate (`denrei-rtc`) that the iOS app links too ([ADR-0012](0012-webrtc-with-str0m.md)).
- The binary ships inside the Mac app ([ADR-0010](0010-mac-app-runs-the-daemon.md)), which is signed and notarized.
