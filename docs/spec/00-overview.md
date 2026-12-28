# 00. Overview

Related ADRs: [0002](../adr/0002-native-ios-app.md), [0003](../adr/0003-rust-host.md), [0005](../adr/0005-p256-identities-and-e2e.md), [0009](../adr/0009-direct-connections-only.md), [0010](../adr/0010-mac-app-runs-the-daemon.md), [0011](../adr/0011-official-builds-and-push-gateway.md), [0017](../adr/0017-signaling-through-a-relay.md), [0018](../adr/0018-reaching-a-mac-through-another-mac.md), [0024](../adr/0024-the-daemon-runs-device-sessions.md), [0025](../adr/0025-no-agent-plugins.md), [0031](../adr/0031-an-android-app-on-a-rust-core.md)

## Purpose

Let one person control the Claude Code and Codex sessions on **their own Mac** from **their own iPhone, iPad or Android device**. The conversation goes only directly between the two, never through a server. Over the internet, a gateway the Mac stays connected to relays the few sealed messages that set up a connection; it can't read them ([ADR-0017](../adr/0017-signaling-through-a-relay.md)). The app connects again when it comes back, usually within a few seconds ([ADR-0019](../adr/0019-letting-connections-go-in-the-background.md)). While it is away, a Mac can notify an iPhone or iPad that work waits for the user, with words only the device can read ([ADR-0034](../adr/0034-notifications-when-work-waits-for-the-user.md)).

- Start a session on the Mac from the phone, or resume a conversation begun at the Mac, and follow and steer it from the phone
- Go on with the same conversation at the Mac, and back on the phone, as often as wanted
- Answer the agent's permission requests from the phone
- Stop the current turn from the phone
- Native features: a chat UI with diffs, images, voice input, a widget that counts the sessions that need you, and a share extension

## Scope

### In scope (v1)

- macOS hosts (Apple silicon and Intel)
- Claude Code and Codex, run by the daemon for the devices over the agents' own protocols ([ADR-0024](../adr/0024-the-daemon-runs-device-sessions.md))
- iOS and iPadOS 26 or later, and Android 10 or later ([ADR-0031](../adr/0031-an-android-app-on-a-rust-core.md))
- One owner per host. The owner may pair several devices, and one device may pair with several hosts
- Direct connections: on the same network (Personal Hotspot or Wi-Fi), or over the internet with a WebRTC data channel when the networks allow it. The channel never goes through a server or TURN ([ADR-0009](../adr/0009-direct-connections-only.md)). A Mac can be set to the local network only ([ADR-0015](../adr/0015-local-network-only.md)), and then be reached from away through another Mac of the owner's on its network, which relays the channel unread ([ADR-0018](../adr/0018-reaching-a-mac-through-another-mac.md))
- Denrei for Mac, a menu bar app that runs the daemon ([ADR-0010](../adr/0010-mac-app-runs-the-daemon.md))
- Official builds of the iOS app and the Mac app, and a gateway run by the project that relays sealed messages, which it can't read, and stores nothing. Building the apps and running the gateway yourself stays possible ([ADR-0011](../adr/0011-official-builds-and-push-gateway.md)). Denrei for Mac is released; the iOS app isn't on the App Store, and the Android app isn't released, so they are built yourself ([08](08-setup-and-operations.md#building-it-yourself))

### Out of scope (v1)

- Terminal emulation and screen sharing
- Linux and Windows hosts. The core avoids macOS-only APIs where it can, so Linux can be added later
- Sharing one host with other people
- Any server that carries conversation content, including TURN. Networks that block direct connections are not supported; Personal Hotspot works around them
- Live Activities, acting from a notification, and notifications on Android
- Following or steering a session while the user runs it in a terminal or a desktop app: it is resumed from the phone, which has the terminal closed for it ([ADR-0025](../adr/0025-no-agent-plugins.md), [ADR-0027](../adr/0027-going-on-with-what-the-mac-has-open.md)). A Codex thread a device started can be open in a terminal at the same time
- Showing what goes on in the Mac's own sessions, even read-only. A device lists the past conversations of a directory by title, and gets the content of the ones it resumes. An ended session stays on devices with its history until it is purged

## Glossary

| Term | Meaning |
| --- | --- |
| host | The Mac where the agents run |
| daemon | `denrei daemon`, the long-running process on the host, run by the Mac app. It runs the devices' sessions and connects them with the devices |
| Mac app | Denrei for Mac, the menu bar app. It runs the daemon and shows pairing and status |
| device | A paired iPhone, iPad or Android device running the Denrei app |
| gateway | A Cloudflare Worker that the daemon keeps a WebSocket open to. It relays devices' sealed messages to the Mac and the Mac's sealed replies back: signaling, pairing over the internet and unpairing, never channel content. It stores nothing ([04](04-transport.md#relay)) |
| pairing | Making a device known to a host: the device scans the host's QR code (or opens its link), and the owner compares six words on both and confirms on the Mac ([06](06-security.md#pairing)) |
| grant | The host's signed permission for one sender key to send to it through the gateway: a paired device's key, or a pairing ticket's ([04](04-transport.md#relay)) |
| sealed message | A one-shot message encrypted with HPKE to the recipient's box key and signed by the sender. The relay carries them ([06](06-security.md#sealed-messages)) |
| path | How a channel reaches the Mac: local (TCP on the same network) or internet (WebRTC data channel) |
| channel | An end-to-end encrypted, authenticated byte stream between one device and the daemon. It runs over either path |
| session | One agent conversation: a Claude `session_id` or a Codex thread ID |
| rc on / rc off | Whether the daemon runs a session for the devices. While it's on, the daemon mirrors the session and accepts instructions, approvals and stops from devices. Off, the session has ended; its conversation can be resumed |
| turn | One run of the agent in response to one input |
| instruction | What the user sends to an agent from a device. It waits in the session's queue until the agent is between turns |
| stop | A device's request to end the current turn |
| approval | A permission request from the agent, shown on the device |
| launch | A session the daemon starts on the host because a device asked for it |
| attachment | An image a device uploads to the daemon. The agent reads it as a file, by path ([ADR-0006](../adr/0006-attachments-as-files.md)) |
| event log | The daemon's per-session, append-only record of what happened. Devices resume from it by sequence number |

## Components and connections

```
 iPhone / iPad / Android (Denrei app)
   │  ▲  end-to-end encrypted channel (P-256 identities, AES-256-GCM)
   │  │
   │  ├── local: TCP on the same network, found with Bonjour ────────────────────▶ daemon
   │  └── internet: WebRTC data channel (ICE with STUN, no TURN) ──────────────────▶ daemon
   │
   │  relay requests only (sealed signaling, pairing and unpairing):
   │  device ──▶ gateway ──▶ WebSocket the daemon keeps open ──▶ daemon, and its reply back
   ▼
 Mac (host)
   Denrei for Mac (menu bar) ── runs ──▶ denrei daemon ── SQLite (sessions, event log, approvals, devices)
     ▲  local control socket (peer uid checked; pairing only from the Mac app when it is team-signed)
     │  the CLI (denrei status, denrei end, denrei resume, …)
     │
   the daemon runs the devices' sessions: Claude Code (claude -p, stream-json on its pipes),
     Codex (a thread on the user's resident app-server)
```

Data flow, briefly:

1. On the phone, the user chooses a directory they use with the agent, and starts a session there or resumes one of its conversations. The daemon runs it, and the session appears on the phone.
2. The agent reports prompts, tool calls, approvals and final replies to the daemon, which appends them to the session's event log and streams them to connected devices.
3. When the agent finishes a turn, the next instruction from the phone starts another. After a while without one, the daemon lets go of the conversation, and the next instruction takes it up again.
4. A permission request waits in the daemon while the phone shows it. The answer is returned to the agent.
5. At the Mac, `denrei resume` or the menu opens the conversation in a terminal. Closed there, it goes on on the phone.

## Document map

| File | Contents |
| --- | --- |
| [01-architecture](01-architecture.md) | Components, data flows, persistence, repository layout |
| [02-agent-adapters](02-agent-adapters.md) | How the daemon runs Claude Code and Codex; launching and resuming; mirroring; attachments |
| [03-session-lifecycle](03-session-lifecycle.md) | State machines for sessions, turns, instructions and approvals |
| [04-transport](04-transport.md) | Local and internet paths, signaling, the relay, connection lifecycle |
| [05-protocol](05-protocol.md) | Wire format and application messages |
| [06-security](06-security.md) | Keys, pairing, encryption, threat model |
| [07-ios-app](07-ios-app.md) | App targets, screens, input (images, voice), the widget, rendering |
| [08-setup-and-operations](08-setup-and-operations.md) | Installing, deploying, pairing, operating |
| [09-roadmap](09-roadmap.md) | Milestones, and where each one stands |
| [10-android-app](10-android-app.md) | The Android app: its parts, and where it differs from the iOS app |
| [open-questions](../open-questions.md) | Open and resolved questions, and the agent behavior checked against real builds |
| [ADRs](../adr/README.md) | Architecture decision records |
| [Formal models](../model/README.md) | The session lifecycle and the record layer (Quint), the cryptographic protocol (ProVerif), bounded proofs of the parsers (Kani) |
