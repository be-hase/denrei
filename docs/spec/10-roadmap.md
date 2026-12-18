# 10. Roadmap

Each milestone from M1 on ends with a feature that works end to end, and with the hook behavior it relies on checked against the current Claude Code and Codex versions.

| # | Milestone | Contents | Done when |
| --- | --- | --- | --- |
| M0 | Design | This specification, ADRs, open questions | Reviewed |
| M1 | Host core (Claude) | `denrei` binary: daemon, hook client, local control socket, SQLite store, AttachedSessions, Mirror, EventLog. Claude Code plugin. A development client (`denrei dev-client`) that speaks the application protocol over the local socket, standing in for the phone | A Claude session can be rc on, mirrored, instructed, approved and stopped from `denrei dev-client` |
| M2 | Channel and pairing | Handshake, records and sealed messages in `denrei-proto` and `DenreiKit`, with shared test vectors. Pairing with the QR code and the fingerprint words. `denrei pair` | `denrei dev-client` connects with a paired key |
| M3 | iOS app, first usable version | Pairing (QR), host and session lists, session timeline (Markdown, tool rows, diffs), approvals, stop, composer (text), resume, app lock | Daily use of Claude sessions from the iPhone |
| M4 | Local path | TCP listener and Bonjour with discovery tags in the daemon; discovery and connection in `DenreiKit` and the app; pairing over it | The app pairs and works over Personal Hotspot and a shared Wi-Fi, with no server involved |
| M5 | Mac app and push gateway | denrei for Mac (menu bar, bundled daemon, login item, push registration, pairing and devices windows, CLI install). The gateway Worker. Push addresses and signed requests in `denrei-proto` and `DenreiKit` | The Mac app runs the daemon and receives sealed pushes from the device through the gateway |
| M6 | Internet path | WebRTC data channels with STUN through `denrei-rtc` (str0m), in the daemon and, as a static library, in the app; signaling through pushes; pairing over the internet; clear failure reporting. Hardware validation: cellular to home Wi-Fi, a home NAT on each side, an IPv6-only carrier, and the message that suggests Personal Hotspot when no path works | From a cellular network, the iPhone connects to a Mac on another network when the networks allow it, and says so when they don't |
| M7 | Codex | Codex plugin, `Interrupt`, sandbox detection, delivery path decision ([Q3](../open-questions.md)) | Same as M3 for Codex (TUI and desktop app) |
| M8 | Notifications | Alerts through the gateway, Notification Service Extension, actions (Allow, Deny, Reply, Stop) as sealed pushes, Content Extension, preferences | Approvals answered from the lock screen |
| M9 | Launching | Candidates, `claude --bg` and `codex exec` launches with binding, worktrees, limits, End | New sessions started from the phone |
| M10 | Images and voice | Attachments (upload, file references, auto-allowed reads), images from the agent, voice input with vocabulary, reading replies aloud, hands-free mode | — |
| M11 | Live Activities and share extension | Live Activities with push updates and buttons, a widget, the share extension | — |
| M12 | Hardening and release | Quint models of the session lifecycle and of the record layer, and ProVerif models of the protocol, written and checked, and Kani proofs of the parsers ([docs/model](../model/README.md)), crypto review ([Q11](../open-questions.md)), channel resumption, port mapping for the internet path ([Q15](../open-questions.md)), fuzzing of the hook input parsing, release packaging (notarized Mac app, App Store build, the project's gateway) | 1.0 |

The order puts the riskiest parts first: hook behavior (M1), then the crypto (M2), then the app and the paths that reach it (M3 to M6). Notifications come before launching, because answering approvals away from the Mac matters more than starting new sessions from the phone.
