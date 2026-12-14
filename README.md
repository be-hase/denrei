# rca

Remote control for **Claude Code** and **Codex** from your iPhone. Your iPhone talks to your Mac directly; no server carries your conversations, and notifications are end-to-end encrypted.

> **Status: early development.** The host core for Claude Code (milestone M1) works: the daemon, the hook client, the Claude Code plugin and a terminal client that stands in for the phone. The end-to-end channel and pairing (M2) work, from that terminal client and from the Swift package `RCAKit`. A first version of the iOS app (M3) pairs, lists sessions, shows their timeline, answers approvals, stops turns and sends instructions. The code still connects through a relay; the design has since moved to direct connections only, which come next (M4 to M6): the local path, the Mac app with the push gateway, and the internet path. Devices paired with the current code will need to pair again then. The design is in [docs/spec/](docs/spec/), the plan in [docs/spec/10-roadmap.md](docs/spec/10-roadmap.md).

## What it does

You start a Claude Code or Codex session in your terminal or desktop app as usual. When you leave your desk, you turn on remote control for that session. From the native rca iPhone app you can then:

- Follow the conversation: the agent's replies, the tools it runs, and the diffs it makes
- Send the next instruction by typing, by voice, or with pasted images and screenshots
- Approve or deny tool calls from the app, from a notification, or from the lock screen
- Stop the current turn
- Start a new session in one of your recent project directories

When you are back at your desk, you just type in the terminal and the session is yours again.

## Why another remote control

Claude Code and Codex both have official remote control features. Some environments can't use them: an organization may turn them off, or they may not be offered for the way you sign in. rca keeps everything between your own devices:

- **RCA for Mac**, a menu bar app that runs a small daemon (Rust)
- **The rca iOS app**
- A direct connection between them: on the same network (your iPhone's Personal Hotspot or a shared Wi-Fi), or over the internet with WebRTC when the networks allow it

There is no relay. The only server involved is a small push gateway that sends notifications and helps the two sides find each other over the internet. It sees no content: notifications are end-to-end encrypted (Live Activities show only a minimal status), and the conversation itself never goes through it. When a network blocks direct connections, rca doesn't fall back to a server; join your Mac to your iPhone's Personal Hotspot instead.

## How it works, in one paragraph

rca doesn't run the agents itself. It hooks into the sessions you already run, through Claude Code and Codex plugins that register hooks. The hooks call the local daemon. While the daemon waits for your phone, it holds back the agent's `Stop` hook and its permission hooks. That is how an instruction or an approval from the phone gets into the running conversation. The daemon and the app talk over an end-to-end encrypted channel, directly: over TCP on the same network, or over a WebRTC data channel set up through push notifications. See [docs/spec/00-overview.md](docs/spec/00-overview.md).

## Trying the host core

Requires Rust (see `mise.toml`) and Claude Code.

```sh
cd daemon && cargo build --release && cd ..
export PATH="$PWD/daemon/target/release:$PATH"

rca daemon                                   # terminal 1
rca dev-client                               # terminal 2: stands in for the phone
claude --plugin-dir plugins/claude           # terminal 3, then type /rca:on
```

After `/rca:on`, the session waits for instructions from `rca dev-client`. Type an instruction there, answer approvals with `/allow` or `/deny`, stop a turn with `/stop`, and disconnect with `/off`. At the PC, press Esc to leave the wait and type as usual. `rca status` and `rca doctor` show what is going on.

The plugin can also be installed from this repository's marketplace: `claude plugin marketplace add be-hase/rca`, then `claude plugin install rca@rca`.

## Repository map

| Path | Contents |
| --- | --- |
| [docs/spec/](docs/spec/) | Design specification |
| [docs/adr/](docs/adr/) | Architecture decision records |
| [daemon/](daemon/) | Rust workspace: the `rca` binary (daemon, hook client, CLI) and the protocol crate |
| [plugins/claude/](plugins/claude/), `plugins/codex/` | Claude Code and Codex (planned) plugins (hooks, `/rca:on`, `$rca:on`) |
| `relay/` | Relay used by the current code; replaced by the direct paths and `gateway/` (M4 to M6) |
| `gateway/`, `mac/` | Push gateway (Cloudflare Worker) and RCA for Mac (planned) |
| `ios/` | iOS app (`RCA`), the protocol package `RCAKit`; notification and share extensions and the Live Activity widget are planned |
| `protocol/` | Wire format schemas and cross-language test vectors (planned) |
| `formal/` | Formal model of the session lifecycle (planned) |
