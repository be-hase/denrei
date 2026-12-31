# 09. Roadmap

Each milestone from M1 on ends with a feature that works end to end, and with the agent behavior it relies on checked against the current Claude Code and Codex versions ([Checked behavior](../open-questions.md#checked-behavior)).

The order puts the riskiest parts first: hook behavior (M1), then the crypto (M2), then the app and the paths that reach it (M3 to M6). Working away from the Mac comes before launching, because answering approvals away from the Mac matters more than starting new sessions from the phone.

| # | Milestone | Contents | Done when |
| --- | --- | --- | --- |
| M0 | Design | This specification, ADRs, open questions | Reviewed |
| M1 | Host core (Claude) | `denrei` binary: daemon, hook client, local control socket, SQLite store, engine, Mirror, EventLog. Claude Code plugin. A development client (`denrei dev-client`) that speaks the application protocol over the local socket, standing in for the phone | A Claude session can be rc on, mirrored, instructed, approved and stopped from `denrei dev-client` |
| M2 | Channel and pairing | Handshake, records and sealed messages in `denrei-proto` and the apps, with shared test vectors. Pairing with the QR code and the fingerprint words. `denrei pair` | `denrei dev-client` connects with a paired key |
| M3 | iOS app, first usable version | Pairing (QR), host and session lists, session timeline (Markdown, tool rows, diffs), approvals, stop, composer (text), resume, app lock | Daily use of Claude sessions from the iPhone |
| M4 | Local path | TCP listener and Bonjour with discovery tags in the daemon; discovery and connection in the app; pairing over it | The app pairs and works over Personal Hotspot and a shared Wi-Fi, with no server involved |
| M5 | Mac app and gateway | Denrei for Mac (menu bar, bundled daemon, login item, pairing and devices windows, CLI install). The gateway Worker and its relay: the daemon's connection to it, grants and signed requests in `denrei-proto` and the app | The Mac app runs the daemon, and the daemon answers the device's sealed requests through the relay |
| M6 | Internet path | WebRTC data channels with STUN through `denrei-rtc` (str0m), in the daemon and, as a static library, in the app; signaling through the relay; pairing over the internet; clear failure reporting; a local network only mode for a Mac ([ADR-0015](../adr/0015-local-network-only.md)). Hardware validation: cellular to home Wi-Fi, a home NAT on each side, an IPv6-only carrier, and the message that suggests Personal Hotspot when no path works | From a cellular network, the iPhone connects to a Mac on another network when the networks allow it, and says so when they don't |
| M7 | Codex | Codex plugin, `Interrupt`, sandbox detection, delivery path decision ([Q3](../open-questions.md#q3-codex-delivery-path)) | Same as M3 for Codex (TUI and desktop app) |
| M8 | Away from the Mac | Approvals of PC-started turns that wait for devices until the user is at the Mac ([ADR-0016](../adr/0016-approvals-wait-until-the-user-is-at-the-mac.md)) | Approvals answered from the phone while the Mac is left alone |
| M9 | Launching | Candidates, Claude Code launches the daemon runs and Codex launches it runs as threads on the resident app-server, worktrees, limits, End | New sessions started from the phone |
| M10 | Images and voice | Attachments (upload, file references, auto-allowed reads), images from the agent, voice input with vocabulary, reading replies aloud, hands-free mode | — |
| M11 | Widget and share extension | The attention widget, the share extension | — |
| M12 | Hardening and release | Quint models of the session lifecycle and of the record layer, and ProVerif models of the protocol, written and checked, and Kani proofs of the parsers ([docs/model](../model/README.md)); crypto review ([Q11](../open-questions.md#q11-review-of-the-channel-protocol)); channel resumption; port mapping for the internet path ([Q15](../open-questions.md#q15-how-often-the-internet-path-connects)); fuzzing of the hook input parsing ([06-security](06-security.md#fuzzing)); release packaging (notarized Mac app, App Store build, the project's gateway) | 1.0 |
| M13 | Android app | The device side of the protocol as a Rust crate, and the app on it ([ADR-0031](../adr/0031-an-android-app-on-a-rust-core.md), [10-android-app](10-android-app.md)) | The same daily use from an Android phone |

## Where things stand

As of 2026-12-31, M0 to M11 are built and M12 is in progress. Denrei for Mac 0.2.12 is released, signed with Developer ID and notarized, and the production gateway with the relay is deployed. The Android app (M13) is released as an APK on GitHub Releases, 0.2.0. The iOS app is on the App Store, 0.2.12.

Most end-to-end checks run on one machine: the scripts in `scripts/` play the devices or the agents where needed, and run the gateway Worker locally ([End-to-end checks](08-setup-and-operations.md#end-to-end-checks)). On real hardware so far, development builds of the iOS app and Denrei for Mac, signed with a real Apple Developer team, run on a real iPhone and Mac, and the two paired and connected over the internet path through the relay of a deployed sandbox gateway, directly and through a hub. Denrei for Mac 0.2.0 is the Developer ID build.

| # | Status | Checked | Still to check |
| --- | --- | --- | --- |
| M0 | Done | | |
| M1 | Built, then replaced: Denrei runs the devices' sessions itself and needs no plugin ([ADR-0025](../adr/0025-no-agent-plugins.md)) | End to end with Claude Code 2.1.346 and `denrei dev-client` | |
| M2 | Built | The Rust and Swift implementations against the shared test vectors | The box key in the Secure Enclave ([Q13](../open-questions.md#q13-the-box-key-in-the-secure-enclave)) |
| M3 | Built | A development build on a real iPhone | |
| M4 | Built | Pairing, connecting, resuming and revoking on one Mac, with `denrei dev-client` (`scripts/local-e2e.py`) and the apps' device core (`scripts/device-e2e.py`) | Bonjour from an iPhone on Personal Hotspot and home Wi-Fi ([Q16](../open-questions.md#q16-bonjour-on-personal-hotspot-and-home-wi-fi)) |
| M5 | Built | Sealed requests through the Worker run locally (`scripts/internet-e2e.py`) | A Developer ID build answering a release build of the iOS app through the production gateway |
| M6 | Built | The internet path on one machine (`scripts/internet-e2e.py`); a real iPhone pairing with the Mac over it | The hardware validation on the networks listed above ([Q15](../open-questions.md#q15-how-often-the-internet-path-connects)) |
| M7 | Built, then replaced, as M1 | End to end with Codex CLI 0.177.4 | |
| M8 | Built, then dropped with the plugins | Approvals that wait for devices, in the daemon's tests | |
| M9 | Built | Launches with fake agents (`scripts/launch-e2e.py`), and the launch behavior of real `claude -p` (stream-json) and a real Codex app-server | |
| M10 | Built | Uploads, reads and the agent's images with a fake `claude` (`scripts/attach-e2e.py`) | Reads without a prompt in real agent builds ([Q4](../open-questions.md#q4-reading-attachments-without-a-prompt)); speech quality ([Q10](../open-questions.md#q10-speech-recognition-of-code-terms)) |
| M11 | Built | | |
| M12 | In progress | Done: the formal models and the Kani proofs, the crypto review, channel resumption, port mapping, fuzzing, the release scripts and their checks that need no account, development builds signed with a real team, the production gateway, the notarized Mac app (0.2.0, with updates through Sparkle and a Homebrew cask), the relay deployed and tried on real devices, and the iOS app on the App Store | Testing on more devices and networks |
| M13 | Built | The core against a real daemon, over both paths (`scripts/device-e2e.py`); the app in an emulator with fake agents (`scripts/android-emulator.py`): pairing, launching, approvals, stops, images, side chats, ending and resuming, sharing, the widget, a connection lost and back; the release build on a Pixel 9 Pro Fold: pairing and talking on Wi-Fi, unlocking with a fingerprint, the internet path from a cellular network, and a notification through the production gateway | Other phones, hotspots, dictation and hands-free ([Q27](../open-questions.md#q27-the-android-app-on-real-devices)) |
