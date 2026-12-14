# 00. Overview

Related ADRs: [0001](../adr/0001-attach-via-hooks.md), [0002](../adr/0002-native-ios-app.md), [0003](../adr/0003-rust-host.md), [0004](../adr/0004-relay-first-transport.md), [0005](../adr/0005-p256-identities-and-e2e.md)

## Purpose

Let one person control the Claude Code and Codex sessions on **their own Mac** from **their own iPhone or iPad**, without any third-party service that can read the content.

- Turn on remote control for a session running in the terminal or desktop app (rc on). Keep it running as usual, and follow and steer it from the phone while away
- Answer the agent's permission requests from the phone
- Stop the current turn from the phone
- Start a new session on the Mac from the phone
- Use what a native app does well: a chat UI with diffs, images, voice input, notifications you can act on, Live Activities and a share extension

## Scope

### In scope (v1)

- macOS hosts (Apple silicon and Intel)
- Claude Code (terminal and Claude Desktop) and Codex (terminal TUI and desktop app), attached through plugin hooks
- iOS and iPadOS 26 or later
- One owner per host. The owner may pair several devices (iPhone and iPad), and one device may pair with several hosts
- A relay deployed by the owner on their own Cloudflare account (Workers and Durable Objects), which also sends push notifications through APNs with the owner's APNs key. The project runs no shared service
- A direct WebRTC data channel when the network allows it (a later milestone, see [10-roadmap](10-roadmap.md))

### Out of scope (v1)

- The daemon running agents itself through the Agent SDK or Codex SDK ([ADR-0001](../adr/0001-attach-via-hooks.md))
- Terminal emulation and screen sharing
- Linux and Windows hosts. The core avoids macOS-only APIs where it can, so Linux can be added later
- Android
- Sharing one host with other people
- App Store distribution, and any shared relay or push service. Each owner deploys their own relay and builds the app with their own Apple Developer account (TestFlight is fine for their own devices)
- Turning on remote control for an existing PC session from the phone. rc on is done on the PC. Sessions the phone launches are connected from the start
- Showing sessions that are not rc on, even read-only. Nothing about them leaves the Mac

## Glossary

| Term | Meaning |
| --- | --- |
| host | The Mac where the agents run |
| daemon | `rca daemon`, the long-running process on the host. It relays between agent hooks and devices |
| hook client | `rca hook <event>`, started by the agent's plugin for each hook. It talks to the daemon over the local control socket |
| device | A paired iPhone or iPad running the rca app |
| relay | The owner's Cloudflare Worker and its Durable Objects. It forwards encrypted frames, helps with pairing and sends pushes |
| channel | An end-to-end encrypted, authenticated byte stream between one device and the daemon. It runs over the relay or over WebRTC |
| session | One agent conversation: a Claude `session_id` or a Codex thread ID |
| rc on / rc off | Whether a session is connected to the devices. While it's on, the daemon mirrors the session and accepts instructions, approvals and stops from devices |
| turn | One run of the agent in response to one input |
| approval | A permission request from the agent (`PermissionRequest` hook) shown on the device |
| launch | A session the daemon starts on the host because a device asked for it |
| event log | The daemon's per-session, append-only record of what happened. Devices resume from it by sequence number |

## Big picture

```
 iPhone / iPad (rca app + extensions)
   │  ▲  end-to-end encrypted channel (P-256 identities, AES-256-GCM)
   │  │
   │  ├── via relay: WebSocket ─▶ Cloudflare Worker ─▶ Durable Object "HostRoom" ◀─ WebSocket ── daemon
   │  └── direct: WebRTC data channel (when ICE succeeds) ─────────────────────────────────────▶ daemon
   │
   │  APNs ◀── relay push gateway ◀── daemon (sealed payloads, decrypted on the device)
   ▼
 Mac (host)
   rca daemon (launchd) ── SQLite (sessions, event log, approvals, devices)
     ▲  local control socket (peer uid checked)
     │  rca hook <event>
   Claude Code / Codex plugins (hooks) in the terminal, Claude Desktop, the Codex desktop app,
   or sessions launched by the daemon (claude --bg / codex exec)
```

Data flow, briefly:

1. On the Mac, the user types `/rca:on` (Claude) or `$rca:on` (Codex). The hook tells the daemon, and the session appears on the phone.
2. The hooks report prompts, tool calls, approvals and final replies. The daemon appends them to the session's event log and streams them to connected devices. It also sends a push when something needs attention.
3. When the agent finishes a turn, its `Stop` hook waits in the daemon. An instruction from the phone is returned to the agent as the hook's result, and the agent continues with it.
4. A `PermissionRequest` hook waits in the daemon while the phone shows the request. The answer is returned as the hook's decision.
5. Typing in the terminal ends any wait at once, so the user is back in control.

## Document map

| File | Contents |
| --- | --- |
| [01-architecture](01-architecture.md) | Components, data flows, persistence, repository layout |
| [02-agent-adapters](02-agent-adapters.md) | How the Claude Code and Codex hooks are used; launching; attachments |
| [03-session-lifecycle](03-session-lifecycle.md) | State machines for sessions, turns, instructions and approvals |
| [04-transport](04-transport.md) | Relay, connection lifecycle, WebRTC upgrade, resume |
| [05-protocol](05-protocol.md) | Wire format and application messages |
| [06-security](06-security.md) | Keys, pairing, encryption, threat model |
| [07-ios-app](07-ios-app.md) | App targets, screens, input (images, voice), rendering |
| [08-notifications](08-notifications.md) | APNs, actionable notifications, Live Activities |
| [09-setup-and-operations](09-setup-and-operations.md) | Installing, deploying, pairing, operating |
| [10-roadmap](10-roadmap.md) | Milestones |
| [open-questions](../open-questions.md) | Unresolved questions |
