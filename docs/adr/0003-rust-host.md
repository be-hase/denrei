# ADR-0003: Rust for the daemon and the hook client

- Status: Accepted, amended by [ADR-0010](0010-mac-app-runs-the-daemon.md)
- Date: 2026-12-14

## Context

The host side is a long-running daemon (a local listener, WebRTC, SQLite, crypto, a state machine) plus a hook client that starts for every hook call of every session. A hook client in Node.js would need a Node runtime that Codex's app-server environment can find. That environment doesn't inherit the shell's `PATH`, so a lot of lookup logic would be needed. Node also can't read the peer uid of a Unix socket, so a token file would be needed to authenticate local callers.

Go was considered for its mature WebRTC library (pion). This project's WebRTC needs are data channels only.

## Decision

Write the daemon, the hook client and the CLI in Rust, as one binary `rca`, in a Cargo workspace with a separate protocol crate (`rca-proto`).

## Consequences

- The hook client starts in milliseconds, and the plugins only need to find one binary.
- The peer uid is checked with `getpeereid`, so no token file is needed.
- Strong typing for the state machine and the protocol. Mature crates for crypto (`p256`, `aes-gcm`, `hkdf`, `hpke`), SQLite (`rusqlite`) and async (`tokio`).
- The WebRTC choice (`webrtc-rs` or `str0m`) is open (Q7). It doesn't block anything before the internet path (M6).
- The binary ships inside the Mac app ([ADR-0010](0010-mac-app-runs-the-daemon.md)), which is signed and notarized.
