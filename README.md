# Denrei

Remote control for Claude Code and Codex from your iPhone or Android phone. Your phone talks to your Mac directly; no server carries your conversations.

Website: [denrei.hsbrysk.dev](https://denrei.hsbrysk.dev/) ([privacy policy](https://denrei.hsbrysk.dev/privacy/), [support](https://denrei.hsbrysk.dev/support/))

> **Status: early release.**
>
> - **Released:** Denrei for Mac 0.2.12, signed with Developer ID and notarized: `brew install --cask be-hase/tap/denrei`, or the zip from [GitHub Releases](https://github.com/be-hase/denrei/releases). It updates itself. It runs Claude Code 2.1.354 or later and Codex 0.179.0 or later, and needs no plugin in either. The production gateway, with the relay described here, is deployed.
> - **Released for Android:** the app, for Android 10 or later, as an APK on [GitHub Releases](https://github.com/be-hase/denrei/releases). It isn't on Google Play and doesn't update itself.
> - **Released for iPhone and iPad:** the app, for iOS and iPadOS 26 or later, on the [App Store](https://apps.apple.com/app/id6852422204). Notifications come with its next version.
> - **Tested:** the end-to-end tests run on one machine, and the apps run on a real iPhone, a Pixel 9 Pro Fold and a Mac, over the local network and over the internet through the relay of a deployed gateway. Wider testing on more devices and networks is still to do ([roadmap](docs/spec/09-roadmap.md)).

## What it does

From the native Denrei iPhone app, you start a Claude Code or Codex session in one of your recent project directories on the Mac, or resume a conversation you began at your desk. Then you can:

- Follow the conversation: the agent's replies, the tools it runs, and the diffs it makes
- Open the HTML pages and images on the Mac that a reply names
- Send the next instruction by typing, by voice (the words show as you say them), or with images and screenshots
- Approve or deny tool calls
- Ask about the conversation in a side chat, without adding to it
- See the commands and subagents that run in the background, and stop them
- See at a glance, in a widget, which sessions need you
- Stop the current turn
- Get a notification when work waits for you or is finished

Back at your desk, `denrei resume` or the menu of Denrei for Mac opens the same conversation in a terminal. One that is open there can be read along on the phone; close it there, or tap **Continue Here** on the phone, and it goes on on the phone. While the Claude desktop app only shows it, you can use it from the phone as it is. Codex lets only one app at a time have a conversation: while the ChatGPT app has it, the phone can read it or go on in a copy, and **Try Again** in the ChatGPT app takes back one the phone has, once nothing runs in it. An archived Codex conversation can be unarchived from the phone. Nothing is installed in Claude Code or Codex.

## Why

Claude Code and Codex both have official remote control features. Some environments can't use them: an organization may turn them off, or they may not be offered for the way you sign in. Denrei keeps the conversation between your own devices, and needs no account of its own.

## How it fits together

| Piece | What it does |
| --- | --- |
| The daemon (`denrei`, Rust) | Runs the sessions you start or resume from the phone: Claude Code as a process of its own, Codex as a thread on your own Codex app-server. Passes on your instructions and your answers to approvals, and keeps each session's event log for the phone |
| Denrei for Mac | A menu bar app that runs the daemon, and shows pairing and status |
| The Denrei iOS app | Pairs with the Mac by QR code, shows the sessions and their approvals, and connects to the Macs you keep connected whenever it is open |
| The Denrei Android app | The same on Android, with the device side of the protocol and the sessions from the Rust workspace |
| The gateway | A small Cloudflare Worker that the daemon keeps a connection to. It relays the sealed requests that let the two sides find each other over the internet, and stores nothing |

The daemon and the app talk over an end-to-end encrypted channel, directly: over TCP on the same network (your iPhone's Personal Hotspot or a shared Wi-Fi), or over a WebRTC data channel across the internet when the networks allow it, set up through the gateway's relay. The agents run on your Mac, with your own settings and sign-in.

The conversation never goes through the gateway: the relay carries only connection setup, pairing and unpairing, sealed end to end, and a Mac set to the local network only doesn't connect to it at all. Away from the app, your device can get a notification when work waits for you or is finished: it goes through the gateway and Apple's or Google's push service, sealed, so that only your device can read what it says. When a network blocks direct connections, Denrei doesn't fall back to a server; join your Mac to your iPhone's Personal Hotspot instead. The design is in [docs/spec/](docs/spec/00-overview.md).

## Trying it

### The host side, in a terminal

Requires Rust (see `mise.toml`) and Claude Code. `denrei dev-client` stands in for the phone, so no Apple or Cloudflare account is needed.

```sh
(cd daemon && cargo build --release --features dev-client)

# Then, each in its own terminal at the repository root:
export DENREI_HOME=/tmp/denrei-try                     # in both: apart from an installed denrei
mkdir -p $DENREI_HOME && printf '[launch]\ndev_local_clients = true\n' > $DENREI_HOME/config.toml
daemon/target/release/denrei daemon                    # terminal 1
daemon/target/release/denrei dev-client                # terminal 2: stands in for the phone
```

The `dev-client` feature adds `denrei dev-client`; it is for development only, and the checks of the Mac app's release builds refuse a binary that has it. `dev_local_clients` lets it start sessions without being paired.

In `denrei dev-client`, `/candidates claude` lists the directories you use with Claude Code, and `/launch claude 1 <instruction>` starts a session in the first. Type the next instruction, answer approvals with `/allow` or `/deny`, stop a turn with `/stop`, and end the session with `/end`; `/help` lists the rest. `daemon/target/release/denrei resume` opens the conversation in a terminal. `daemon/target/release/denrei status` shows the daemon's state and its sessions; `daemon/target/release/denrei doctor` checks the installation.

### On your own iPhone and Mac

You need an Apple Developer Program membership and a Cloudflare account. [docs/spec/08-setup-and-operations.md](docs/spec/08-setup-and-operations.md#building-it-yourself) walks through it:

1. Choose bundle IDs.
2. Deploy your own gateway with Cloudflare's `cf` CLI.
3. Put your team, bundle IDs and gateway URLs in `ios/Config/Local.xcconfig` and `mac/Config/Local.xcconfig`.
4. Build and install Denrei for Mac and the iOS app with `xcodebuild` and automatic signing.
5. Pair the iPhone with the Mac.

### Installing Denrei for Mac

Install the notarized app with Homebrew, or download the zip from [GitHub Releases](https://github.com/be-hase/denrei/releases) and move the app to Applications:

```sh
brew install --cask be-hase/tap/denrei
```

It updates itself: it checks for updates once a day, and **Check for Updates…** in its menu checks at once. Updates are signed, and the app installs only signed ones ([08-setup-and-operations](docs/spec/08-setup-and-operations.md#updating-denrei-for-mac)). `brew upgrade` replaces the app only while it is older than the newest release. A build of your own has no updater unless you give it your own appcast and key.

### Removing the plugins

Denrei for Mac up to 0.1.4 needed a plugin in Claude Code and Codex. One that is still installed does nothing. To remove it (Claude Code may have done so by itself, and then says that it isn't installed):

```sh
claude plugin uninstall denrei@denrei
codex plugin remove denrei@denrei
```

Then restart the sessions that run ([08-setup-and-operations](docs/spec/08-setup-and-operations.md#removing-the-agent-plugins)).

## Repository map

| Path | Contents |
| --- | --- |
| [docs/spec/](docs/spec/00-overview.md) | Design specification |
| [docs/adr/](docs/adr/README.md) | Architecture decision records |
| [docs/model/](docs/model/README.md) | Formal models: the session lifecycle and the record layer (Quint), the cryptographic protocol (ProVerif), and bounded proofs of the parsers (Kani) |
| [daemon/](daemon/) | Rust workspace: the `denrei` binary (daemon and CLI), the daemon library `denrei-daemon`, the protocol crate `denrei-proto`, `denrei-rtc`, the internet path, `denrei-app`, what both apps make of a Mac's messages, `denrei-device`, the device side for both apps, and `denrei-ios`, the library the iOS app links |
| [mac/](mac/README.md) | Denrei for Mac: the menu bar app that bundles and runs the daemon |
| [ios/](ios/) | iOS app (`Denrei`) with its extensions, the package they share, [`DenreiKit`](ios/DenreiKit/README.md), and the [App Store record](ios/AppStore/README.md) |
| [android/](android/README.md) | The Android app |
| [gateway/](gateway/README.md) | The gateway and its relay (Cloudflare Worker, deployed with the `cf` CLI) |
| [protocol/](protocol/) | Cross-language test vectors, the scenarios both apps play in their tests, and the fingerprint word list |
| [scripts/](scripts/) | End-to-end checks, the build of the iOS app's Rust library, and the release build check |
| [site/](site/) | The website (GitHub Pages), with the Mac app's appcast |

## License

Denrei is licensed under either of the [Apache License, Version 2.0](LICENSE-APACHE) or the [MIT License](LICENSE-MIT), at your option. The code in `daemon/vendor/` keeps the license of its own project, given in its directory.

The apps carry the licenses of the third-party crates they are built from, and show them under Acknowledgements. `scripts/third-party-notices.py` writes those files from `daemon/Cargo.lock` ([08-setup-and-operations](docs/spec/08-setup-and-operations.md#third-party-notices)).

Unless you explicitly state otherwise, any contribution you intentionally submit for inclusion in Denrei, as defined in the Apache-2.0 license, is dual licensed as above, without any additional terms or conditions.
