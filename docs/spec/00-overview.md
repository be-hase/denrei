# 00. Overview

Related ADRs: [0001](../adr/0001-attach-via-hooks.md), [0002](../adr/0002-native-ios-app.md), [0003](../adr/0003-rust-host.md), [0005](../adr/0005-p256-identities-and-e2e.md), [0009](../adr/0009-direct-connections-only.md), [0010](../adr/0010-mac-app-runs-the-daemon.md), [0011](../adr/0011-official-builds-and-push-gateway.md)

## Purpose

Let one person control the Claude Code and Codex sessions on **their own Mac** from **their own iPhone or iPad**. The conversation goes only directly between the two, never through a server. Notifications go through a push gateway and Apple's push service (APNs), end-to-end encrypted; only Live Activities carry a minimal plaintext status ([ADR-0008](../adr/0008-minimal-live-activity-content.md)).

- Turn on remote control (rc on) for a session running in the terminal or desktop app. Keep it running as usual, and follow and steer it from the phone while away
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
- Official builds of the iOS app and the Mac app, and a push gateway run by the project that carries pushes sealed for the receiving device, so it can't read them (Live Activities are the exception: they carry a minimal plaintext status). Building the apps and running the gateway yourself stays possible ([ADR-0011](../adr/0011-official-builds-and-push-gateway.md)). denrei for Mac is released; the iOS app isn't on the App Store, so it is built yourself ([09](09-setup-and-operations.md#building-it-yourself))

### Out of scope (v1)

- The daemon running agents itself through the Agent SDK or Codex SDK ([ADR-0001](../adr/0001-attach-via-hooks.md))
- Terminal emulation and screen sharing
- Linux and Windows hosts. The core avoids macOS-only APIs where it can, so Linux can be added later
- Android
- Sharing one host with other people
- Any server that carries conversation content, including TURN. Networks that block direct connections are not supported; Personal Hotspot works around them
- Turning on remote control for an existing PC session from the phone: an idle session has no waiting hook to deliver to ([Q2](../open-questions.md#q2-turning-on-rc-from-a-device)). rc on is done at the PC. Sessions the phone launches are connected from the start
- Showing sessions that were never rc on, even read-only. Nothing about them leaves the Mac. A session turned off stays on devices with the history mirrored while it was on, until it is purged, but its later turns aren't mirrored

## Glossary

| Term | Meaning |
| --- | --- |
| host | The Mac where the agents run |
| daemon | `denrei daemon`, the long-running process on the host, run by the Mac app. It connects agent hooks and devices |
| Mac app | denrei for Mac, the menu bar app. It runs the daemon, receives pushes for it and shows pairing and status |
| plugin | The denrei plugin of Claude Code or Codex. It registers the hooks and the `on`, `off` and `status` commands |
| hook client | `denrei hook <event>`, started by the agent's plugin for each hook. It talks to the daemon over the local control socket |
| device | A paired iPhone or iPad running the denrei app |
| gateway | The push gateway, a Cloudflare Worker that holds the APNs key and forwards signed pushes to APNs. It carries signaling and notifications, never channel content ([04](04-transport.md#push-gateway)) |
| pairing | Making a device known to a host: the device scans the host's QR code (or opens its link), and the owner compares six words on both and confirms on the Mac ([06](06-security.md#pairing)) |
| binding | The gateway's signature that ties an APNs token to an app's identity key, issued once the app has answered a challenge push to that token ([04](04-transport.md#bindings)) |
| push address | What a recipient issues so that one peer can push to it: its binding, the peer's public key, a generation and an expiry, signed by the recipient ([04](04-transport.md#push-addresses)) |
| sealed message | A one-shot message encrypted with HPKE to the recipient's box key and signed by the sender. Pushes carry them ([06](06-security.md#sealed-messages)) |
| path | How a channel reaches the Mac: local (TCP on the same network) or internet (WebRTC data channel) |
| channel | An end-to-end encrypted, authenticated byte stream between one device and the daemon. It runs over either path |
| session | One agent conversation: a Claude `session_id` or a Codex thread ID |
| rc on / rc off | Whether a session is connected to the devices. While it's on, the daemon mirrors the session and accepts instructions, approvals and stops from devices |
| turn | One run of the agent in response to one input |
| instruction | What the user sends to an agent from a device. It waits in the session's queue until the agent's `Stop` hook takes it |
| stop | A device's request to end the current turn |
| approval | A permission request from the agent (`PermissionRequest` hook) shown on the device |
| launch | A session the daemon starts on the host because a device asked for it |
| attachment | An image a device uploads to the daemon. The agent reads it as a file, by path ([ADR-0006](../adr/0006-attachments-as-files.md)) |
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
   │  device or daemon ──▶ push gateway ──▶ APNs ──▶ Mac app (for the daemon) or iOS app
   ▼
 Mac (host)
   denrei for Mac (menu bar) ── runs ──▶ denrei daemon ── SQLite (sessions, event log, approvals, devices)
     ▲  local control socket (peer uid checked; pairing only from the Mac app when it is team-signed)
     │  denrei hook <event>
   Claude Code / Codex plugins (hooks) in the terminal, Claude Desktop, the Codex desktop app,
   or sessions launched by the daemon (claude --bg / codex exec)
```

Data flow, briefly:

1. On the Mac, the user types `/denrei:on` (Claude) or `$denrei:on` (Codex). The hook tells the daemon, and the session appears on the phone.
2. The hooks report prompts, tool calls, approvals and final replies. The daemon appends them to the session's event log and streams them to connected devices. It also sends a push when something needs attention.
3. When the agent finishes a turn, its `Stop` hook waits in the daemon. An instruction from the phone is returned to the agent as the hook's result, and the agent continues with it.
4. A `PermissionRequest` hook waits in the daemon while the phone shows the request. The answer is returned as the hook's decision.
5. Pressing Esc in the terminal ends the wait, and the session continues at the PC.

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
| [10-roadmap](10-roadmap.md) | Milestones, and where each one stands |
| [open-questions](../open-questions.md) | Open and resolved questions, and the agent behavior checked against real builds |
| [ADRs](../adr/README.md) | Architecture decision records |
| [Formal models](../model/README.md) | The session lifecycle and the record layer (Quint), the cryptographic protocol (ProVerif), bounded proofs of the parsers (Kani) |
