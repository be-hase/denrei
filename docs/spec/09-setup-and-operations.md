# 09. Setup and operations

Related ADRs: [0003](../adr/0003-rust-host.md), [0004](../adr/0004-relay-first-transport.md)

## What you need

| Item | Notes |
| --- | --- |
| A Mac | macOS 14 or later, with Claude Code and/or Codex installed and signed in |
| A Cloudflare account | Workers and Durable Objects (the free plan is enough for one person) |
| An Apple Developer Program membership | For push notifications, App Groups, extensions and Live Activities. Free accounts can't receive pushes, and their builds expire after 7 days |
| Xcode 26 | To build the app |
| An iPhone or iPad | iOS / iPadOS 26 or later |

## 1. Apple Developer setup (once)

1. Create an App ID (for example `com.example.rca`) with Push Notifications, App Groups (`group.com.example.rca`) and Keychain Sharing. Create App IDs for the extensions: `.NotificationService`, `.NotificationContent`, `.Share` and `.Widgets`.
2. Create an APNs authentication key (`.p8`). Note its Key ID and your Team ID.
3. Put your bundle ID prefix, team and App Group in `ios/Config/Local.xcconfig`. The file is in `.gitignore`; copy it from `Local.xcconfig.example`.

## 2. Deploy the relay (once)

```sh
cd relay
npm ci
npx wrangler login
npx wrangler deploy
rca init --relay https://<your-relay>      # see 3; prints the host id
echo <host id> | npx wrangler secret put RCA_HOSTS   # host ids allowed on this relay, comma-separated
npx wrangler secret put APNS_KEY_P8 < ~/secure/AuthKey_XXXXXXXXXX.p8
npx wrangler secret put APNS_KEY_ID
npx wrangler secret put APNS_TEAM_ID
npx wrangler secret put APNS_TOPIC          # the app's bundle ID
curl https://<your-relay>/v1/healthz        # ok
```

A custom domain is optional. `workers.dev` works as well.

## 3. Install the host side

```sh
# from a release (signed binary) or from source
cargo install --path daemon/crates/rca      # or: brew install … (later)
rca init --relay https://<your-relay>      # creates keys and ~/.config/rca/config.toml
rca service install                         # writes and loads the launchd agent
rca doctor
```

Plugins:

```sh
claude plugin marketplace add be-hase/rca
claude plugin install rca@rca

codex plugin marketplace add be-hase/rca
codex plugin add rca@rca                    # then trust the hooks: at the next TUI start, or with /hooks
```

## 4. Build and install the app

```sh
cp ios/Config/Local.xcconfig.example ios/Config/Local.xcconfig   # your bundle ID and team
cd ios
xcodegen                                    # mise install provides it
open RCA.xcodeproj                          # run on your device
```

Without a device, the app runs in the simulator (no Secure Enclave there: it uses a software key in the Keychain). A debug build takes a pairing link from the launch environment, because the simulator can't scan a QR code:

```sh
xcodebuild -project RCA.xcodeproj -scheme RCA -destination 'generic/platform=iOS Simulator' \
  -derivedDataPath build/dd build CODE_SIGN_IDENTITY=-
xcrun simctl install booted build/dd/Build/Products/Debug-iphonesimulator/RCA.app
SIMCTL_CHILD_RCA_PAIR_LINK='<link from rca pair>' xcrun simctl launch booted com.example.rca
```

Or archive it and upload to TestFlight for your own devices.

## 5. Pair

```sh
rca pair
```

Scan the QR code with the app. Compare the six words shown on the Mac and on the phone, then press `y`.

`rca devices` lists the paired devices; `rca devices rename <device> <name>` and `rca devices revoke <device>` change them. A revoked device is refused by the relay from its next connection and is disconnected at once.

### Trying it without the app

The development client pairs and connects like a device, which checks the relay and the host before the app exists:

```sh
cd relay && npm ci && npx wrangler dev --var RCA_HOSTS:'*'   # a local relay on 127.0.0.1:8787
rca init --relay http://127.0.0.1:8787
rca pair                                    # prints a link below the QR code
rca dev-client --pair '<link>' --name test  # in another terminal; compare the words, press y at rca pair
rca dev-client --relay                      # the session list and commands, through the relay
```

`scripts/relay-e2e.py` runs the same steps against a local relay in a temporary directory, and also checks that revoking the device ends its live connection.

With `--swift <path>`, the script plays the device with `rca-swift-dev` instead: a terminal client built on the app's Swift package, so the client code of the iOS app is checked against the daemon and the relay as well. It also sends a command and checks its result.

```sh
swift build --package-path ios/RCAKit
python3 scripts/relay-e2e.py daemon/target/debug/rca --swift ios/RCAKit/.build/debug/rca-swift-dev
```

## Daily use

At the PC:

```
> /rca:on          (Claude Code)
> $rca:on          (Codex)
```

The session appears on the phone. When you are back, type in the terminal as usual. To disconnect, press Esc to leave the wait first, then `/rca:off` or `$rca:off`.

CLI:

| Command | Purpose |
| --- | --- |
| `rca status [--all]` | Connected sessions (and disconnected ones with `--all`) |
| `rca off` | Disconnect all sessions |
| `rca pair` | Pair a new device |
| `rca devices [list\|revoke <name>\|rename]` | Manage paired devices |
| `rca doctor` | Check the installation (below) |
| `rca config check` | Validate the config |
| `rca service install\|uninstall\|restart` | Manage the launchd agent |
| `rca logs [-f]` | Show daemon logs |

## Configuration

`~/.config/rca/config.toml` (override with `RCA_CONFIG`). Every item except `relay.url` has a default.

```toml
[relay]
url = "https://rca-relay.example.workers.dev"

[attach]
approval_wait = "10m"           # PC-started turns: how long devices can answer an approval (max 7d)
stop_wait = "7d"                # how long Stop waits for a device instruction; also the approval wait in device-started turns (max 7d)
off_session_close_after = "7d"
closed_session_retention = "7d"
allow_unsafe_modes = false

[limits]
queue_limit = 5
stale_threshold = "10m"
max_launched = 5

[events]
retain_per_session = 5000
retain_days = 30

[push]
alerts_per_hour = 60

[redact]
extra_patterns = []

[log]
level = "info"
```

## `rca doctor`

Checks the following and prints OK, WARN or FAIL with a fix for each. It never changes anything.

| Check | FAIL / WARN when |
| --- | --- |
| Binary | `rca` isn't on `PATH`, or isn't where the plugins look for it |
| Keys | missing, or permissions aren't `0600` / `0700` |
| Config | missing or invalid |
| Daemon | the control socket doesn't answer within 5 s |
| Relay | `/v1/healthz` fails, or the host's WebSocket isn't connected |
| Devices | none paired (WARN) |
| Claude plugin | not installed, or older than this binary (WARN) |
| Codex plugin | not installed, or hooks not trusted (WARN) |
| Waits | `stop_wait` shorter than 3 days (WARN) |
| Unsafe modes | `allow_unsafe_modes = true` (WARN) |
| Other bridges | another hook bridge's plugin is installed (WARN) |

## Logs

| File | Contents |
| --- | --- |
| `~/Library/Logs/rca/daemon.jsonl` | Operational log (no content), one JSON object per line |
| `~/Library/Logs/rca/audit.jsonl` | Audit log ([06-security](06-security.md#audit-log)) |

## Failure behavior

| Event | Behavior | Recovery |
| --- | --- | --- |
| Mac asleep or offline | Devices show the host as offline. Commands wait in the device outbox | Automatic on wake. Stale commands are refused and reported |
| Daemon crash | The agents keep running. Hooks return immediately | launchd restarts the daemon. Sessions re-sync on their next hook. Waiting `Stop` hooks are gone, so a session needs one input at the PC before the phone can talk to it again |
| Relay down | No remote access | Automatic when it is back |
| APNs errors | `BadDeviceToken` or `Unregistered` removes the token. The device registers again on its next launch | Automatic |
| Lost phone | — | `rca devices revoke <name>` |
| Moving to a new Mac | — | `rca init` on the new Mac and pair again. The old host can be removed from the app |

## Upgrades

- The daemon and the plugins come from the same version. After an upgrade, `rca service restart`. Running sessions keep the old hooks until they are restarted.
- The protocol is versioned ([05-protocol](05-protocol.md)). The app works with daemons of the same major version.
- Event log schema migrations run on daemon start.
