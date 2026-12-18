# ADR-0010: A Mac app that runs the daemon

- Status: Accepted
- Date: 2026-12-15
- Amends: [ADR-0003](0003-rust-host.md)

## Context

The internet path is signaled through push notifications ([ADR-0009](0009-direct-connections-only.md)). APNs delivers only to apps that are signed with a push entitlement and registered with Apple. A command-line daemon can't receive pushes.

The host side also needs a few things that a command-line tool does poorly: starting at login, showing whether it is running and reachable, showing a QR code for pairing, and listing paired devices. A launchd agent installed by a CLI works, but it is a separate install step that can fail, and it shows no status.

## Decision

- **denrei for Mac** is a small menu bar app written in Swift. It is signed with Developer ID, with a Developer ID provisioning profile that grants the push entitlement (`com.apple.developer.aps-environment`), and notarized.
- The app bundles the `denrei` binary (in `Contents/Helpers/`) and runs `denrei daemon` as its child process. It restarts the daemon if it exits, and stops it when the app quits. The app registers itself to open at login (`SMAppService`).
- The app registers for remote notifications. It hands its APNs token to the daemon, and it passes every push it receives to the daemon, over the local control socket ([01-architecture](../spec/01-architecture.md#local-control-socket)). It doesn't read or decrypt the pushes; the daemon does.
- Everything else stays in the Rust daemon: sessions, the channel, the transports, the store, the hooks. The app's UI talks to the daemon like the CLI does.
- The app can install the command-line tool, a symbolic link to the bundled `denrei`, for the agents' plugins and for the terminal.
- `denrei daemon` still runs on its own, for development and for testing. Without the app it offers only the local path.

## Consequences

- One download installs the host side: the app, the daemon and the CLI, always of the same version.
- The daemon runs while the app runs. Quitting the app makes the Mac unreachable, which the menu bar makes visible.
- The host side now has two languages: Swift for a thin app, Rust for everything else. The app holds no protocol logic, so it doesn't need the protocol's test vectors.
- Releases are a notarized app (a ZIP on GitHub Releases, and a Homebrew cask later) instead of a bare binary.
- The local control socket gains requests from the app (its push token, received pushes, status for the menu).
