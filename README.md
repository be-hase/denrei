# denrei

Remote control for Claude Code and Codex from your iPhone. Your iPhone talks to your Mac directly; no server carries your conversations.

Website: [denrei.hsbrysk.dev](https://denrei.hsbrysk.dev/) ([privacy policy](https://denrei.hsbrysk.dev/privacy/), [support](https://denrei.hsbrysk.dev/support/))

> **Status: early release.**
>
> - **Released:** denrei for Mac 0.1.1, signed with Developer ID and notarized: `brew install --cask be-hase/tap/denrei`, or the zip from [GitHub Releases](https://github.com/be-hase/denrei/releases). It updates itself. The production gateway is deployed. Neither has the relay described here yet: it is in development.
> - **Coming:** the iPhone app on the App Store. Until then, build the iOS app yourself ([setup](docs/spec/08-setup-and-operations.md#building-it-yourself)).
> - **Tested:** the end-to-end tests run on one machine, and the apps run on a real iPhone and Mac, over the local network and over the internet through a deployed gateway. The relay runs in the end-to-end tests and is yet to be tried on real devices. Wider testing on more devices and networks is still to do ([roadmap](docs/spec/09-roadmap.md)).

## What it does

You start a Claude Code or Codex session in your terminal or desktop app as usual. When you leave your desk, you turn on remote control for that session. From the native denrei iPhone app you can then:

- Follow the conversation: the agent's replies, the tools it runs, and the diffs it makes
- Send the next instruction by typing, by voice, or with pasted images and screenshots
- Approve or deny tool calls; an approval of a turn started at your desk waits for the phone until you are back at the Mac
- See at a glance, in a widget, which sessions need you
- Stop the current turn
- Start a new session in one of your recent project directories

Back at your desk, press Esc in the terminal to leave the wait and type as usual; the session continues there.

## Why

Claude Code and Codex both have official remote control features. Some environments can't use them: an organization may turn them off, or they may not be offered for the way you sign in. denrei keeps the conversation between your own devices, and needs no account of its own.

## How it fits together

| Piece | What it does |
| --- | --- |
| Plugins for Claude Code and Codex | Register hooks that call the local daemon. `/denrei:on` (Claude Code) or `$denrei:on` (Codex) turns remote control on for a session |
| The daemon (`denrei`, Rust) | Holds the agent's `Stop` hook while it waits for your phone, and returns your next instruction as the hook's result. Holds the permission hooks, and returns your answer to an approval. Keeps each session's event log for the phone |
| denrei for Mac | A menu bar app that runs the daemon, and shows pairing and status |
| The denrei iOS app | Pairs with the Mac by QR code, shows the sessions and their approvals, and stays connected in the background while you keep a Mac connected |
| The gateway | A small Cloudflare Worker that the daemon keeps a connection to. It relays the sealed requests that let the two sides find each other over the internet, and stores nothing |

The daemon and the app talk over an end-to-end encrypted channel, directly: over TCP on the same network (your iPhone's Personal Hotspot or a shared Wi-Fi), or over a WebRTC data channel across the internet when the networks allow it, set up through the gateway's relay. denrei doesn't run the agents itself; it hooks into the sessions you already run.

The conversation never goes through the gateway: the relay carries only connection setup, pairing and unpairing, sealed end to end, and a Mac set to the local network only doesn't connect to it at all. There are no push notifications; the app shows what changed when you open it, or while it stays connected. When a network blocks direct connections, denrei doesn't fall back to a server; join your Mac to your iPhone's Personal Hotspot instead. The design is in [docs/spec/](docs/spec/00-overview.md).

## Trying it

### The host side, in a terminal

Requires Rust (see `mise.toml`) and Claude Code. `denrei dev-client` stands in for the phone, so no Apple or Cloudflare account is needed.

```sh
(cd daemon && cargo build --release --features dev-client)

# Then, each in its own terminal at the repository root:
daemon/target/release/denrei daemon                    # terminal 1
daemon/target/release/denrei dev-client                # terminal 2: stands in for the phone
DENREI_BIN="$PWD/daemon/target/release/denrei" claude --plugin-dir plugins/claude   # terminal 3, then type /denrei:on
```

The `dev-client` feature adds `denrei dev-client`; it is for development only, and the checks of the Mac app's release builds refuse a binary that has it. `DENREI_BIN` makes the plugin's hooks use this build, even when another `denrei` is installed ([02-agent-adapters](docs/spec/02-agent-adapters.md#plugins-and-the-hook-launcher)).

After `/denrei:on`, the session waits for instructions from `denrei dev-client`. Type an instruction there, answer approvals with `/allow` or `/deny`, stop a turn with `/stop`, and disconnect with `/off`; `/help` lists the rest. At the PC, press Esc to leave the wait and type as usual. `daemon/target/release/denrei status` shows the daemon's state and its sessions; `daemon/target/release/denrei doctor` checks the installation.

### On your own iPhone and Mac

You need an Apple Developer Program membership and a Cloudflare account. [docs/spec/08-setup-and-operations.md](docs/spec/08-setup-and-operations.md#building-it-yourself) walks through it:

1. Choose bundle IDs.
2. Deploy your own gateway with Cloudflare's `cf` CLI.
3. Put your team, bundle IDs and gateway URLs in `ios/Config/Local.xcconfig` and `mac/Config/Local.xcconfig`.
4. Build and install denrei for Mac and the iOS app with `xcodebuild` and automatic signing.
5. Install the plugins, and pair the iPhone with the Mac.

### Installing denrei for Mac

Install the notarized app with Homebrew, or download the zip from [GitHub Releases](https://github.com/be-hase/denrei/releases) and move the app to Applications:

```sh
brew install --cask be-hase/tap/denrei
```

It updates itself: it checks for updates once a day, and **Check for Updates…** in its menu checks at once. Updates are signed, and the app installs only signed ones ([08-setup-and-operations](docs/spec/08-setup-and-operations.md#updating-denrei-for-mac)). `brew upgrade` replaces the app only while it is older than the newest release. A build of your own has no updater unless you give it your own appcast and key.

### Installing the plugins

From this repository's marketplace:

```sh
claude plugin marketplace add be-hase/denrei
claude plugin install denrei@denrei

codex plugin marketplace add be-hase/denrei
codex plugin add denrei@denrei        # then trust its hooks: at the next TUI start, or with /hooks
```

From a clone, give its path instead (`claude plugin marketplace add ~/src/denrei`, `codex plugin marketplace add ~/src/denrei`), or load the Claude Code plugin for one session with `claude --plugin-dir plugins/claude`. The plugins run the `denrei` binary inside denrei for Mac, or one in `~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin`, `~/.cargo/bin` or on `PATH`.

## Repository map

| Path | Contents |
| --- | --- |
| [docs/spec/](docs/spec/00-overview.md) | Design specification |
| [docs/adr/](docs/adr/README.md) | Architecture decision records |
| [docs/model/](docs/model/README.md) | Formal models: the session lifecycle and the record layer (Quint), the cryptographic protocol (ProVerif), and bounded proofs of the parsers (Kani) |
| [daemon/](daemon/) | Rust workspace: the `denrei` binary (daemon, hook client, CLI), the daemon library `denrei-daemon`, the protocol crate `denrei-proto`, and `denrei-rtc`, the internet path that the iOS app links too |
| [plugins/claude/](plugins/claude/), [plugins/codex/](plugins/codex/) | Claude Code and Codex plugins (hooks, `/denrei:on`, `$denrei:on`), listed by `.claude-plugin/marketplace.json` and `.agents/plugins/marketplace.json` |
| [mac/](mac/README.md) | denrei for Mac: the menu bar app that bundles and runs the daemon |
| [ios/](ios/) | iOS app (`Denrei`) with its extensions, the protocol package [`DenreiKit`](ios/DenreiKit/README.md), and the [App Store record](ios/AppStore/README.md) |
| [gateway/](gateway/README.md) | The gateway and its relay (Cloudflare Worker, deployed with the `cf` CLI) |
| [protocol/](protocol/) | Cross-language test vectors and the fingerprint word list |
| [scripts/](scripts/) | End-to-end checks, the build of `denrei-rtc` for the iOS app, and the release build check |
| [site/](site/) | The website (GitHub Pages), with the Mac app's appcast |

## License

denrei is licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the [MIT License](LICENSE-MIT), at your option. The code in `daemon/vendor/` keeps the license of its own project, given in its directory.

The apps carry the licenses of the third-party crates they are built from, and show them under Acknowledgements. `scripts/third-party-notices.py` writes those files from `daemon/Cargo.lock` ([08-setup-and-operations](docs/spec/08-setup-and-operations.md#third-party-notices)).

Unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in denrei, as defined in the Apache-2.0 license, is dual licensed as above, without any additional terms or conditions.
