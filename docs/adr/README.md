# Architecture decision records

| ADR | Title |
| --- | --- |
| [0001](0001-attach-via-hooks.md) | Attach to agents through plugin hooks; don't run agents |
| [0002](0002-native-ios-app.md) | A native iOS app as the client |
| [0003](0003-rust-host.md) | Rust for the daemon and the hook client |
| [0004](0004-relay-first-transport.md) | Relay first, WebRTC as an upgrade (superseded by 0009 and 0011) |
| [0005](0005-p256-identities-and-e2e.md) | P-256 identities and an end-to-end channel |
| [0006](0006-attachments-as-files.md) | Images reach the agent as files referenced by path |
| [0007](0007-on-device-speech.md) | On-device speech recognition |
| [0008](0008-minimal-live-activity-content.md) | Minimal plaintext in Live Activities |
| [0009](0009-direct-connections-only.md) | Direct connections only, with signaling through push notifications |
| [0010](0010-mac-app-runs-the-daemon.md) | A Mac app that runs the daemon |
| [0011](0011-official-builds-and-push-gateway.md) | Official builds and a push gateway that carries no content |
| [0012](0012-webrtc-with-str0m.md) | WebRTC with str0m on both sides, behind one Rust crate |
