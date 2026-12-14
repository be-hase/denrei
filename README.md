# rca

Remote control for **Claude Code** and **Codex** from your iPhone. Self-hosted and end-to-end encrypted.

> **Status: design phase.** Nothing here runs yet. The design is in [docs/spec/](docs/spec/).

## What it does

You start a Claude Code or Codex session in your terminal or desktop app as usual. When you leave your desk, you turn on remote control for that session. From the native rca iPhone app you can then:

- Follow the conversation: the agent's replies, the tools it runs, and the diffs it makes
- Send the next instruction by typing, by voice, or with pasted images and screenshots
- Approve or deny tool calls from the app, from a notification, or from the lock screen
- Stop the current turn
- Start a new session in one of your recent project directories

When you are back at your desk, you just type in the terminal and the session is yours again.

## Why another remote control

Claude Code and Codex both have official remote control features. Some environments can't use them: an organization may turn them off, or they may not be offered for the way you sign in. rca uses no service of its own. You run every part of it on your own accounts:

- A small daemon on your Mac (Rust)
- A relay on your own Cloudflare account (Worker and Durable Object). It only forwards encrypted bytes and sends push notifications
- The iOS app, which you build and sign with your own Apple Developer account

The relay, Cloudflare and Apple can't read your conversations.

## How it works, in one paragraph

rca doesn't run the agents itself. It hooks into the sessions you already run, through Claude Code and Codex plugins that register hooks. The hooks call a local daemon. While the daemon waits for your phone, it holds back the agent's `Stop` hook and its permission hooks. That is how an instruction or an approval from the phone gets into the running conversation. The daemon and the app talk over an end-to-end encrypted channel. That channel goes through the relay, and later also directly over WebRTC when the network allows it. See [docs/spec/00-overview.md](docs/spec/00-overview.md).

## Repository map (planned)

| Path | Contents |
| --- | --- |
| [docs/spec/](docs/spec/) | Design specification |
| [docs/adr/](docs/adr/) | Architecture decision records |
| `daemon/` | Rust workspace: the `rca` binary (daemon, hook client, CLI) and the protocol crate |
| `plugins/claude/`, `plugins/codex/` | Claude Code and Codex plugins (hooks, `/rca:on`, `$rca:on`) |
| `relay/` | Cloudflare Worker and Durable Object |
| `ios/` | iOS app, notification and share extensions, Live Activity widget |
| `protocol/` | Wire format schemas and cross-language test vectors |
| `formal/` | Formal model of the session lifecycle |
