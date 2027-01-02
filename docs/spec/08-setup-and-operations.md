# 08. Setup and operations

Related ADRs: [0003](../adr/0003-rust-host.md), [0009](../adr/0009-direct-connections-only.md), [0010](../adr/0010-mac-app-runs-the-daemon.md), [0011](../adr/0011-official-builds-and-push-gateway.md), [0013](../adr/0013-mac-distribution.md), [0015](../adr/0015-local-network-only.md), [0017](../adr/0017-signaling-through-a-relay.md), [0018](../adr/0018-reaching-a-mac-through-another-mac.md), [0019](../adr/0019-letting-connections-go-in-the-background.md)

Denrei for Mac has official builds (section 1). At the Mac, the app is named Denrei; "Denrei for Mac" tells it from the apps on the devices. The iOS app is on the App Store. Sections 1 to 3 describe installing the official builds. [Building it yourself](#building-it-yourself) walks through your own, from the Apple Developer setup to pairing. Everything from [Connecting](#connecting) on applies to both.

## What you need

| Item | Notes |
| --- | --- |
| A Mac | macOS 26 or later, Apple silicon or Intel, with Claude Code and/or Codex installed and signed in |
| An iPhone or iPad | iOS / iPadOS 26 or later |

With the official builds, nothing else is needed: no developer account and no cloud account. Building it yourself needs more ([What building needs](#what-building-needs)).

## 1. Install the Mac app

1. Install Denrei for Mac, in one of two ways:
   - with Homebrew: `brew install --cask be-hase/tap/denrei`, which puts the app in `/Applications`;
   - from [GitHub Releases](https://github.com/be-hase/denrei/releases): download `denrei-mac-<version>.zip` (the notarized app), open it, and move the app to Applications.

   Either way it is the same notarized app, and it updates itself ([Updating Denrei for Mac](#updating-denrei-for-mac)).
2. Open it. On its first start it asks whether to open at login (macOS may then ask you to allow it in System Settings, under General > Login Items & Extensions). It creates the host keys in the login keychain (with `denrei init`) and `~/.config/denrei/config.toml`, starts the daemon, and shows its state in the menu bar.

   The config file has every item commented out at its default; `denrei init` and `denrei daemon` also create it when it is missing, and never replace one.
3. Choose **Settings > Install Command Line Tool…** in its menu. This links `denrei` into `~/.local/bin`, or into another directory you choose, for the terminal. A link into `denrei for Mac.app`, which Homebrew replaces with `Denrei.app`, is pointed at the new app when that starts its daemon, in `~/.local/bin` and the folders on your `PATH`.
4. Allow what macOS asks for: access to the local network (to announce itself with Bonjour and accept devices), and incoming connections if the firewall is on. The local path needs both.

The app's questions open as ordinary windows, not as modal dialogs: a modal run loop would hold back what follows a question, such as starting the daemon, until it is answered.

## 2. Install the iOS app and pair

1. Install Denrei from the App Store (or TestFlight) on the iPhone or iPad. Allow local network access when it asks.
2. On the Mac, choose **Pair a New Device…** in the menu. It shows a QR code, valid for 5 minutes, and below it **Copy Link**, which copies a link with the same content, for a device that can't scan the screen. `denrei pair` does the same in a terminal, but only with a daemon that isn't signed with a team identifier, such as one built with `cargo`: a signed daemon takes pairing only from its app ([06-security](06-security.md#control-socket)).
3. In the app, choose **Pair a Mac** and scan the QR code (or paste the link). Pairing works on the same network, and also over the internet when the networks allow it ([06-security](06-security.md#pairing)).
4. Compare the six words shown on the Mac and on the device. If they are the same, tap **Words match** on the device and confirm on the Mac, in either order: the device is paired only once both are confirmed, and the side that confirmed first waits for the other (up to 5 minutes from when the words appeared). **Cancel** on either side ends it on both. A link opened from outside the app, such as with the iPhone's Camera, first asks whether to pair: tap **Continue** only if you have just started pairing on your own Mac.

The Mac app's **Paired Devices…** window (or `denrei devices`) lists the paired devices, and renames or revokes them. A revoked device is disconnected at once and can't connect again, and is told that the Mac removed it on its next attempt to connect, so the Mac goes from its list too. In the app, **Forget** removes a Mac on both sides: the app tells the Mac, which revokes the device as its device list does, at once when they are connected, or else through the gateway's relay, and on the local network once it finds the Mac there, until the Mac acknowledges it ([06-security](06-security.md#unpairing)). Meanwhile the list of Macs says "Removing from <Mac>…", with **Stop Trying**.

## Connecting

- **Same network.** When the Mac is on the iPhone's Personal Hotspot, or both are on the same Wi-Fi, the app usually connects directly within a second. This works on networks that don't isolate their clients, and needs no internet access.
- **Over the internet.** Otherwise the app sends its offer to the Mac through the gateway's relay, where the Mac's daemon keeps a connection open, gets the Mac's answer back as the reply, and the two sides connect with WebRTC ([04-transport](04-transport.md#relay)). This usually takes a few seconds. It doesn't work when both networks block direct connections (some office and public networks, some mobile carriers). The app then says so; join the Mac to the iPhone's Personal Hotspot instead.
- **Coming back.** The app lets its connections go in the background and connects again when it comes back, over the internet usually within a few seconds ([07-ios-app](07-ios-app.md#lifecycle), [ADR-0019](../adr/0019-letting-connections-go-in-the-background.md)). With no notifications, the app shows what changed (an approval, a question, a finished turn) when it is opened or while it is connected, and the widget shows the sessions that need you ([07-ios-app](07-ios-app.md#widget)).
- The Mac must be awake, with the Mac app running.
- **Local network only.** With `transport.internet = false` in the configuration, the daemon never reaches the internet: no internet path, no STUN lookups or port mapping, and no connection to the gateway. Devices then connect to it on the same network only (its Wi-Fi, or the iPhone's Personal Hotspot). This suits a Mac whose network or policy keeps it off outside services: the daemon talks only to devices on the local network. The Mac app's menu says "On · local network only", and the app, from the Mac's next `welcome`, doesn't try the internet path for it and says on its connection card how to reach it. The change takes effect when the daemon restarts; devices follow it at their next connection on the local network. The Mac app still checks for updates, which doesn't involve the gateway ([ADR-0015](../adr/0015-local-network-only.md)).
- **Through another Mac.** A local-only Mac can still be reached from away when another Mac of yours on the same network runs the internet path and acts as a hub: choose **Settings > Hub for Macs on This Network** in that Mac's menu (off by default; the daemon restarts). The item shows only on a Mac that runs the internet path, or while it is on. The iPhone learns the pairing of the two by itself: connect to both on their network once, and from then on, away from it, the app reaches the local-only Mac through the hub. The local-only Mac itself still never reaches the internet; the hub relays its channel, encrypted end to end, which takes its traffic past its own network's controls ([04-transport](04-transport.md#through-a-hub), [ADR-0018](../adr/0018-reaching-a-mac-through-another-mac.md)). A daemon on its own takes `transport.hub = true`.

## Daily use

In the app, tap **+** to start a session in one of the directories you use with the agent, or to resume a conversation, one you began at the Mac included. A Claude Code conversation is in one place at a time. One you left open in a terminal at the Mac can be picked too: the app has it closed there, and asks first while it works. One the Claude app shows needs nothing. To go on at the Mac, open it there with `denrei resume` or from the menu ([02-agent-adapters](02-agent-adapters.md#where-a-claude-code-conversation-is)).

The menu bar icon can be hidden in System Settings, under Menu Bar: Denrei for Mac goes on running, and opening the app again shows its menu at the pointer. Allowed there again, the icon comes back at once. An app's icon is also hidden with that of the app it was once started from (a terminal, say), as macOS counts it as that app's. The menu's first line says whether the daemon runs and how devices reach the Mac: "On · local network and internet", "On · local network only", or the internet path connecting or reconnecting. Below it come what needs the user, each with a warning sign, which the menu bar icon shows too: a device to update, or an internet answer without an address. While an agent plugin of Denrei's is installed, **Denrei's Plugins Aren't Needed Anymore…** shows the command that removes it ([Removing the agent plugins](#removing-the-agent-plugins)). Then the conversations devices started or resumed (**Conversations from your devices**), as a submenu with their count, so that the menu's height doesn't grow with them, each with where it is. Each has **Open in a Terminal**, which opens a window that runs `denrei resume` for it (it asks first during a Claude Code turn), and **Copy Command**, which puts that command on the pasteboard, with the path of the app's own binary. One open at the Mac already, being opened in a terminal, held by a process from before a restart, or still without its first prompt, is shown but can't be chosen. **Settings** holds Open at Login, Check for Updates Automatically, the hub, Open Conversations In (which terminal, where several are installed; by default macOS's app for `.command` files if it is a terminal, else Terminal) and Install Command Line Tool…; **About Denrei** gives the app's version and build, the daemon's version and local port, **Open Logs** and **Acknowledgements…**. When a device goes on with a conversation that was open in a terminal, a notification says so ("Continued on <device>"); macOS asks once whether Denrei for Mac may show them. When the daemon keeps stopping, the menu says "Denrei can't start" with the reason, and offers **Try Again** and **Open Logs**.

CLI:

| Command | Purpose |
| --- | --- |
| `denrei status` | The daemon's version, the devices connected, the relay connection's state, devices to update, agent plugins that can be removed, the internet path's state, and its sessions that aren't closed, each `open` or `ended` |
| `denrei end <session>`, `denrei end --all` | End one session that a device started or resumed (its id as `denrei status` shows it, or the id without its `claude:` or `codex:` prefix), or every one. A turn that runs is interrupted; the conversation stays, and can be resumed. It needs a session or `--all`, and exits with an error when the session isn't open. `denrei off` is another name of it. The `denrei off` of Denrei up to 0.1.4 without a session, which ended every one, ends nothing with this daemon and says what to use |
| `denrei resume [<id>] [--interrupt]` | Without an argument, list the conversations devices started or resumed that the daemon runs, newest first, with where each is and its id; in a terminal, they are numbered and it asks which to open. With an id (the session id, the agent's id, or a prefix of it that names one alone), open it in this terminal: `claude --resume <id>` or `codex resume <id>` in its directory, once Denrei has handed a Claude Code conversation over. During a Claude Code turn it asks whether to stop the turn; `--interrupt` stops it without asking. A Codex thread opens at any time, beside the daemon ([02-agent-adapters](02-agent-adapters.md#opening-them-at-the-mac)) |
| `denrei pair` | Pair a new device, in the terminal: compare the words and answer `y`, then it waits for the device to confirm too (Ctrl-C cancels). Only with a daemon that isn't signed with a team identifier; a signed one answers that pairing is done from the Mac app |
| `denrei devices [list [--all]]` | List the paired devices; `--all` includes revoked ones |
| `denrei devices revoke <device>` | Revoke a device, by its id or its name. The device is told on its next attempt to connect; the daemon logs "revoked a device", and "a device unpaired itself" when a device's **Forget** revoked it |
| `denrei devices rename <device> <name>` | Rename a device |
| `denrei doctor` | Check the installation ([below](#denrei-doctor)) |
| `denrei config check` | Validate the config file |
| `denrei init` | Create the host keys (in the login keychain in a signed build, as files in the data directory otherwise), and the config file if there is none (one it can't write is reported, not a failure). When keys exist it says where ("host keys already exist in …", or in a signed build that hasn't moved them yet, "as key files in …, moved into the login keychain when the daemon starts") and exits successfully, leaving them as they are and without reading them. The Mac app runs `denrei init` before each start of its own daemon |
| `denrei daemon` | Run the daemon in the foreground. The Mac app runs it; on its own it offers the local path only |
| `denrei dev-client` | A development client that stands in for a device ([Trying it without the app](#trying-it-without-the-app)). Only in builds with the Cargo feature `dev-client`, for development; the release checks refuse a binary that has it |

The daemon's logs are files ([Logs](#logs)); there is no log command.

### One Codex for the ChatGPT app too

A Codex conversation is open in one Codex at a time. The terminal and Denrei share the user's resident app-server, so both can have a conversation open at once. The ChatGPT app, in which the Codex app is, runs an app-server of its own:

```
the ChatGPT app ── its own app-server
the terminal ────┐
denrei ──────────┴ the resident app-server
```

So a conversation open in the app can only be read or copied on a device, and the other way round the app says that it is open in another app ([02-agent-adapters](02-agent-adapters.md#held-by-another-codex)).

The app can be started so that it uses the resident app-server instead. Then there is one Codex, and the app, the terminal and devices have the same conversations open at the same time, with nothing to hand over or copy.

**Settings > Same Codex Conversations in the ChatGPT App…** in Denrei for Mac's menu does it, where the ChatGPT app is installed. It asks first, since the app has to quit and what Codex does in it stops. Then it starts the resident app-server if it doesn't run, quits the app, and opens it again on that. By hand:

```sh
codex app-server daemon start     # unless it runs already
# Quit the ChatGPT app first: a running one doesn't take the setting.
open --env "CODEX_APP_SERVER_WS_URL=ws+unix://localhost${CODEX_HOME:-$HOME/.codex}/app-server-control/app-server-control.sock:/rpc" -a ChatGPT
```

- **What it does.** `CODEX_APP_SERVER_WS_URL` tells the app which app-server to connect to, in place of starting one. The address is the resident app-server's control socket, a file, and `/rpc` on it. No port is opened and nothing else is installed. With `CODEX_HOME` set, the socket is in that directory; the menu refuses a path with a space or another character that an address can't have as it is.
- **The host is `localhost`.** The app sends any other host, an empty one too, through a proxy for remote machines. It then stops with "ChatGPT failed to start".
- **For one start.** `open --env` sets it for that start alone. Started as usual, the app has its own app-server again, which also undoes this.
- **It isn't official.** OpenAI doesn't document the setting, and an update of the app may drop it. What only the app has, such as controlling its browser, may not work this way.
- **One for all.** When the resident app-server restarts, for an update of Codex say, the app, the terminal and Denrei all lose their connection to it.

Denrei needs none of this, and never does it unasked.

## Configuration

`~/.config/denrei/config.toml` (override with `DENREI_CONFIG`). Every item has a default, so a missing file is valid. An unknown section or key, or a value out of range, is an error (except where the table below says a value is adjusted): the daemon doesn't start, and `denrei config check` says which item is wrong. `attach.return_on_input`, which files written by Denrei up to 0.1.4 may set, is read and ignored. The file the daemon writes on its first start shows these items, each commented out at its default (`host.name` isn't in it):

```toml
[transport]
local = true                    # the local path (Bonjour and TCP)
internet = true                 # false: local network only; no internet path, STUN, port mapping or relay
listen_port = 0                 # 0: a port the system chooses
stun = ["stun:stun.cloudflare.com:3478"]   # an empty list: no STUN lookups
port_mapping = true             # ask the router for a port mapping (PCP or NAT-PMP)
hub = false                     # a hub: relay this Mac's devices to other Macs on its network

[relay]
# gateway = "https://..."       # overrides the gateway the Mac app was built with

[attach]
approval_wait = "7d"            # turns started at the Mac (Codex): how long devices can answer an approval (max 7d)
stop_wait = "7d"                # turns started from a device: how long devices can answer an approval (max 7d)
off_session_close_after = "7d"
closed_session_retention = "7d"
allow_unsafe_modes = false

[limits]
queue_limit = 5
stale_threshold = "10m"
max_launched = 20               # 1 to 50

[launch]
# claude = "/path/to/claude"    # the agent commands launches run; by default the first found in
# codex = "/path/to/codex"      # ~/.local/bin, /opt/homebrew/bin, /usr/local/bin, then PATH
# dev_local_clients = false     # development only: lets local clients (not paired devices) launch
# release_after = "10m"         # how long the daemon keeps an idle Claude Code process it runs
# claude_models = [{ id = "claude-opus-5-5", name = "Opus 5.5" }]   # Claude Code's models in the
#                               # app's picker, in place of the ones Claude Code lists

[events]
retain_per_session = 5000
retain_days = 30

[redact]
extra_patterns = []

[log]
level = "info"
```

Durations are written like `"30s"`, `"10m"` or `"7d"`. The other specification documents use the camelCase names in the last column.

| Item | Range | What it sets | In the spec |
| --- | --- | --- | --- |
| `transport.local` | | Whether the daemon listens on TCP and announces itself with Bonjour | [04 Local path](04-transport.md#local-path) |
| `transport.internet` | | False: local network only. The daemon starts no internet path and no relay connection, so it makes no STUN lookups, asks for no port mapping and never reaches the gateway. It gives devices no relay grant, and its `welcome` says `"internet": false` | [Connecting](#connecting), [05 hello](05-protocol.md#hello) |
| `transport.listen_port` | 0 to 65535 | The TCP port of the local path; 0 lets the system choose | [04 Local path](04-transport.md#local-path) |
| `transport.stun` | `stun:host[:port]`, without credentials | The STUN servers of the internet path. An empty list turns STUN lookups off; host candidates, and the router's mapping when `port_mapping` gets one, remain | [04 ICE](04-transport.md#ice) |
| `transport.port_mapping` | | Whether the daemon asks the router for a mapping, with PCP or NAT-PMP | [04 Port mapping](04-transport.md#port-mapping) |
| `transport.hub` | | Whether the Mac is a hub: it relays its paired devices' channels to other Macs on its network. Only with `transport.internet`. Denrei for Mac starts the daemon with `--hub` or `--no-hub`, from its menu, which decides over this item | [04 Through a hub](04-transport.md#through-a-hub) |
| `relay.gateway` | `https` without credentials, query or fragment; `http` only to this Mac's loopback address | Unset, the daemon uses the gateway the Mac app passes it (`denrei daemon --gateway`, which must be `https` to a public host name). Set, it overrides that one, for example with a local gateway during development. `[push] gateway` is read as the same item | [04 Relay](04-transport.md#relay) |
| `attach.approval_wait` | 10 s to 7 days | How long devices can answer an approval in a turn a terminal started on a Codex thread | `approvalWait`, [02 Codex](02-agent-adapters.md#codex) |
| `attach.stop_wait` | 10 s to 7 days | How long devices can answer an approval in a turn started from a device | `stopWait`, [02 Claude Code](02-agent-adapters.md#claude-code) |
| `attach.off_session_close_after` | 1 hour to 365 days | How long an ended session stays listed before the daemon closes it | `offSessionCloseAfter`, [03 Transitions](03-session-lifecycle.md#transitions) |
| `attach.closed_session_retention` | 1 hour to 365 days | How long a closed session, its events and its attachments are kept | `closedSessionRetention`, [03 Transitions](03-session-lifecycle.md#transitions) |
| `attach.allow_unsafe_modes` | | Lets sessions run without a sandbox or with permission checks off | `allowUnsafeModes`, [06 Unsafe modes](06-security.md#unsafe-modes) |
| `limits.queue_limit` | 1 to 50 (a value outside is clamped) | Instructions that can wait in one session's queue | `queueLimit`, [03 Transitions](03-session-lifecycle.md#transitions) |
| `limits.stale_threshold` | 10 s to 7 days | How old a device command may be when it arrives | `staleThreshold`, [03 Ordering and freshness](03-session-lifecycle.md#ordering-and-freshness) |
| `limits.max_launched` | 1 to 50 | Launches from devices that may count at once | `maxLaunched`, [02 Limits](02-agent-adapters.md#limits) |
| `launch.claude`, `launch.codex` | An absolute path | The agent command a launch runs | [02 Launching sessions from a device](02-agent-adapters.md#launching-sessions-from-a-device) |
| `launch.claude_models` | Up to 32 entries `{ id = "...", name = "..." }`: each `id` 1 to 64 ASCII letters, digits and `.-_:[]`, not starting with `-`, once; each `name` 1 to 64 characters, without control characters or spaces around it | Claude Code's models in the app's AI Model picker, in this order, in place of the ones Claude Code lists (and of Denrei's own, Opus 5.5, Fable 5.2, Sonnet 5.5, Haiku 5.5, which stand in when Claude Code's can't be read): list the ones wanted, a newer release's included, and the app shows them with no update. `id` goes to `claude --model`; `name` is shown. Each takes `low` to `max` effort. An empty list leaves Default and Other… only | [02 Models](02-agent-adapters.md#models) |
| `launch.release_after` | 5 s to 7 days | How long a Claude Code process the daemon runs for a launched session may be idle before the daemon lets it go; the next instruction starts it again with `--resume` | [02 Where a Claude Code conversation is](02-agent-adapters.md#where-a-claude-code-conversation-is) |
| `launch.dev_local_clients` | | Development only: lets local clients (`denrei dev-client` without `--device`, in builds with the `dev-client` feature) launch | |
| `events.retain_per_session` | 100 or more (a smaller value counts as 100) | Events kept per session. Older ones are deleted once they are also older than 30 days | [01 Persistence](01-architecture.md#persistence-daemon-sqlite) |
| `events.retain_days` | | Accepted, but not used by this version: the 30 days above are fixed | |
| `redact.extra_patterns` | Regular expressions | Extra patterns to mask | `extraPatterns`, [06 Masking](06-security.md#masking) |
| `host.name` | | The name devices show for this Mac. By default the Mac's computer name | |
| `log.level` | | Accepted, but not used by this version: the `DENREI_LOG` environment variable sets the level ([Logs](#logs)) | |

Builds with the `e2e-unsignaled-classes` Cargo feature, for end-to-end tests on one machine, also take `e2e_allow_unsignaled_classes = true` in `[transport]`: the internet path then uses loopback and private candidates. Other builds refuse the key as unknown, and `scripts/check-release-build.sh` checks that a release build has no such switch, nor the `dev-client` feature.

## `denrei doctor`

Prints one line per check: `ok`, `WARN`, `FAIL`, or `-` for a check that doesn't apply. It never changes anything, and exits with an error when a check fails.

| Check | Result |
| --- | --- |
| `config` | FAIL when the config file can't be read or is invalid |
| `daemon` | FAIL when the control socket doesn't answer (it waits up to 10 s), or is served by another user |
| `data directory`, `config directory`, `config file`, `log directory`, `database`, `database WAL`, `database shared memory` | One line for each that exists, with its path and mode. FAIL when it belongs to another user, when it can't be looked at, or when group or others have any access ("chmod go-rwx it (the daemon does at start)"). A symbolic link of the user's is `ok`, with a note that its target's mode isn't checked. The config directory has a line of its own only when it is Denrei's own (not one `DENREI_CONFIG` points into) and isn't the data directory |
| `host signing key`, `host box key` | In a build that isn't signed with a team identifier, the key files, checked like the items above |
| `host keys` | In a signed build, WARN when key files are still in the data directory: the daemon moves them into the keychain at its next start |
| `control socket` | Shown when the daemon answers. Who may pair and make the Mac app's requests, as the running daemon reports it. `ok` when only its app may; FAIL when the daemon is signed but can't tell which app it belongs to, so it refuses them all; WARN when the daemon isn't signed with a team identifier and checks no peer ([06-security](06-security.md#control-socket)) |
| `local path` | FAIL when the local path is on but the daemon reports no TCP port. Skipped when `transport.local` is `false` |
| `internet path` | ok when the running daemon uses the local network only (`transport.internet`). Otherwise WARN when it is off, with the reason (no relay gateway, or the daemon has no host keys: only the local path works), when its last attempt failed or was rejected, with the reason, or, while the relay is connected, when the latest answer it gathered had no address a device could reach (no STUN reply or router mapping; on a Mac, Local Network access is the usual cause) |
| `device revisions` | A WARN for each paired device the daemon last refused for its protocol revisions (a channel, or a sealed command of a revision the daemon doesn't speak), naming the side to update: Denrei on the device, or Denrei for Mac ([05-protocol](05-protocol.md#when-the-two-dont-fit)). The daemon keeps these notes across restarts, until the device connects with revisions in common, is revoked or is paired again |
| `claude`, `codex` | The version of each agent found on `PATH`, or `-` when it isn't there |
| `Claude Code plugin`, `Codex plugin` | Only when Denrei's plugin for the agent is installed: a WARN that Denrei doesn't need it, with the commands that remove it ([Removing the agent plugins](#removing-the-agent-plugins)) |

The design also has `denrei doctor` check the Mac app, the gateway's `/v1/healthz`, whether any device is paired, `allow_unsafe_modes`, and the Mac app's Local Network permission itself (the `internet path` check sees only its effect, an answer without an address). This version doesn't check them yet. The Mac app doesn't run these checks; its menu shows the daemon's state.

## Logs

| File | Contents |
| --- | --- |
| `~/Library/Logs/denrei/daemon.jsonl` | Operational log (no content), one JSON object per line: `ts`, `level`, `target`, `msg` and `fields`. Written by the daemon alongside its readable output on standard error. At 10 MiB it moves to `daemon.jsonl.1`, replacing the one there |
| `~/Library/Logs/denrei/daemon.stderr.log` | The daemon's standard output and error, kept by the Mac app: start-up failures and crashes. When the app starts the daemon and the file is over 5 MB, it moves to `daemon.stderr.log.1`. **Open Logs** in the menu (under **About Denrei**) opens this folder |
| `~/Library/Logs/denrei/audit.jsonl` | The audit log ([06-security](06-security.md#audit-log)). This version doesn't write it yet |

The level comes from `DENREI_LOG`, a `tracing` filter such as `debug` or `denrei_daemon=debug` (default `info`). `DENREI_HOME` moves the state, the config file and the logs under one directory, and `DENREI_CONTROL_SOCK` moves only the control socket; the Mac app passes both on to the daemon it starts ([mac/README.md](../../mac/README.md#running-unsigned-for-development)).

## Troubleshooting

Start with `denrei doctor` and the menu bar.

| Symptom | Cause and fix |
| --- | --- |
| `denrei pair` says "pairing is done from the Denrei for Mac menu bar app in signed builds" | The daemon is signed with a team identifier, and takes pairing only from its app. Choose **Pair a New Device…** in the menu |
| Pairing ends with "Cancelled on the iPhone.", "Cancelled on the Mac." or "The pairing timed out." | The other side cancelled, or the words weren't confirmed on both sides within 5 minutes. Nothing was stored on either side: start pairing again |
| Pairing ends with "Denrei on this Mac is too old for the device." or "Denrei on the device is too old for this Mac." | The app and the Mac speak no protocol revision in common ([Other upgrades](#other-upgrades)). Update the side it names (Denrei for Mac with **Check for Updates…**, the app from the App Store), then pair again |
| A Mac still lists a device that was forgotten in the app | The app tells the Mac at once over an open channel, or else through the relay, and on the local network while the app is open, for up to 30 days. While the app's list says "Removing from <Mac>…", open the app with the Mac awake and its app running. If the Mac uses the local network only and never shows up on the same network, or after **Stop Trying**, the Mac doesn't hear of it: revoke the device in the Mac app |
| The daemon doesn't start, saying it "cannot read the host keys in the login keychain" | The login keychain is locked, or Denrei was denied access to its items. Unlock it (or allow access), then quit and reopen the Mac app. The daemon never makes new keys in that case |
| A session shows as ended with "it was started at the Mac, where Denrei doesn't drive it", or `/denrei:on` or `$denrei:on` is blocked | Denrei follows the conversations it runs for a device. Close the conversation at the Mac if it is open there, then resume it from the app |
| "the Denrei daemon is not running" | Open the Mac app, or run `denrei daemon` |
| The menu says "This build has no bundled daemon" | A self-built app was built before the daemon: build the daemon, then the app again ([Build and install Denrei for Mac](#build-and-install-denrei-for-mac)) |
| The menu says "On · local network only (no gateway in this build)" | The app was built without a gateway (`DENREI_GATEWAY_URL_DEVELOPMENT` or `_PRODUCTION`, [Local settings](#local-settings)), and `relay.gateway` isn't set. Only the local path works |
| The menu stays at "On · internet path connecting…" or "reconnecting…" | The daemon can't keep its relay connection. Check that `curl <gateway>/v1/healthz` answers `ok`, and see `denrei status`, which gives the last try's reason, and the daemon log ([Logs](#logs)) |
| `curl` to a new gateway fails with a TLS error | A new workers.dev subdomain can take a few minutes before its TLS certificate works. Wait and try again |
| The menu says "Internet path: this Mac found no address for devices" | The daemon's latest answer had no address: its STUN lookups got no reply. On a Mac this is usually Local Network access: macOS asks once whether Denrei may use the local network, and until it is allowed the daemon's UDP sends fail. Choose **Turn On Denrei in Privacy & Security > Local Network…** in the menu, which opens Privacy & Security, open **Local Network**, and turn Denrei on. A build signed differently (a Debug build, say) counts as another app and is asked again. Otherwise a firewall blocks UDP |
| The app can't reach the Mac over the internet | Both networks block direct connections, or the Mac didn't answer (asleep, offline, or its app not running: the relay then says the Mac is offline). The app tells a failed direct connection apart from a missing answer. Join the Mac to the iPhone's Personal Hotspot |
| `xcodebuild` fails at signing: no account, no profile, or a device that isn't registered | Sign in to Xcode with an account of the team (Xcode > Settings > Accounts), and pass `-allowProvisioningUpdates`, plus `-allowProvisioningDeviceRegistration` the first time you build for a new Mac or iPhone ([Signing](#signing)) |

## Failure behavior

| Event | Behavior | Recovery |
| --- | --- | --- |
| Mac asleep or offline | Devices show the host as unreachable. Commands wait in the device outbox | Automatic on wake. Stale commands are refused and reported |
| Mac app not running | The daemon isn't running either: no connections, and the sessions devices started don't run (a Codex turn under way goes on) | Open the Mac app |
| Daemon crash | The Claude Code processes it runs end with it; Codex's threads go on | The Mac app restarts the daemon. A session's next instruction starts Claude Code again or opens the Codex thread, and a Codex turn under way is followed again at once ([02-agent-adapters](02-agent-adapters.md#launching-sessions-from-a-device)) |
| No direct connection from this network | The app says so | Personal Hotspot, or the same Wi-Fi |
| Gateway down | No new internet connections. Open channels and local connections work | Automatic when it is back: the daemon connects again |
| A device doesn't connect for months | Its relay grant expires 90 days after the Mac last gave it one (every `welcome` renews it), and the relay refuses it | Connect once over the local path (Personal Hotspot), which gives a new grant, or pair again |
| Lost phone | — | Revoke it in the Mac app, or `denrei devices revoke <device>` |
| Moving to a new Mac | — | Install the Mac app on the new Mac and pair again. Forget the old Mac in the app |

## Backups

- The daemon leaves its state directory (`~/Library/Application Support/denrei`: the database, and the host key files of a build that isn't signed with a team identifier) out of Time Machine backups at every start, as `tmutil addexclusion` does. If that fails, it logs a warning and starts anyway, and the directory is backed up. The configuration file and the logs are backed up as usual.
- A signed build keeps the host keys in the login keychain, which is backed up, and moved by Migration Assistant, with the rest of the account ([06-security](06-security.md#keys)).
- Restoring the Mac from a backup, or moving to a new Mac, means pairing the devices again: without its database, the restored Mac has no paired devices. It is a new host to them, or, when the login keychain came along, the same host that no longer knows them. A Mac migrated that way while the old one still runs shares its identity; remove the keys on one of them (the keychain items `denrei host_sign` and `denrei host_box`) and pair its devices again.
- Copying a state directory back in (from another backup tool, or another Mac) is unsupported. Devices only ever move forward with the host's discovery key epochs ([05-protocol](05-protocol.md#hello)), so an older copy would leave them unable to find the host. The daemon doesn't try to detect such a copy: anything it could check would be copied along with it.

## Upgrades

### Updating Denrei for Mac

- **Checks.** Denrei for Mac checks for updates once a day, without asking first, and **Check for Updates…** in its menu checks at once. **Settings > Check for Updates Automatically** in the menu turns the daily check off and on again. It fetches the appcast, `https://denrei.hsbrysk.dev/appcast.xml`, and downloads an update from GitHub Releases ([ADR-0013](../adr/0013-mac-distribution.md)). It sends no system profile.
- **An update found.** The app shows it with its release notes: at once when the check was asked for or the app has just started, and otherwise as **Update to Denrei <version>…** in its menu, so that no window opens over other work. The window offers to install it now, later or never, and to download and install later updates by themselves.
- **Integrity.** The app installs only an update signed with the project's key, or one signed with Developer ID by the same team, which is how a new key reaches it ([06-security](06-security.md#updates-of-denrei-for-mac)).
- **What an update does.** It replaces the whole app; the daemon and the CLI are inside it, so they change with it. To install, Sparkle asks the app to quit, as **Quit Denrei** does: the app stops its daemon (`SIGTERM`, then `SIGKILL` after 3 seconds), and once the app has exited Sparkle puts the new one in its place, under the file name the old one had (an app installed as `denrei for Mac.app` keeps that name). **Install and Relaunch** then opens the new app, which starts its own daemon as at every start; an update downloaded in the background installs when the app quits, and the new app runs from its next start.
- **Running sessions.** The new daemon starts from the state in its database, as after any restart of the daemon ([03-session-lifecycle](03-session-lifecycle.md#daemon-restart)):
  - sessions stay open, and devices reconnect; the next instruction goes on with the conversation;
  - a Claude Code turn under way is interrupted, and a Codex one goes on and is followed again;
  - approvals waiting on a device and queued instructions are dropped, with a notice to the device;
  - a session of a terminal that Denrei up to 0.1.4 had connected (`/denrei:on`) is ended: close it at the Mac, then resume it from the device;
  - a launch that was still starting fails.
- **Homebrew.** The cask declares `auto_updates true`: the app updates itself, and `brew upgrade` replaces it only when the installed app is older than the cask's version (it hasn't installed the release yet), quitting it first. When the app has already updated itself, `brew upgrade` leaves it alone.
- **Builds without updates.** Only a build given an appcast and its key (`DENREI_SPARKLE_FEED_URL` and `DENREI_SPARKLE_PUBLIC_KEY`, [Local settings](#local-settings)) has an updater. Others, such as Debug builds and apps built by someone else, show no update items in the menu, and are updated by building them again.
- **Uninstalling.** Quit the app and move it to the Trash, or `brew uninstall --cask denrei` (`--zap` also removes Denrei's data, configuration, logs, preferences and caches). The host keys stay in the login keychain until you delete the items `denrei host_sign` and `denrei host_box`, and an installed command-line tool stays a link in `~/.local/bin`.

### Removing the agent plugins

Denrei up to 0.1.4 needed a plugin in Claude Code and Codex. Denrei doesn't use them: one that is installed does nothing, and stays until you remove it, but that Claude Code uninstalls it by itself after its copy of the marketplace is updated ([02-agent-adapters](02-agent-adapters.md#the-agent-plugins)). `denrei doctor`, `denrei status` and the Mac app's menu say when one is there, with the command for that install:

```sh
claude plugin uninstall denrei@denrei
codex plugin remove denrei@denrei
```

Then restart the Claude Code and Codex sessions that run. One started before keeps running the plugin's hooks. The marketplace stays configured. If you added it for Denrei alone, `claude plugin marketplace remove denrei` and `codex plugin marketplace remove denrei` take it out too.

That an installed plugin does nothing holds for the `denrei` its hooks run: `DENREI_BIN` if it is set, then the one inside Denrei for Mac, then an installed one ([02-agent-adapters](02-agent-adapters.md#the-agent-plugins) has the order). When `DENREI_BIN` names one of Denrei up to 0.1.4, or Denrei for Mac isn't in an Applications folder and such a one is installed elsewhere, its hooks still ask the daemon, which answers with nothing: tool calls and prompts go through, but `/denrei:on` and `$denrei:on` aren't answered with how to go on. Update or remove that one.

### Other upgrades

- The Mac app contains the daemon and the CLI, so they always match. Updating the app restarts the daemon.
- The iOS app and Denrei for Mac work together across releases. The protocol revision changes only with a breaking change, and each side keeps speaking older revisions for as long as it can, at least the one before its own ([05-protocol](05-protocol.md#versions-and-compatibility)). Further apart than that, the side that is too old is named: the iPhone shows "Update Denrei on this iPhone." or "Update Denrei for Mac on <Mac>.", and the Mac's menu shows "Update Denrei on <device>" or "A newer iPhone app needs this Mac's app updated", until the device connects with revisions in common (across restarts of the daemon too); `denrei status` and `denrei doctor` name them as well. Pairing across that gap fails with the same texts on both sides (when it is the iPhone that gives up, an older Denrei for Mac says only "Cancelled on the iPhone."), and stores nothing.
- Devices paired before the direct paths (M4 to M6) lack the discovery key, and pair again.
- A Claude Code session launched from a device as a background session (`claude --bg`) is ended at the daemon's start, with the reason "it ran as a background session, which Denrei doesn't drive; resume the conversation to go on", and its session goes rc off. The background session itself is left running: stop it with `claude stop <short id>` or keep using it at the Mac (`claude attach`). Resuming the conversation from a device goes on with it in the daemon's process once nothing else runs it ([02](02-agent-adapters.md#where-a-claude-code-conversation-is)).
- Event log schema migrations run on daemon start. An older Denrei for Mac doesn't start over a database a newer one has migrated: it says the database is from a newer Denrei for Mac, and leaves it alone. Install the newer app again.
- A signed daemon that finds host key files in the data directory (from a build that kept them there) moves them into the login keychain at its start: it stores them, reads them back and compares them, and only then overwrites the files with zeros and removes them. If the keychain is locked or refuses access, the daemon doesn't start, and says so; it never makes new keys in that case. A key file that differs from the keychain's key stops it too, naming the file ([06-security](06-security.md#host-key-storage)).
- At every start the daemon takes group and other access away from its data, config and log directories, the config file and the database ([01-architecture](01-architecture.md#files)).

## Building it yourself

Everything can be built from this repository. A self-built iOS app is a different app from the official one, with its own bundle ID. Its internet path needs a gateway, which is a small deployment of your own; without one, the apps work on the local network only. Each command block below starts at the repository root and ends there. The steps, in order:

1. [Apple Developer setup](#apple-developer-setup-once): bundle IDs and App Groups.
2. [Deploy your gateway](#deploy-your-gateway), for the internet path.
3. Put your values in `ios/Config/Local.xcconfig` and `mac/Config/Local.xcconfig` ([Local settings](#local-settings)).
4. [Build and install Denrei for Mac](#build-and-install-denrei-for-mac), then [the iOS app](#build-and-install-the-ios-app).
5. For Android, [build and install the Android app](#build-and-install-the-android-app).
6. Pair as in [2](#2-install-the-ios-app-and-pair), from its step 2.

### What building needs

| Item | Notes |
| --- | --- |
| An Apple Developer Program membership | For signing the iOS app with its App Groups, keychain group and extensions. Builds signed with a free account expire after 7 days |
| Xcode 26, signed in with an account of your team | Xcode > Settings > Accounts. Automatic signing uses it to create the App IDs, profiles and certificates |
| Rust, Node.js and XcodeGen | Versions are in `mise.toml`; `mise install` provides them. The iOS library also needs the Rust targets `aarch64-apple-ios`, `aarch64-apple-ios-sim` and `aarch64-apple-darwin` (`rustup target add`) |
| A Cloudflare account | For your gateway. The free plan is enough for one person |
| An iPhone or iPad with Developer Mode on | Settings > Privacy & Security > Developer Mode, after it has been connected to the Mac once |

### Apple Developer setup (once)

Choose your bundle IDs: a prefix for the iOS app (for example `com.example.denrei`), which its extensions extend, and one for the Mac app (for example `com.example.denrei.mac`). Each target needs these capabilities, which its entitlements file names:

| Target | Bundle ID | Capabilities |
| --- | --- | --- |
| `Denrei` (the iOS app) | `com.example.denrei` | App Groups (`group.com.example.denrei`, `group.com.example.denrei.widget`, `group.com.example.denrei.share`), Keychain Sharing (`com.example.denrei.shared`, `com.example.denrei.notify`), Push Notifications |
| `DenreiWidgets` | `com.example.denrei.Widgets` | App Groups (`group.com.example.denrei.widget`) |
| `DenreiShare` | `com.example.denrei.Share` | App Groups (`group.com.example.denrei.share`) |
| `DenreiNotify` | `com.example.denrei.Notify` | Keychain Sharing (`com.example.denrei.notify`) |
| `DenreiMac` (Denrei for Mac) | `com.example.denrei.mac` | None |

The App Group and keychain group names follow from the prefix (`ios/Config/Base.xcconfig`). With automatic signing, the projects' default, the first build with `-allowProvisioningUpdates` (or from Xcode's UI) registers the App IDs, turns on their capabilities and registers the App Groups. You can also create them by hand in the developer portal (Certificates, Identifiers & Profiles). A free account can't have Push Notifications: take `aps-environment` out of `ios/Denrei/Denrei.entitlements` then, and the app works without notifications.

### Signing

The projects sign automatically, with the team in `Local.xcconfig`:

- From the command line, `xcodebuild` changes nothing in your account unless it is told to: pass `-allowProvisioningUpdates` so that it may create or update App IDs, certificates and profiles, and `-allowProvisioningDeviceRegistration` so that it may register the Mac or iPhone you build for. A development profile lists the devices it runs on, so each new Mac or iPhone needs the second flag once.
- In Xcode's UI, open the generated project, choose the scheme and the device, and Run. Xcode does the same, and asks before it registers a device.

Debug builds are signed for development and use the development gateway: these are the builds to install on your own devices. Release builds use the production gateway. The iOS app gets its distribution signature when an archive is exported ([The iOS app](#the-ios-app)), and the Mac app needs Developer ID ([The Mac app](#the-mac-app)).

### Deploy your gateway

The gateway is a Cloudflare Worker, deployed with the `cf` CLI that `npm ci` installs. `gateway/modes.ts` has a mode for each kind of build: `sandbox` for Debug builds and `production` for Release builds. Each mode has a Worker name, two rate-limit namespace IDs (`clientNamespace`, `notifyNamespace`), which must be unique among your account's rate limiters (change one that collides), and whether Workers Logs keep its logs.

```sh
cd gateway
npm ci
npx cf auth login --mode sandbox   # every cf command here needs a mode
npm run secrets -- sandbox --apns-key ~/AuthKey_<id>.p8 --team <Team ID> --apps <bundle ID>   # writes secrets.sandbox.json (ignored by git, mode 0600)
npx cf deploy --mode sandbox --secrets-file secrets.sandbox.json
curl https://denrei-gateway-sandbox.<your-subdomain>.workers.dev/v1/healthz   # ok
cd ..
```

The Worker is served under your account's workers.dev subdomain, with the mode's Worker name (`denrei-gateway-sandbox`). A new subdomain can take a few minutes before its TLS certificate works; until then `curl` fails with a TLS error.

Every `cf` command run in `gateway/` evaluates `cloudflare.config.ts`, so each one needs `--mode`, `cf auth login` included. The configuration refuses a mode other than `sandbox`, `production`, `test` and `development`. `cf build` and `cf deploy` without `--mode` use Vite's default mode, `production`, which the configuration can't tell from an explicit one: always pass it. The package scripts (`npm run deploy:sandbox`, `npm run deploy:production`) do.

The secrets file has two keys and what notifications need. `npm run secrets -- <sandbox|production>` keeps what an existing file has, and makes the keys otherwise. The first deploy needs `--secrets-file`; later deploys (`npm run deploy:sandbox`) keep the secrets. `cf deploy` refuses a Worker that lacks a secret the configuration declares: one that has only some of them takes `--secrets-file` once more.

- **`LIMIT_KEY`** names the rate-limit counters. They last a minute, so replacing the key costs nothing.
- **`NOTIFY_KEY`** is the key that the apps seal their push tokens to. The script prints its public key, which goes into `ios/Config/Local.xcconfig` ([Local settings](#local-settings)). Back the file up: with a new key there are no notifications until the app is built and installed again.
- **The APNs key** is made in the developer portal (Certificates, Identifiers & Profiles > Keys, with Apple Push Notifications service on), and its `.p8` file can be downloaded once. Give the script the file, your Team ID and the iOS app's bundle ID. Without them everything but notifications to iPhone and iPad works: the file says `unset` for each.
- **The FCM key** is the JSON key file of a Google service account in your Firebase project, whose only permission needs to be sending messages (`cloudmessaging.messages.create`). Give the script the file with `--fcm-key`, and the Android app's package name with `--apps`, after the bundle ID and a comma. Without it there are no notifications to Android.

The sandbox gateway keeps Workers Logs: `npx cf observability tail --mode sandbox --worker denrei-gateway-sandbox` follows them, one line per relay request, notification or host connection, with the Worker's reason when it refuses one. [gateway/README.md](../../gateway/README.md) describes the endpoints, the configuration and the rate limits.

### Local settings

Each project reads your values from `Config/Local.xcconfig`, which git ignores. Copy it from the example next to it:

```sh
cp ios/Config/Local.xcconfig.example ios/Config/Local.xcconfig
cp mac/Config/Local.xcconfig.example mac/Config/Local.xcconfig
```

| File | Setting | Value |
| --- | --- | --- |
| both | `DEVELOPMENT_TEAM` | Your Team ID |
| both | `DENREI_GATEWAY_URL_DEVELOPMENT`, `DENREI_GATEWAY_URL_PRODUCTION` | Your gateways, written `https:/$()/host` (`$()` keeps `//` from starting a comment). Debug builds use the development one, Release builds the production one. Empty (the default in `Base.xcconfig`) means none: the iOS app then works on the local network only, and so does the Mac app unless its daemon's `relay.gateway` names one. The Mac app's gateway must be `https` to a public host name, which workers.dev is |
| `ios/` | `DENREI_NOTIFY_KEY_DEVELOPMENT`, `DENREI_NOTIFY_KEY_PRODUCTION` | Optional: your gateways' public notification keys, as `npm run secrets` prints them. Empty: the app has no notifications |
| `ios/` | `DENREI_BUNDLE_PREFIX` | The iOS app's bundle ID; the extensions, App Groups and keychain group follow from it |
| `mac/` | `DENREI_MAC_BUNDLE_ID` | The Mac app's bundle ID |
| `mac/` | `CODE_SIGN_IDENTITY` | `Apple Development` for Debug builds signed by your team |
| `mac/` | `CODE_SIGN_STYLE[config=Release]`, `CODE_SIGN_IDENTITY[config=Release]` | Optional: Developer ID signing by hand for Release builds made in Xcode itself. `mac/scripts/release.sh` passes its own signing settings ([The Mac app](#the-mac-app)) |
| `mac/` | `DENREI_DAEMON_BINARY` | Optional: another `denrei` to bundle, such as a debug build |
| `mac/` | `DENREI_SPARKLE_FEED_URL`, `DENREI_SPARKLE_PUBLIC_KEY` | Optional: in-app updates, from your own appcast (`https:/$()/…`), with updates signed with your own EdDSA key, whose public key goes here (a `//` in it too is written `/$()/`). Empty by default: the app then has no updater ([Updating Denrei for Mac](#updating-denrei-for-mac)). The official ones are for the official releases only |

Give both apps the same gateways: the iOS app sends its requests to the gateway it was built with, and they reach a Mac only through the gateway that Mac's daemon is connected to. Xcode reads `Local.xcconfig` at every build, so a change to it needs no new `xcodegen generate`.

### Build and install Denrei for Mac

```sh
(cd daemon && cargo build --release)          # the daemon a Debug build bundles
cd mac
xcodegen generate
xcodebuild -project DenreiMac.xcodeproj -scheme DenreiMac -configuration Debug \
  -destination 'platform=macOS' -derivedDataPath build/dd \
  -allowProvisioningUpdates -allowProvisioningDeviceRegistration build
ditto "build/dd/Build/Products/Debug/Denrei.app" "/Applications/Denrei.app"
open "/Applications/Denrei.app"
cd ..
```

It then starts as in [1](#1-install-the-mac-app), from step 2.

- **Keys and pairing.** A Debug build signed by your team has a team identifier, so its daemon works as a release's does: it keeps the host keys in the login keychain, and takes pairing only from the app ([06-security](06-security.md#control-socket)).
- **Debugger.** Unlike a release, a Debug build of the app carries `get-task-allow`, so a debugger running as you can attach to it.
- **Internet path.** Once the daemon has proved its key to the gateway, the menu says "On · local network and internet".

[mac/README.md](../../mac/README.md) describes the build in detail: Debug builds without a team, the bundled daemon's architectures, Release builds and the tests.

`denrei daemon` also runs on its own, without the Mac app, for development. It then uses the gateway its `relay.gateway` or `--gateway` gives, and offers the local path only without one. When one is already running, the Mac app uses it instead of starting its own, and its menu says "Using a daemon started elsewhere"; its hub setting then can't be changed, since it reaches only a daemon the app starts.

### Build and install the iOS app

```sh
scripts/build-rtc-xcframework.sh           # the app's Rust library, in ios/build/DenreiRtc.xcframework
cd ios
xcodegen generate
xcodebuild -project Denrei.xcodeproj -scheme Denrei -configuration Debug \
  -destination 'platform=iOS,name=<device name>' -derivedDataPath build/dd \
  -allowProvisioningUpdates -allowProvisioningDeviceRegistration build
xcrun devicectl device install app --device '<device name>' build/dd/Build/Products/Debug-iphoneos/Denrei.app
cd ..
```

The device must be connected (by cable, or on the same network after the first connection) and unlocked. `xcrun devicectl list devices` lists the devices and their names. Instead of the last two commands, you can run the `Denrei` scheme on the device from Xcode.

The package DenreiKit has the app's Rust library, `denrei-ios`, as the binary target `DenreiRtc`, which its `DenreiAppCore` links. It has the device core (`denrei-device`), the internet path (`denrei-rtc`) and what an app makes of the Mac's messages (`denrei-app`) in one, since two Rust static libraries in an app clash. It is an xcframework with a slice for iOS devices, one for the simulator and one for macOS (arm64), which `swift test` and `denrei-swift-dev` use.

- **When to build it.** Before `swift build`, `swift test`, `xcodegen` or `xcodebuild`, and again after `denrei-device`, `denrei-rtc`, `denrei-app` or `denrei-ios` changes.
- **Size.** The library is built for size with full LTO, but for the app's core and `serde_json`, which every message of a Mac goes through and which are built for speed. It is about 3.5 MB of the app's executable as installed, which has about 8.8 MB (stripped, as an archive build does; a plain `xcodebuild build` keeps the symbols, which about doubles it). The extensions don't link it.

#### A release build on your iPhone

```sh
ios/scripts/install.sh <build number>      # from the repository root
```

It builds the app from the checkout as it is released, on the production gateway, checks it and installs it on the iPhone or iPad over Wi-Fi, or a cable. It runs `scripts/build-rtc-xcframework.sh`, then `ios/scripts/archive.sh` for `release-testing` ([The iOS app](#the-ios-app)), then `xcrun devicectl device install app`, and looks at what the device has afterwards. The app is updated in place, and keeps its pairings.

- **The device** is registered to the team and paired with this Mac, and the Mac can reach it. The script looks for it first. When it isn't there, nothing is built, and nothing is ever uploaded. With more than one, `DENREI_DEVICE` names one.
- **The team** is the one in `ios/Config/Local.xcconfig`, or `DEVELOPMENT_TEAM`.
- **The build number** is that of the next upload ([Build numbers](#build-numbers-of-the-ios-app)).

A device the Mac can't reach gets the app through TestFlight, which takes an upload and Apple's processing.

### Build and install the Android app

It needs no account. [android/README.md](../../android/README.md) says what to install, and where your gateway goes.

```sh
cd android
./gradlew :app:installDebug      # on the device connected with USB debugging on
cd ..
```

Over Wi-Fi, `android/scripts/install.sh` installs the Release build, on the production gateway and signed with the Mac's debug key, on a phone that is paired with adb and has wireless debugging on ([On a phone over Wi-Fi](../../android/README.md#on-a-phone-over-wi-fi)).

### Running the iOS app in the simulator

Without a device, the app runs in the simulator. There is no Secure Enclave there, so it uses a software key in the Keychain. The simulator shares the Mac's network, so it finds a daemon on the same Mac over the local path. A Debug build takes a pairing link from the launch environment, because the simulator can't scan a QR code:

```sh
cd ios
xcodebuild -project Denrei.xcodeproj -scheme Denrei -destination 'generic/platform=iOS Simulator' \
  -derivedDataPath build/dd build ARCHS=arm64 CODE_SIGN_IDENTITY=-
xcrun simctl install booted build/dd/Build/Products/Debug-iphonesimulator/Denrei.app
SIMCTL_CHILD_DENREI_PAIR_LINK='<pairing link>' xcrun simctl launch booted com.example.denrei   # your DENREI_BUNDLE_PREFIX
cd ..
```

The link is the one **Copy Link** copies below the QR code (in the Mac app's **Pair a New Device…**, or by `denrei pair` with an unsigned daemon). The app takes it as a link opened from outside: it stops at the step that asks whether to pair, and goes on only after **Continue**.

### Running the Android app in the emulator

An emulator has a network of its own, where the app may not find a Mac. `scripts/android-emulator.py` runs a daemon with fake agents in a temporary directory, tells a debug build of the app where that is, and opens a pairing link in it; confirm the words in the app. Its header says how to build what it needs, and `scripts/fake_agents.py` which instructions the agents know (`approve: ls` asks for an approval). With `--notify` it runs the gateway Worker too, and hands the app what the Worker sends to FCM.

### Trying it without the app

The development client pairs and connects like a device, over the local path.

- **Builds.** It exists only in builds with the Cargo feature `dev-client`, which the release checks refuse, and `denrei pair` needs a daemon that isn't signed with a team identifier, as a `cargo` build is.
- **Next to Denrei for Mac.** Only one daemon runs per data directory, and a `cargo` build refuses to make key files where Denrei for Mac keeps keys in the login keychain for the same directory. On a Mac where Denrei for Mac runs, give these terminals a directory of their own with `DENREI_HOME`.

Build it, and put `daemon/target/debug` on `PATH`:

```sh
cargo build --manifest-path daemon/Cargo.toml --features dev-client   # daemon/target/debug/denrei
denrei init                                    # once: the host keys and the config file
denrei daemon                                  # terminal 1
denrei pair                                    # terminal 2: prints a link below the QR code
denrei dev-client --pair '<link>' --name test  # terminal 3: confirms the words itself; answer y at denrei pair
denrei dev-client --device                     # the session list and commands, over the local path
```

Without `--device`, `denrei dev-client` talks to the daemon over the local control socket instead, with no pairing ([README](../../README.md#the-host-side-in-a-terminal)). `/help` lists its commands.

### End-to-end checks

The scripts in `scripts/` run a daemon in a temporary directory, and never touch your own Denrei, Claude Code or Codex setup. Each one's header says how to build what it needs. Those that play the device with `denrei dev-client` (`local-e2e.py`, `attach-e2e.py`, `launch-e2e.py`, `transcript-e2e.py`, `notify-e2e.py`) need a build with `--features dev-client`, and stop with that advice when the binary lacks it; the `e2e-unsignaled-classes` build of `internet-e2e.py` includes the feature.

| Script | Checks |
| --- | --- |
| `local-e2e.py` | Pairing and connecting over the local path, resuming a channel after a broken connection, revoking a device (which is told so on its next connection), and a device unpairing itself |
| `attach-e2e.py`, `attach-e2e-swift.py` | Images: uploads, their paths in instructions, reads allowed and refused, and the agent's images. `attach-e2e.py` also sends a video, with a `denrei-video` it builds, and opens a page that a reply names, with its image |
| `launch-e2e.py`, `launch-e2e-swift.py` | Launching sessions from a device, with fake `claude` and `codex` commands; `launch-e2e.py` also drives a launched Claude session through the daemon's stream-json process (its `initialize` and the `PreToolUse` hook it calls back, an approval allowed for the session, settings in place, a stop, a command that goes on in the background over one, read and then ended, the idle release and the resume after it, `session.release` at once, after a turn and with an interrupt, each said done only once the process has exited, the conversation opened at the Mac while released and during a turn, shown in the Claude desktop app and answered there, a terminal closed for the device while idle, once done and for a resume, one that doesn't go and one that comes back, `denrei resume` listing it and opening it in its directory with the daemon's Claude directory, during a turn only with `--interrupt`, a daemon killed mid-turn); it lists a session's slash commands (Claude Code's and Codex's), sends one for the model, runs `/context`, `/usage`, `/btw` and `/compact`, asks in a side chat of each agent during a turn, and drives launched Codex sessions as threads on a fake resident app-server (`codex app-server proxy`, over its WebSocket): instructions queued during a turn, approvals decided on the device and answered at the Mac first, a stop and the end of the command the turn waited for, a command left in the background read and ended, settings and modes per turn, Codex's `/diff`, `/review` and `/compact`, a daemon restart mid-turn, End during a turn with a command running, a thread another app has open refused and gone on with in a copy, a thread the Codex app holds; it takes an ended Codex session off the list (`session.close`), lists the past conversations of a directory and resumes a closed session of each agent (`launch.history`, `launch.start` with `resume`), and reads Claude Code's models from it |
| `transcript-e2e.py` | A conversation open at the Mac: what is said there reaches the device as the transcript is written, the final reply once, and an instruction sent meanwhile is delivered once it is closed there |
| `internet-e2e.py` | The internet path on one machine, through the gateway Worker run locally |
| `notify-e2e.py` | Notifications through the gateway Worker run locally, up to what APNs and FCM would get: an approval, a turn's end and a failure told while the device is away, and what tells nothing |
| `device-e2e.py` | The apps' device core (`denrei-device`), in a terminal client: pairing, a cancel, connections broken while events stream, a kept channel, how much of the Mac is in use, a Mac forgotten while it is away, a revocation; with `--internet`, pairing and connecting over the internet path, and moving between the paths; with `--unreachable`, what it says when the Mac or the gateway is away |
| `check-release-build.sh` | That a `denrei` binary has no test switch: neither the `e2e-unsignaled-classes` nor the `dev-client` feature |

The `-swift` variants play the device with `denrei-swift-dev`, a terminal client built on the app's Swift package and the device core in it, so the iOS app's commands, its images and its way into the core are checked against the daemon as well. `scripts/local-e2e.py` runs the steps of [Trying it without the app](#trying-it-without-the-app) with `denrei dev-client`, and also checks that revoking the device ends its live connection.

`scripts/internet-e2e.py` checks the internet path on one machine, through the gateway's relay. It runs the gateway Worker itself in workerd (`scripts/real_gateway.py` starts `gateway/scripts/local-worker.mjs` and gives its URL; it needs Node.js and `npm ci` in `gateway/`), and a daemon that keeps its relay connection to it.

- **The offer.** The device pairs over the local path, which gives it its grant. Its `rtc.offer` then goes through the relay, the daemon's `rtc.answer` comes back as the reply, and the data channel opens over loopback and carries the channel handshake to a `welcome`.
- **Status.** The daemon's status and `denrei status` report the relay, and `denrei doctor` the internet path's last attempt.
- **Moving a channel.** While events stream, the channel moves from the internet path to the local one, and after a broken connection back to a new data channel, each time without a handshake; every event arrives once, in order.
- **Offline.** Once the daemon has stopped, the relay answers that the Mac is offline.

Loopback candidates are refused outside test builds, so the daemon and the device are built with the `e2e-unsignaled-classes` feature, apart from the usual outputs:

```sh
cargo build --manifest-path daemon/Cargo.toml --features e2e-unsignaled-classes --target-dir daemon/target/e2e
python3 scripts/internet-e2e.py daemon/target/e2e/debug/denrei            # the device is denrei dev-client
cargo build --manifest-path daemon/Cargo.toml -p denrei-device --example device --features e2e-unsignaled-classes --target-dir daemon/target/e2e
python3 scripts/device-e2e.py daemon/target/e2e/debug --internet          # the device is the apps' core
```

### The two apps against each other

The iPhone's app and Android's make the same of what a Mac says. The scenarios in [protocol/scenarios](../../protocol/scenarios/README.md) hold them to it: each is a conversation as a list of messages and of what the user does, with what has to show after each step, and both apps' unit tests play them.

`scripts/scenarios.py compare` goes further than what somebody thought of. It makes random scenarios, plays them in both apps and compares what they show after every step; with `--log` it also plays the events this Mac's Denrei has stored, from a copy that is deleted afterwards, and says only where the apps differ. `scripts/scenarios.py record` writes what the scenarios expect, from the iPhone's app. `scripts/scenarios.py speed` says how long each app takes for a long conversation, compiled as a release, without drawing it.

Both apps are on `denrei-app`, so what differs is how each hands things over and keeps what it is told. For a change to `denrei-app` itself, `compare --against <checkout>` plays the scenarios in the iPhone's app of another checkout, one of an earlier commit, in place of Android's.

### How the screens look

`scripts/screens.py take <directory>` draws both apps' screens as the code is, and `scripts/screens.py compare <before> <after>` lists the pictures that differ between two versions and shows each one before, after and where it differs. The pictures aren't kept in the repository: fonts and controls change with the system they are drawn on, so both versions are drawn on one Mac.

- **After every step of the scenarios,** the session or the list, drawn by the apps' unit tests in one to two minutes. Android's run on Robolectric, which has Android's own drawing code, without an emulator; Roborazzi takes the picture, sheets and menus included. Both are libraries of the tests only.
- **What is opened by tapping.** Android's tests open the sheets and menus on a made-up Mac; a dialog with a text field isn't among them, since it never settles there. The iPhone's are the UI tests of `DenreiScreens`, in simulators the script makes and deletes: with `--taps`, a quarter of an hour. About one in four of these differs from one time to the next, by the clock, the cursor or where a scroll stopped, so they are looked at rather than relied on.
- `--look ja-dark` draws another language and look: `en` or `ja`, and `light`, `dark` or `large`.

Pictures don't show what moves, such as scrolling, the keyboard or an animation.

## Releasing

The official builds ([ADR-0011](../adr/0011-official-builds-and-push-gateway.md)) are made with the scripts below, from a clean checkout with the setup of [Building it yourself](#building-it-yourself). Each one refuses to run without the values it needs, and refuses the examples in the repository (the team `ABCDE12345`, bundle IDs under `com.example`, gateways under `example` or `.invalid`).

| Step | What it needs |
| --- | --- |
| Deploy the production gateway | A Cloudflare account |
| Archive and export the iOS app (`ios/scripts/archive.sh`), and upload it | The Apple Developer Program: the team, the App IDs and App Groups, distribution signing; an app record in App Store Connect |
| Sign, notarize and staple the Mac app (`mac/scripts/release.sh`) | The Apple Developer Program, as an Account Holder or Admin, with the account added in Xcode; or, signing by hand, a Developer ID Application certificate and notarization credentials. The appcast's URL and the public EdDSA key |
| Publish the Mac app (`mac/scripts/publish.sh`) | The EdDSA private key, the GitHub CLI signed in with write access to the repository, and a clone of the Homebrew tap |
| Sign the Android app (`android/scripts/release.sh`) | The Android signing key and its password; the production gateway, its notification key and a Firebase project |
| Publish the Android app (`android/scripts/publish.sh`) | The GitHub CLI signed in with write access to the repository |
| The checks that need no account | `ios/scripts/archive.sh --verify <archive>`, `mac/scripts/release.sh --local-check`, `mac/scripts/publish.sh --dry-run`, `android/scripts/release.sh --unsigned`, `scripts/check-release-build.sh`, `scripts/third-party-notices.py --check` |

The apps for the Mac, the iPhone and Android share their version numbers: those released together have the same one, the number after the highest that any of them was released with, so one that is behind skips some. One released by itself takes the number after its own last release. The version is `MARKETING_VERSION` in `mac/project.yml` (with `version` in `daemon/Cargo.toml`) and in `ios/project.yml`, and `appVersion` in `android/app/build.gradle.kts`.

### Before the first release (once)

1. The [Apple Developer setup](#apple-developer-setup-once), with the release values in `ios/Config/Local.xcconfig` and `mac/Config/Local.xcconfig`: your bundle IDs, your team, and `DENREI_GATEWAY_URL_PRODUCTION`.
2. An app record in App Store Connect for the iOS bundle ID.
3. For the Mac app, one of two ways:
   - **Xcode signs.** The Apple Developer account added in Xcode (**Settings > Accounts**), with the Account Holder or Admin role, which Developer ID needs. Xcode makes the Developer ID Application certificate the first time, and notarizes with the same account. Nothing else to set up.
   - **Signing by hand.** A Developer ID Application certificate (with its private key) in the login keychain, and notarization credentials in the keychain: `xcrun notarytool store-credentials <profile name>`, with an App Store Connect API key or an app-specific password. This suits a machine without Xcode's account, such as CI.
4. The app icon: `ios/Denrei/Resources/Assets.xcassets/AppIcon.appiconset` has a 1024×1024 PNG for the light, dark and tinted appearances, named in its `Contents.json` and drawn from the SVGs in `ios/design/`. Replace all three to change it. App Store Connect refuses an app without one, and `archive.sh` stops before archiving.
5. The production gateway, deployed as in [Deploy your gateway](#deploy-your-gateway), with `production` for `sandbox`:

   ```sh
   cd gateway
   npm run secrets -- production --apns-key ~/AuthKey_<id>.p8 --team <Team ID> --apps <bundle ID>
   npx cf deploy --mode production --secrets-file secrets.production.json
   curl https://denrei-gateway.<your-subdomain>.workers.dev/v1/healthz        # ok
   cd ..
   ```

   The production gateway keeps no request logs, for the App Privacy answer [below](#privacy): `cloudflare.config.ts` turns its Workers Logs, traces and Logpush off on every deploy (`logs` in `gateway/modes.ts`). After the first deploy, check in the Cloudflare dashboard that the Worker's Workers Logs are off and that no Logpush job takes its requests. The dashboard's live view shows live logs without keeping them; `npx cf observability tail` needs Workers Logs, so it works only for the sandbox gateway.

   Its secrets are in `secrets.production.json` (ignored by git, mode `0600`) and in Cloudflare, which doesn't show them again. Back the file up: released apps have the public half of its `NOTIFY_KEY` built in ([Deploy your gateway](#deploy-your-gateway)). Later deploys (`npm run deploy:production`) keep them.
6. The update signing key, for the Mac app's in-app updates ([The update signing key](#the-update-signing-key)), on the Mac that publishes releases:

   ```sh
   mac/scripts/release.sh --local-check     # resolves the Sparkle package, with its tools, into mac/build/spm
   mac/build/spm/artifacts/sparkle/Sparkle/bin/generate_keys --account denrei     # makes the key in the login keychain, prints the public key
   mac/build/spm/artifacts/sparkle/Sparkle/bin/generate_keys --account denrei -x denrei-sparkle.key   # the backup: keep it off this Mac, then delete the file
   ```

   Put the public key and the appcast in `mac/Config/Local.xcconfig`: `DENREI_SPARKLE_PUBLIC_KEY = <the key>` (a `//` in it written `/$()/`) and `DENREI_SPARKLE_FEED_URL = https:/$()/denrei.hsbrysk.dev/appcast.xml`.
7. The Homebrew tap: a public repository `be-hase/homebrew-tap` with a `Casks/` folder, cloned on the Mac that publishes releases. `mac/scripts/publish.sh` writes `Casks/denrei.rb` into the clone ([Publishing the Mac app](#publishing-the-mac-app)).
8. The [Android signing key](#the-android-signing-key), and the release values in `android/local.properties` ([android/README.md](../../android/README.md)).

### The iOS app

```sh
scripts/build-rtc-xcframework.sh          # the app's Rust library, without test features
DEVELOPMENT_TEAM=<team ID> DENREI_EXPORT_OPTIONS=<path>/ExportOptions.plist DENREI_BUILD_NUMBER=<n> \
  ios/scripts/archive.sh                  # ios/build/release/Denrei.xcarchive and export/
```

| Variable | Meaning |
| --- | --- |
| `DEVELOPMENT_TEAM` | Required. Your team ID |
| `DENREI_EXPORT_OPTIONS` | Required. An export options plist: `method` `app-store-connect`, or `release-testing` for an ad hoc build that installs on the team's registered devices (`xcrun devicectl device install app --device <id> Denrei.ipa`) with the production gateway, and optionally `teamID` (which must match). The script exports with a copy whose `destination` is `export` and whose `manageAppVersionAndBuildNumber` is `false`, so it never uploads, and the build number is the one given |
| `DENREI_BUILD_NUMBER` | The build number of the app and of every extension, which App Store Connect wants higher for each upload of a version ([Build numbers](#build-numbers-of-the-ios-app)). Without it, the project's `CURRENT_PROJECT_VERSION` |
| `DENREI_ASC_KEY_PATH`, `DENREI_ASC_KEY_ID`, `DENREI_ASC_ISSUER_ID` | An App Store Connect API key, for signing without an account signed in to Xcode |

Before archiving, the script refuses:

- a Rust library with the end-to-end switch;
- a Rust library built from another `daemon/Cargo.lock` or other manifests than the checkout's: `scripts/build-rtc-xcframework.sh` writes their digest, with the Rust toolchain's version, next to the XCFramework (`ios/build/DenreiRtc.inputs.sha256`), so the library has the crates the [third-party notices](#third-party-notices) list;
- a Release configuration with `DEBUG` or testability;
- a missing app icon;
- [third-party notices](#third-party-notices) out of date.

It archives the Release configuration with automatic signing (`-allowProvisioningUpdates`); the archive is signed for development, and the export signs it for distribution. It checks the archive, exports it to `export/`, and checks the `.ipa`:

- the app and its three extensions (the share extension, the widgets and the notification extension) have the same version and build number, and each has its privacy manifest with both API categories;
- the app leaves its encryption to be declared in App Store Connect ([Export compliance](#export-compliance)), declares its usage strings and its Bonjour service, and carries the checkout's `ThirdPartyNotices.txt`;
- no executable or dylib has the end-to-end switch or a Debug-only hook (Debug builds read a pairing link, a session to open and the demo screens from the launch environment; Release builds don't contain that code), and there is no debug dylib;
- in the `.ipa` only: the signatures verify, every bundle is signed by an Apple distribution identity and has no `get-task-allow`.

The `.ipa` it checked is the one to upload, with Transporter or `xcrun altool --upload-app`. `ios/scripts/archive.sh --verify <archive or .ipa>` runs the same checks: on an archive without the signature checks, on an `.ipa` with them. Release builds strip symbols when archiving and keep them in the archive's dSYMs; bitcode no longer exists.

#### Build numbers of the iOS app

The build number goes up with each upload to App Store Connect, whole numbers for `main`: 1, 2, 3. A build installed from the Mac carries the number that the next upload would have. A build of an experimental branch has a number with a period after the last one of `main`, such as 1.1 and then 1.2 after 1, so it never takes the number of `main`'s next build.

#### TestFlight and review

In App Store Connect, the build goes to TestFlight, then to review. What goes to review is tried from TestFlight first. The privacy and export compliance answers for the builds are below; the record's texts, screenshots and review notes are in [ios/AppStore/](../../ios/AppStore/README.md).

### Privacy

Each bundle (the app and its three extensions) has a `PrivacyInfo.xcprivacy`:

- No tracking and no tracking domains. Two collected data types, Device ID (`NSPrivacyCollectedDataTypeDeviceID`) and Other Data Types (`NSPrivacyCollectedDataTypeOtherDataTypes`), each not linked to the user, not used for tracking, for App Functionality: the answer below.
- APIs that need a reason:
  - file timestamps, `C617.1`: the sizes and modification dates of files in the app's container and its App Groups (caches, queues and lock files), read to age and bound them;
  - user defaults, `CA92.1` (the app's own settings) and `1C8F.1` (the App Group suites the app shares with its own extensions).

  Every target links DenreiKit, so each one declares the same. In the Rust library, which only the app links, `fstat` comes from Rust's standard library: Denrei's own code reads no file's metadata, and the standard library's backtrace printer, which reads the loaded images, runs only on a panic while another panic unwinds, or with `RUST_BACKTRACE` set, which the apps never set.
- The automatic recognition language follows the keyboard last used in the app (the notification iOS posts when it changes). It doesn't read the list of active keyboards, an API that needs a reason.

The App Privacy answer in App Store Connect, and the manifests' `NSPrivacyCollectedDataTypes`, must match each other and what the gateway keeps. The facts:

- Content goes to the user's own Mac, sealed or over an end-to-end encrypted channel.
- A notification goes from the Mac through the gateway and Apple's push service, only while the user has them on. What it says is sealed to the device. The gateway opens the device's push token to hand it to APNs, and keeps neither ([gateway/README.md](../../gateway/README.md#notifications)). It counts requests for about a minute under HMACs of the token and of the Mac's public key.
- The gateway's relay forwards each sealed request to the Mac at once, and its reply back, and keeps neither. It stores nothing: its state is in memory, for about a minute. It counts requests for its rate limits under the device's public key, and under an HMAC of the client's IPv4 address or IPv6 /64 made with a key only the gateway holds ([gateway/README.md](../../gateway/README.md#rate-limits)). It also remembers each request's random id for about two minutes, to refuse a replay.
- Its log lines have no keys, grants, addresses or messages, and with Workers Logs and Logpush off nothing keeps them.

The counters outlive the request that made them, so the official builds count them as collected data, each not linked to the user and not used for tracking, for App Functionality (which covers preventing abuse): **Device ID** for the counters under the device's public key, and **Other Data Types** for those under an HMAC of the client's IPv4 address or IPv6 /64. That is the answer in App Store Connect, and every manifest declares it; `ios/scripts/archive.sh` checks that each one declares exactly these two. A publisher whose gateway keeps request logs, or anything else, must reassess the answer and change both.

The usage strings: the camera (scanning the pairing QR code, and photos to send), the microphone and speech recognition (dictation, recognized on the device), Face ID (the app lock and approvals), and the local network, with `NSBonjourServices` `_denrei._tcp`. Photos are picked with the system picker, which runs outside the app and needs no permission, and the app never saves to the photo library, so it has neither photo library usage string.

### Export compliance

The app's use of encryption is declared in App Store Connect, for each build: `ITSAppUsesNonExemptEncryption` isn't in its `Info.plist`. `YES` needs an `ITSEncryptionExportComplianceCode`, which Apple issues only for approved documentation, and an upload without one is refused; `NO` would say that it has no encryption to declare. Besides Apple's CryptoKit (the device's keys, notifications), it contains encryption of its own: the device core has the handshake, the channel and the sealed messages (P-256 ECDH and ECDSA, HKDF-SHA256, AES-256-GCM, HPKE), and denrei-rtc implements DTLS for the internet path's data channel, with its own ciphers. All of it uses standard algorithms, for the app's own communication.

The answers in App Store Connect:

- The app uses encryption: yes.
- The algorithms: "Standard encryption algorithms instead of, or in addition to, using or accessing the encryption within Apple's operating system". None are proprietary.
- Availability in France: distribution there needs a French encryption declaration uploaded to App Store Connect; without one, leave France out of the app's availability. No document is asked for elsewhere.

If the publisher confirms that the finished app meets the EAR's mass-market criteria and is eligible for License Exception ENC under §740.17(b)(1), it is mass-market encryption software (ECCN 5D992.c) that needs no classification request and, since 2021, no annual self-classification report. This is the project's understanding, not legal advice: check Apple's current questions and the regulations before submitting.

### The Mac app

```sh
# Xcode signs and notarizes:
DEVELOPMENT_TEAM=<team ID> DENREI_BUILD_NUMBER=<n> mac/scripts/release.sh
# Signing by hand:
DEVELOPMENT_TEAM=<team ID> DENREI_DEVELOPER_ID='Developer ID Application: <name> (<team ID>)' \
NOTARY_PROFILE=<profile name> DENREI_BUILD_NUMBER=<n> mac/scripts/release.sh
# Either way: mac/build/release/denrei-mac-<version>.zip
```

| Variable | Meaning |
| --- | --- |
| `DEVELOPMENT_TEAM` | Required. Your team ID |
| `DENREI_DEVELOPER_ID` | Signing by hand. The signing identity, as `security find-identity -v -p codesigning` lists it; it must be a Developer ID Application identity of that team, in the keychain |
| `NOTARY_PROFILE` | Signing by hand. The `notarytool` keychain profile |
| `DENREI_BUILD_NUMBER` | The build number (`CFBundleVersion`): one to three numbers separated by periods; for a release on the official appcast, a whole number above every build it lists ([Build numbers](#build-numbers)). Without it, the project's `CURRENT_PROJECT_VERSION` |
| `DENREI_NOTARY_WAIT` | When Xcode signs: how long to wait for the notary service, in seconds. 3600 by default |
| `DENREI_SPARKLE_FEED_URL`, `DENREI_SPARKLE_PUBLIC_KEY` | Required, here or in `mac/Config/Local.xcconfig` (the environment wins): the appcast's `https` URL and the base64 EdDSA public key. The script refuses a release without them, or with the examples |

The two variables for signing by hand go together: the script refuses one without the other. Without any, Xcode signs.

The script:

1. Checks that the [third-party notices](#third-party-notices) are up to date, that it has the appcast and its key, and, for the official appcast, that the build number is above every build in `site/appcast.xml`. Then it builds the universal daemon (`mac/scripts/build-universal-daemon.sh`, which needs the Rust targets `aarch64-apple-darwin` and `x86_64-apple-darwin`), with `--release`, and checks that it has no test switch, neither `e2e-unsignaled-classes` nor `dev-client` (`scripts/check-release-build.sh`; the build phase also fails a Release build with one).
2. Archives the Release configuration with the hardened runtime, with the Sparkle package resolved into `mac/build/spm`. A build phase (`mac/scripts/prepare-sparkle.sh`) removes Sparkle's XPC services, which only sandboxed apps use, and signs Sparkle's helpers (`Autoupdate`, `Updater.app`) and then Sparkle itself; another signs the daemon in `Contents/Helpers/denrei`; `denrei-video` next to it, a target of the project, is signed as it is copied there; the app is signed last. Signing by hand, the archive is signed with the Developer ID identity and a secure timestamp. When Xcode signs, the archive has a development signature without a timestamp, and an export signs it again with Developer ID and a timestamp (`-allowProvisioningUpdates` lets Xcode make the certificate); the script checks that export. It also checks that the Sparkle package it built with has the license file the notices carry.
3. Checks the Developer ID app:
   - the signature verifies (`codesign --verify --deep --strict`);
   - the code in it is the app, the daemon, `denrei-video`, Sparkle and Sparkle's two helpers, and nothing else; each has the hardened runtime, a Developer ID signature of the team and a secure timestamp, and none has `get-task-allow`; the app, the daemon and `denrei-video` are universal;
   - Sparkle is the version `mac/project.yml` pins, without its XPC services;
   - the app's `SUFeedURL` and `SUPublicEDKey` are the appcast and key given, and Sparkle's settings are the ones [06-security](06-security.md#updates-of-denrei-for-mac) relies on: automatic checks without a system profile, no package updates, and neither the check before extraction nor the signed appcast, which would leave no way to change the key.
4. Notarizes it:
   - by hand, it submits a zip of the app with `xcrun notarytool submit --keychain-profile "$NOTARY_PROFILE" --wait` and staples the ticket to the app (`xcrun stapler staple`);
   - when Xcode signs, it exports the archive again with the destination `upload`, which sends it to Apple's notary service, then asks for the notarized app (`xcodebuild -exportNotarizedApp`) every 30 seconds until there is one, and staples the ticket to it if it came without one. A rejection shows, with its log, under the archive in Xcode's Organizer window; the script stops asking once `DENREI_NOTARY_WAIT` has passed.
5. Runs the checks of step 3 again on the notarized app, validates the stapled ticket (`xcrun stapler validate`), and checks that Gatekeeper accepts it.
6. Zips the stapled app, and prints the zip's SHA-256.

One release runs at a time in an output directory: a second one stops at once.

Gatekeeper's verdicts, with `spctl -a -t exec -vv "Denrei.app"`:

| Build | Verdict |
| --- | --- |
| Notarized and stapled | `accepted`, `source=Notarized Developer ID` (also offline, from the stapled ticket) |
| Developer ID, not notarized | `rejected`, `source=Unnotarized Developer ID` |
| Ad hoc, or unsigned | `rejected` |

`mac/scripts/release.sh --local-check` needs no account.

```sh
DENREI_SPARKLE_FEED_URL=https://denrei.hsbrysk.dev/appcast.xml DENREI_SPARKLE_PUBLIC_KEY=<a public key> \
  mac/scripts/release.sh --local-check      # mac/build/local-check/Denrei.app
```

1. Like a release, it first checks that the third-party notices are up to date.
2. It builds the same Release app unsigned, with the universal daemon if `mac/build/daemon/denrei` is one built from the checkout's `Cargo.lock` and manifests, and otherwise a release daemon for this Mac, and signs it ad hoc with the hardened runtime and the release entitlements: Sparkle's helpers and Sparkle first, then the daemon, then the app.
3. It runs the checks that don't need Developer ID:
   - the signature verifies with `codesign --verify --deep --strict`;
   - the code in it is the app, the daemon, `denrei-video`, Sparkle and Sparkle's helpers, each with the hardened runtime and none with `get-task-allow`;
   - the app has its icon (drawn from `mac/design/AppIcon.svg`), its Japanese and the checkout's `ThirdPartyNotices.txt`, and no demo code;
   - Sparkle is the pinned version without its XPC services, and the package has the license file of the notices;
   - the update settings: with `DENREI_SPARKLE_FEED_URL` and `DENREI_SPARKLE_PUBLIC_KEY` in the environment (or in `Local.xcconfig`), they are checked as a release's; without them the app has no updater;
   - the daemon has no test switch.
4. It shows what `spctl` says, which for an ad hoc signature is `rejected`.

### Publishing the Mac app

```sh
DENREI_TAP_DIR=~/src/homebrew-tap mac/scripts/publish.sh --notes notes.md mac/build/release/denrei-mac-<version>.zip
git add site/appcast.xml && git commit -m "Offer Denrei for Mac <version> as an update" && git push    # the website workflow deploys the appcast
(cd ~/src/homebrew-tap && git add Casks/denrei.rb && git commit -m "denrei <version>" && git push)
```

`mac/scripts/publish.sh` publishes the zip that `mac/scripts/release.sh` made, from a clean checkout whose commit is on GitHub. `notes.md` is the release notes, in Markdown: they go to the GitHub release and into the appcast, where the update window shows them.

1. It checks the checkout: no changes, its commit on `main` at GitHub, and its `site/appcast.xml` the one on `main`.
2. It copies the zip, and checks the copy, which is what it publishes. It refuses it unless:
   - it holds `Denrei.app` alone, named as the app's version and build say, with a whole-number build and the official bundle ID;
   - the app's feed is `https://denrei.hsbrysk.dev/appcast.xml`;
   - the app passes `release.sh --verify`, the checks of a Developer ID release after notarization ([The Mac app](#the-mac-app)): the code in it, its signatures and team, Sparkle and the update settings, and an EdDSA public key;
   - Gatekeeper accepts it as notarized Developer ID, and its stapled ticket validates.
3. It checks the appcast: it has neither the version nor the build with another zip, and the build is above every build in it ([Build numbers](#build-numbers)). Only the newest release can be published again, with the same zip, which leaves the appcast as it is.
4. It checks GitHub: the tag `v<version>`, if there is one, is on this commit; the release, if there is one, isn't a draft, and has no other zip, nor this zip's name with another SHA-256.
5. It signs the zip with Sparkle's `sign_update`, and checks the signature with the app's public key (`mac/scripts/check-ed-signature.swift`), so a signature made with any other key stops it.
6. It downloads the previous release's zip, checks that it is the one the appcast names, and checks that its apps accept this one as Sparkle would: the signature verifies with their key, or the new app meets their designated requirement (their team and bundle ID) ([The update signing key](#the-update-signing-key)).
7. It adds the item to the appcast, keeping the earlier items, newest first. Each item has the version, the build number (`sparkle:version`), `sparkle:minimumSystemVersion` 26.0, the release notes, a link to the release's page, and the zip's URL on GitHub Releases with its length and signature.
8. It creates the release `v<version>` at the checkout's commit with the zip (or adds the zip to it), and checks that the release is published, has the zip with its SHA-256, and that its tag is on this commit.
9. Only then it writes `site/appcast.xml`, and the Homebrew cask `Casks/denrei.rb` into `DENREI_TAP_DIR` (without it, `mac/build/publish/denrei.rb`), from `mac/homebrew/denrei.rb.template` with the version, the build number and the zip's SHA-256.

The appcast goes live when `site/` reaches `main`, and the cask when the tap is pushed. Until then the release is on GitHub Releases only.

`--dry-run` does all of this and publishes nothing: it runs every check, saying where a real run would stop and going on (it reads from GitHub, and fetches `main`), except that a zip it can't read as one app, with a version and a whole-number build, stops it; it signs, and prints the release command, the new appcast and the cask, with copies in `mac/build/publish/dry-run/`. It exits 1 if a real run would have refused.

| Variable | Meaning |
| --- | --- |
| `DENREI_SPARKLE_KEY_FILE` | A file with the EdDSA private key, as `generate_keys -x` exports it |
| `DENREI_SPARKLE_PRIVATE_KEY` | The key itself, for CI; handed to `sign_update` on its standard input |
| `DENREI_SPARKLE_KEY_COMMAND` | A command that prints the key, such as a password manager's command-line tool reading the exported file. `publish.sh` runs it with `bash` and hands its output to `sign_update` on its standard input, without writing it to a file |
| `DENREI_SPARKLE_ACCOUNT` | Without either: the keychain item `generate_keys` made for this account, `denrei` by default (another one for a new key, [The update signing key](#the-update-signing-key)) |
| `DENREI_SPARKLE_BIN` | Sparkle's tools; by default those of the package `release.sh` resolved, `mac/build/spm/artifacts/sparkle/Sparkle/bin` |
| `DENREI_TAP_DIR` | A clone of `be-hase/homebrew-tap`, which gets `Casks/denrei.rb` |

#### Immutable releases

The repository has GitHub's immutable releases on: once a release is published, its tag and its zip can't be changed or removed, and GitHub attests to them. `publish.sh` creates a release with its zip in one step (`gh release create`), which this allows. A published release can't take a zip later, and a wrong zip is fixed by a new version, never by replacing it; its notes can still be edited.

#### Build numbers

Sparkle compares build numbers (`CFBundleVersion`), not versions: the app offers an update only when its build number is above the app's own, and installs none that would lower it. So build numbers only grow, across all releases: give each release a whole number above the last (`DENREI_BUILD_NUMBER`). `release.sh` refuses one that isn't above every build in the official appcast, and `publish.sh` checks again before it publishes.

#### The Homebrew cask

`brew install --cask be-hase/tap/denrei` installs the release's zip, after checking its SHA-256. The cask:

- names the app `Denrei` and needs macOS 26 (`depends_on macos: :tahoe`);
- declares `auto_updates true`, since the app updates itself;
- has a `livecheck` on the appcast (`strategy :sparkle`);
- quits the app before uninstalling, which stops its daemon;
- lists for `zap` Denrei's data (`~/Library/Application Support/denrei`), configuration (`~/.config/denrei`) and logs (`~/Library/Logs/denrei`), and the app's preferences, caches and HTTP storage under its bundle ID. A cask can't remove keychain items, so the host keys stay in the login keychain ([Updating Denrei for Mac](#updating-denrei-for-mac)).

#### The update signing key

The EdDSA (Ed25519) key that signs every update. The app holds its public key (`SUPublicEDKey`). Sparkle's tools are in `mac/build/spm/artifacts/sparkle/Sparkle/bin` once `release.sh` has resolved the package.

- **Where it is.** Made in the login keychain of the Mac that publishes releases by `generate_keys` ([Before the first release](#before-the-first-release-once)). It is never in the repository, in an `.xcconfig` or in the apps. `publish.sh` reads it from the keychain, which asks the user first. It can live in a password manager alone instead: export it (below), store the file there, delete the keychain item (`Private key for signing Sparkle updates`, account `denrei`), and give `publish.sh` a `DENREI_SPARKLE_KEY_COMMAND` that prints it.
- **The backup.** `generate_keys --account denrei -x <file>` exports it to a file. Keep that copy off this Mac, for example in a password manager, and delete the file. On another Mac, `generate_keys --account denrei -f <file>` imports it into the login keychain.
- **The other key is the team.** An installed app accepts an update signed with its key, or one whose app is signed with Developer ID by the same team, with the same bundle ID ([06-security](06-security.md#updates-of-denrei-for-mac)). So never change the Developer ID team and the key in the same update: the installed apps would refuse it, and could only be updated by hand. A renewed Developer ID certificate of the same team changes neither.
- **Losing it, or a leak.** Replace the key with a release that carries the new one:
  1. Make a new key under another account, and back it up: `generate_keys --account denrei-2`, which prints its public key, then `generate_keys --account denrei-2 -x <file>`.
  2. Put the new public key in `DENREI_SPARKLE_PUBLIC_KEY` (`mac/Config/Local.xcconfig`), and build the next release with `release.sh`, signed by the same team.
  3. Publish it signed with the new key: `DENREI_SPARKLE_ACCOUNT=denrei-2 mac/scripts/publish.sh …`. `publish.sh` sees that the previous release's apps don't have this key, and publishes only when the new app comes from their team; Sparkle accepts it for the same reason.
  4. The apps that install it hold the new key; sign every later release with it.

  A leaked key stays usable, together with control of the website or the GitHub account, against the apps that haven't installed that release yet ([06-security](06-security.md#updates-of-denrei-for-mac)); say so in its release notes.
- **Macs that skip releases.** Sparkle offers a Mac only the newest release. A Mac still on a release from before a change of key accepts a later release only if that release is still from the same team, and one from before a change of team only if it is still signed with the same key. `publish.sh` checks against the previous release only. So once the key has changed, keep the team, and once the team has changed, keep the key; otherwise the Macs that skipped the change are updated by hand.

### The Android app

```sh
DENREI_ANDROID_KEY_COMMAND='<prints the key file>' DENREI_ANDROID_PASSWORD_COMMAND='<prints its password>' android/scripts/release.sh
# android/build/release/denrei-android-<version>.apk
```

`android/scripts/release.sh` runs the unit tests, builds the release (minified, for `arm64-v8a` and `x86_64`), signs it and checks it. The key and the password come from commands, such as a password manager's command-line tool, or from files (`DENREI_ANDROID_KEY_FILE`, `DENREI_ANDROID_PASSWORD_FILE`). What a command prints is in a private temporary directory while the script signs. It refuses:

- a checkout with changes: the app says which commit it is from;
- `android/local.properties` without the production gateway, notification key or Firebase project, or with an example;
- third-party notices that aren't up to date;
- an app that isn't `dev.hsbrysk.denrei` (`DENREI_ANDROID_PACKAGE` for your own), is debuggable, has the hook that tells debug builds where a Mac is, lacks an ABI, or isn't aligned for 16 KB pages;
- an app whose certificate isn't the one in `android/release-certificate.sha256` (`DENREI_ANDROID_CERTIFICATE` for your own key).

`--unsigned` does all but the signing and needs no key, and `--verify <apk>` runs the checks alone. Next to the APK is `denrei-android-<version>-mapping.txt`, which `retrace` needs to read a stack trace of that build: keep it.

The version is `appVersion` in `android/app/build.gradle.kts`. `versionCode` there grows by one with each release: Android installs no lower one over an app.

#### The Android signing key

Android updates an installed app only with one that is signed by the same key. A lost key can't be replaced: everybody would have to remove the app, and with it its pairings, and install it anew. So keep the key and its password in a password manager, with a backup, and no copy on the Mac.

```sh
keytool -genkeypair -storetype PKCS12 -keystore denrei-android.p12 -alias denrei -keyalg RSA -keysize 4096 -validity 18250 -dname CN=Denrei
```

The name in the certificate is in every APK, for anybody to read. `release-certificate.sha256` has the certificate's SHA-256, in lowercase without colons, as `apksigner verify --print-certs` prints it. Whoever has the APK from elsewhere can compare the two.

### Publishing the Android app

```sh
android/scripts/publish.sh --notes notes.md android/build/release/denrei-android-<version>.apk
```

The app is distributed as an APK on GitHub Releases ([ADR-0036](../adr/0036-the-android-app-comes-from-github.md)). `publish.sh` works from a clean checkout whose commit is on GitHub, and runs `release.sh --verify` on the APK first. It refuses an app built from another commit than the checkout's, a version or a version code that isn't above the last release's, and one signed with another key than the last.

The release is `android-v<version>`. It is never GitHub's latest release, which is Denrei for Mac. `--dry-run` runs every check and publishes nothing. Releases are [immutable](#immutable-releases): a wrong APK is fixed by a new version.

The app doesn't update itself, nor say that there is a new version: users install a new APK over the old one, which keeps their pairings.

### Third-party notices

Each app carries the licenses of the code it is built from, in a text file it shows: Denrei for Mac in its menu's **About Denrei > Acknowledgements…** window, the iOS app and the Android app in **Settings > Acknowledgements**.

| File | What it covers |
| --- | --- |
| `mac/DenreiMac/Resources/ThirdPartyNotices.txt` | The Mac app's Swift package, Sparkle, and the `denrei` binary it bundles, for `aarch64-apple-darwin` and `x86_64-apple-darwin` |
| `ios/Denrei/Resources/ThirdPartyNotices.txt` | denrei-ios, the Rust library that the iOS app and its extensions link, for `aarch64-apple-ios` |
| `android/app/src/main/assets/ThirdPartyNotices.txt` | The Android app's libraries, and denrei-device, for `aarch64-linux-android` and `x86_64-linux-android` |

`scripts/third-party-notices.py` writes them from `daemon/Cargo.lock`. Each file has, in this order:

1. Denrei's own license (MIT or Apache-2.0);
2. the Swift packages from outside the repository (below), and in the Android app's file the libraries of `android/app/gradle.lockfile`, by publisher, with the licenses the script lists for them. It fails for a publisher it doesn't list;
3. every crate that `cargo tree -e normal` gives for the package on those targets (dependencies of tests and build scripts are left out; procedural macros are kept), with:
   - its version;
   - its declared license;
   - its license files (`LICENSE*`, `COPYING*`, `COPYRIGHT*`, `NOTICE*`, `UNLICENSE*`, also in subfolders), with the copyright lines at the head of each file or in an Apache License's appendix.

The text of each license file is given once, numbered, for all the crates whose file has the same text; a file with a section for each source keeps its copyright lines in its text.

The Rust standard library, which is part of every Rust program, has an entry of its own:

- its in-tree licenses and copyrights from the Rust toolchain's `share/doc/rust/COPYRIGHT-library.html`, with the license texts in `share/doc/rust/licenses`;
- the crates from outside the Rust project it is built from (addr2line, gimli, hashbrown, libc, memchr, object and others: `STD_CRATES` in the script, with their licenses; Denrei uses them under Apache-2.0, and memchr under the Unlicense);
- the parts of LLVM's compiler-rt in `compiler_builtins` (Apache-2.0 WITH LLVM-exception).

The script fails if the standard library of the toolchain has a crate it doesn't list. So the notices depend on the toolchain too: `mise.toml` pins it.

The copies of str0m crates in `daemon/vendor/` are marked as changed for Denrei. `cargo` runs with `--locked --offline`, and again with network access, saying so, when the registry lacks a crate's sources.

A crate whose package has no license file (a `NOTICE` or `COPYRIGHT` file alone isn't one, nor an empty file) fails the script, unless the script's `ALLOWLIST` names it, by name and version, with the license it declares, the one of them whose standard text (`scripts/licenses/<SPDX id>.txt`) stands in for the file, and the copyright line with its source. An entry fails the script once the crate's version or declared license changes or the package gains a license file, so each one is looked at again.

After a change to the Rust dependencies, run `scripts/third-party-notices.py` and commit the two files.

- **`--check`.** `scripts/third-party-notices.py --check` changes nothing and fails when a file is out of date (`--app mac` or `--app ios` checks one app's file, which needs only that app's Rust targets).
- **Release scripts.** `ios/scripts/archive.sh` and `mac/scripts/release.sh` (also with `--local-check`) run `scripts/third-party-notices.py --check` for their app first, and check that the app they build carries the checkout's file.
- **Inputs.** The iOS script also checks that the Rust library it links was built from the checkout's `Cargo.lock` and manifests (above). A Mac release builds its daemon itself, and `--local-check` uses `mac/build/daemon/denrei` only if `mac/scripts/build-universal-daemon.sh` built it from them (it writes their digest to `mac/build/daemon/denrei.inputs.sha256`).
- **Lockfile.** The build scripts run Cargo with `--locked`, so a build never changes `Cargo.lock` after the check.
- `ios/scripts/archive.sh --verify` also runs `--check` first.

The Swift packages from outside the repository are listed in the script (`SWIFT_PACKAGES`), each with the exact version the app pins and the package's license file at that version, kept in `scripts/licenses/swift/<name>-<version>/`. The Mac app ships one, Sparkle (MIT, with the licenses of the code it includes in the same file); the iOS app ships none: its packages, like DenreiControl, are in this repository.

- **Checks.** The script fails if a `project.yml` under `ios/` or `mac/` names a package from elsewhere that the list doesn't have for that app, or pins it other than with `exactVersion` to the listed version; if the list has a package no project names; or if a `Package.swift` there depends on any package. It reads each `project.yml` as written, and fails one that includes other specs. So `--check` fails until a new package, or a new version, has its notices.
- **Release.** `mac/scripts/release.sh` checks that the Sparkle package it built with has the same license file, and that the app's Sparkle is the pinned version.
- **A new version.** Change `exactVersion` in `mac/project.yml` and the version in `SWIFT_PACKAGES`, copy the package's license file into `scripts/licenses/swift/`, and run the script.
