# denrei

Remote control for Claude Code and Codex from your iPhone. Your iPhone talks to your Mac directly; no server carries your conversations, and notifications are end-to-end encrypted.

> **Status: pre-release.** Milestones M1 to M11 are built and tested end to end on one machine: the daemon, the hook clients and plugins for Claude Code and Codex, the iOS app, denrei for Mac and the push gateway. The app pairs and connects over the local path (Bonjour and TCP) and over the internet (WebRTC with STUN), and moves between them without losing its channel. It answers approvals from the lock screen, launches new sessions, sends images and voice, and shows Live Activities. M12 (hardening and release) has its model, crypto review, fuzzing, channel resumption and port mapping in place. Development builds are signed and run on a real iPhone, which pairs with the Mac over the internet through a deployed sandbox gateway. There are no official builds yet: the release still needs the production gateway, the App Store and notarized builds, and wider testing on real devices and networks. The design is in [docs/spec/](docs/spec/), the plan in [docs/spec/10-roadmap.md](docs/spec/10-roadmap.md).

## What it does

You start a Claude Code or Codex session in your terminal or desktop app as usual. When you leave your desk, you turn on remote control for that session. From the native denrei iPhone app you can then:

- Follow the conversation: the agent's replies, the tools it runs, and the diffs it makes
- Send the next instruction by typing, by voice, or with pasted images and screenshots
- Approve or deny tool calls from the app, from a notification, or from the lock screen
- Stop the current turn
- Start a new session in one of your recent project directories

Back at your desk, press Esc in the terminal to leave the wait and type as usual; the session continues there.

## Background

Claude Code and Codex both have official remote control features. Some environments can't use them: an organization may turn them off, or they may not be offered for the way you sign in. denrei keeps the conversation between your own devices:

- denrei for Mac, a menu bar app that runs a small daemon (Rust)
- The denrei iOS app
- A direct connection between them: on the same network (your iPhone's Personal Hotspot or a shared Wi-Fi), or over the internet with WebRTC when the networks allow it

There is no relay. The only server involved is a small push gateway that sends notifications and helps the two sides find each other over the internet. It sees no content: notifications are end-to-end encrypted (Live Activities show only a minimal status), and the conversation itself never goes through it. When a network blocks direct connections, denrei doesn't fall back to a server; join your Mac to your iPhone's Personal Hotspot instead.

## How it works

denrei doesn't run the agents itself. It hooks into the sessions you already run, through Claude Code and Codex plugins that register hooks. The hooks call the local daemon. While the daemon waits for your phone, it holds the agent's `Stop` hook, to return an instruction from the phone as the hook's result, and its permission hooks, to return your answer to an approval. The daemon and the app talk over an end-to-end encrypted channel, directly: over TCP on the same network, or over a WebRTC data channel set up through push notifications. See [docs/spec/00-overview.md](docs/spec/00-overview.md).

## Trying the host core

Requires Rust (see `mise.toml`) and Claude Code.

```sh
cd daemon && cargo build --release && cd ..
export PATH="$PWD/daemon/target/release:$PATH"

denrei daemon                                # terminal 1
denrei dev-client                            # terminal 2: stands in for the phone
claude --plugin-dir plugins/claude           # terminal 3, then type /denrei:on
```

After `/denrei:on`, the session waits for instructions from `denrei dev-client`. Type an instruction there, answer approvals with `/allow` or `/deny`, stop a turn with `/stop`, and disconnect with `/off`. At the PC, press Esc to leave the wait and type as usual. `denrei status` shows the daemon's state and its sessions; `denrei doctor` checks the installation.

The plugin can also be installed from this repository's marketplace: `claude plugin marketplace add be-hase/denrei`, then `claude plugin install denrei@denrei`.

## Repository map

| Path | Contents |
| --- | --- |
| [docs/spec/](docs/spec/) | Design specification |
| [docs/adr/](docs/adr/) | Architecture decision records |
| [daemon/](daemon/) | Rust workspace: the `denrei` binary (daemon, hook client, CLI) and the protocol crate |
| [plugins/claude/](plugins/claude/), [plugins/codex/](plugins/codex/) | Claude Code and Codex plugins (hooks, `/denrei:on`, `$denrei:on`) |
| [gateway/](gateway/) | Push gateway (Cloudflare Worker, deployed with the `cf` CLI) |
| [mac/](mac/) | denrei for Mac: the menu bar app that bundles and runs the daemon |
| [ios/](ios/) | iOS app (`Denrei`) with its extensions, and the protocol package `DenreiKit` |
| [protocol/](protocol/) | Cross-language test vectors and the fingerprint word list |
| [docs/model/](docs/model/) | Formal models: the session lifecycle and the record layer (Quint), the cryptographic protocol (ProVerif) |

## License

denrei is licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the [MIT License](LICENSE-MIT), at your option. The code in `daemon/vendor/` keeps the license of its own project, given in its directory.

Unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in denrei, as defined in the Apache-2.0 license, is dual licensed as above, without any additional terms or conditions.
