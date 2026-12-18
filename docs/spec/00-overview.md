# 00. Overview

Related ADRs: [0001](../adr/0001-attach-via-hooks.md), [0002](../adr/0002-native-ios-app.md), [0003](../adr/0003-rust-host.md), [0005](../adr/0005-p256-identities-and-e2e.md), [0009](../adr/0009-direct-connections-only.md), [0010](../adr/0010-mac-app-runs-the-daemon.md), [0011](../adr/0011-official-builds-and-push-gateway.md)

## Purpose

Let one person control the Claude Code and Codex sessions on **their own Mac** from **their own iPhone or iPad**. The conversation goes only directly between the two, never through a server. Notifications go through Apple, end-to-end encrypted.

- Turn on remote control for a session running in the terminal or desktop app (rc on). Keep it running as usual, and follow and steer it from the phone while away
- Answer the agent's permission requests from the phone
- Stop the current turn from the phone
- Start a new session on the Mac from the phone
- Native features: a chat UI with diffs, images, voice input, notifications you can act on, Live Activities and a share extension

## Scope

### In scope (v1)

- macOS hosts (Apple silicon and Intel)
- Claude Code (terminal and Claude Desktop) and Codex (terminal TUI and desktop app), attached through plugin hooks
- iOS and iPadOS 26 or later
- One owner per host. The owner may pair several devices (iPhone and iPad), and one device may pair with several hosts
- Direct connections only: on the same network (Personal Hotspot or Wi-Fi), or over the internet with a WebRTC data channel when the networks allow it. No relay, no TURN ([ADR-0009](../adr/0009-direct-connections-only.md))
- denrei for Mac, a menu bar app that runs the daemon and receives pushes ([ADR-0010](../adr/0010-mac-app-runs-the-daemon.md))
- Official builds of the iOS app and the Mac app, and a push gateway run by the project that carries pushes but no content. Building the apps and running the gateway yourself stays possible ([ADR-0011](../adr/0011-official-builds-and-push-gateway.md))

### Out of scope (v1)

- The daemon running agents itself through the Agent SDK or Codex SDK ([ADR-0001](../adr/0001-attach-via-hooks.md))
- Terminal emulation and screen sharing
- Linux and Windows hosts. The core avoids macOS-only APIs where it can, so Linux can be added later
- Android
- Sharing one host with other people
- Any server that carries conversation content, including TURN. Networks that block direct connections are not supported; Personal Hotspot works around them
- Turning on remote control for an existing PC session from the phone. rc on is done on the PC. Sessions the phone launches are connected from the start
- Showing sessions that are not rc on, even read-only. Nothing about them leaves the Mac

## Glossary

| Term | Meaning |
| --- | --- |
| host | The Mac where the agents run |
| daemon | `denrei daemon`, the long-running process on the host, run by the Mac app. It connects agent hooks and devices |
| Mac app | denrei for Mac, the menu bar app. It runs the daemon, receives pushes for it and shows pairing and status |
| hook client | `denrei hook <event>`, started by the agent's plugin for each hook. It talks to the daemon over the local control socket |
| device | A paired iPhone or iPad running the denrei app |
| gateway | The push gateway, a Cloudflare Worker that holds the APNs key and forwards signed pushes to APNs. It carries signaling and notifications, never channel content |
| path | How a channel reaches the Mac: local (TCP on the same network) or internet (WebRTC data channel) |
| channel | An end-to-end encrypted, authenticated byte stream between one device and the daemon. It runs over either path |
| session | One agent conversation: a Claude `session_id` or a Codex thread ID |
| rc on / rc off | Whether a session is connected to the devices. While it's on, the daemon mirrors the session and accepts instructions, approvals and stops from devices |
| turn | One run of the agent in response to one input |
| approval | A permission request from the agent (`PermissionRequest` hook) shown on the device |
| launch | A session the daemon starts on the host because a device asked for it |
| event log | The daemon's per-session, append-only record of what happened. Devices resume from it by sequence number |

## Components and connections

```
 iPhone / iPad (denrei app + extensions)
   │  ▲  end-to-end encrypted channel (P-256 identities, AES-256-GCM)
   │  │
   │  ├── local: TCP on the same network, found with Bonjour ────────────────────▶ daemon
   │  └── internet: WebRTC data channel (ICE with STUN, no TURN) ──────────────────▶ daemon
   │
   │  pushes only (sealed signaling and notifications):
   │  device ⇄ push gateway ⇄ APNs ⇄ Mac app / iPhone app
   ▼
 Mac (host)
   denrei for Mac (menu bar) ── runs ──▶ denrei daemon ── SQLite (sessions, event log, approvals, devices)
     ▲  local control socket (peer uid checked)
     │  denrei hook <event>
   Claude Code / Codex plugins (hooks) in the terminal, Claude Desktop, the Codex desktop app,
   or sessions launched by the daemon (claude --bg / codex exec)
```

Data flow, briefly:

1. On the Mac, the user types `/denrei:on` (Claude) or `$denrei:on` (Codex). The hook tells the daemon, and the session appears on the phone.
2. The hooks report prompts, tool calls, approvals and final replies. The daemon appends them to the session's event log and streams them to connected devices. It also sends a push when something needs attention.
3. When the agent finishes a turn, its `Stop` hook waits in the daemon. An instruction from the phone is returned to the agent as the hook's result, and the agent continues with it.
4. A `PermissionRequest` hook waits in the daemon while the phone shows the request. The answer is returned as the hook's decision.
5. Typing in the terminal ends any wait at once, and the session continues at the PC.

## Document map

| File | Contents |
| --- | --- |
| [01-architecture](01-architecture.md) | Components, data flows, persistence, repository layout |
| [02-agent-adapters](02-agent-adapters.md) | How the Claude Code and Codex hooks are used; launching; attachments |
| [03-session-lifecycle](03-session-lifecycle.md) | State machines for sessions, turns, instructions and approvals |
| [04-transport](04-transport.md) | Local and internet paths, signaling, the push gateway, connection lifecycle |
| [05-protocol](05-protocol.md) | Wire format and application messages |
| [06-security](06-security.md) | Keys, pairing, encryption, threat model |
| [07-ios-app](07-ios-app.md) | App targets, screens, input (images, voice), rendering |
| [08-notifications](08-notifications.md) | APNs, actionable notifications, Live Activities |
| [09-setup-and-operations](09-setup-and-operations.md) | Installing, deploying, pairing, operating |
| [10-roadmap](10-roadmap.md) | Milestones |
| [open-questions](../open-questions.md) | Unresolved questions |
