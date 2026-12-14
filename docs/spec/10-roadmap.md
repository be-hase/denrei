# 10. Roadmap

Each milestone ends with something usable end to end, and with the hook behavior it relies on checked against the current Claude Code and Codex versions.

| # | Milestone | Contents | Done when |
| --- | --- | --- | --- |
| M0 | Design | This specification, ADRs, open questions | Reviewed |
| M1 | Host core (Claude) | `rca` binary: daemon, hook client, local control socket, SQLite store, AttachedSessions, Mirror, EventLog. Claude Code plugin. A development client (`rca dev-client`) that speaks the application protocol over the local socket, standing in for the phone | A Claude session can be rc on, mirrored, instructed, approved and stopped from `rca dev-client` |
| M2 | Relay and pairing | Cloudflare Worker and `HostRoom`. Handshake, records and sealed messages in `rca-proto` and `RCAKit`, with shared test vectors. `rca pair` | `rca dev-client` works over the relay with a paired key |
| M3 | iOS app, first usable version | Pairing (QR), host and session lists, session timeline (Markdown, tool rows, diffs), approvals, stop, composer (text), resume, app lock | Daily use of Claude sessions from the iPhone |
| M4 | Codex | Codex plugin, `Interrupt`, sandbox detection, delivery path decision ([Q3](../open-questions.md)) | Same as M3 for Codex (TUI and desktop app) |
| M5 | Notifications | Push through the relay, Notification Service Extension, actions (Allow, Deny, Reply, Stop), Content Extension, preferences | Approvals answered from the lock screen |
| M6 | Launching | Candidates, `claude --bg` and `codex exec` launches with binding, worktrees, limits, End | New sessions started from the phone |
| M7 | Images and voice | Attachments (upload, file references, auto-allowed reads), images from the agent, voice input with vocabulary, reading replies aloud, hands-free mode | — |
| M8 | Live Activities and share extension | Live Activities with push updates and buttons, a widget, the share extension | — |
| M9 | Direct path | WebRTC data channel with channel migration | Traffic goes direct when possible, with fallback to the relay |
| M10 | Hardening | Quint model written and checked, crypto review ([Q11](../open-questions.md)), fuzzing of the hook input parsing, release packaging (signed and notarized binary, Homebrew tap) | 1.0 |

The order puts the riskiest parts first: hook behavior (M1), then the crypto and relay (M2), then the app. Notifications come before launching, because approvals away from the app are the most valuable remote feature.
