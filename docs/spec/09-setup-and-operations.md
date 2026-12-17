# 09. Setup and operations

Related ADRs: [0003](../adr/0003-rust-host.md), [0009](../adr/0009-direct-connections-only.md), [0010](../adr/0010-mac-app-runs-the-daemon.md), [0011](../adr/0011-official-builds-and-push-gateway.md)

## What you need

| Item | Notes |
| --- | --- |
| A Mac | macOS 26 or later, with Claude Code and/or Codex installed and signed in |
| An iPhone or iPad | iOS / iPadOS 26 or later |

> This describes denrei as designed. There are no official builds yet: until the first release, build the apps and the daemon [yourself](#building-it-yourself), or run the daemon from the terminal (`denrei init`, `denrei daemon`).

With the official builds, nothing else is needed: no developer account and no cloud account. Building the apps yourself is described [below](#building-it-yourself).

## 1. Install the Mac app

1. Download denrei for Mac from the GitHub releases (a ZIP with the notarized app), open the ZIP, and move the app to Applications.
2. Open it. It asks to open at login, starts the daemon, and shows its state in the menu bar. On first start it creates the host keys and `~/.config/denrei/config.toml`, with every item commented out at its default (`denrei init` and `denrei daemon` create the file too when it is missing, and never replace one).
3. Choose **Install Command Line Tool** in its menu. This links `denrei` into `~/.local/bin` (or another directory on `PATH` you choose), for the plugins and the terminal.
4. Allow what macOS asks for: access to the local network (to announce itself with Bonjour and accept devices), and incoming connections if the firewall is on. The local path needs both.

## 2. Install the plugins

```sh
claude plugin marketplace add be-hase/denrei
claude plugin install denrei@denrei

codex plugin marketplace add be-hase/denrei
codex plugin add denrei@denrei                    # then trust the hooks: at the next TUI start, or with /hooks
```

The plugins look for `denrei` inside the Mac app and in the usual install directories first, then on `PATH` (absolute entries only).

## 3. Install the iOS app and pair

1. Install denrei from the App Store (or TestFlight) on the iPhone or iPad. Allow notifications and local network access when it asks.
2. On the Mac, choose **Pair a Device…** in the menu (or run `denrei pair` in a terminal). It shows a QR code.
3. In the app, choose **Pair a Mac** and scan the QR code. Pairing works on the same network, and also over the internet when the networks allow it ([06-security](06-security.md#pairing)).
4. Compare the six words shown on the Mac and on the phone, then confirm on the Mac.

The Mac app's **Devices** window (or `denrei devices`) lists the paired devices, and renames or revokes them. A revoked device is disconnected at once and can't connect again.

## Connecting

- **Same network.** When the Mac is on the iPhone's Personal Hotspot, or both are on the same Wi-Fi, the app usually connects directly within a second. This works on networks that don't isolate their clients, and needs no internet access.
- **Over the internet.** Otherwise the app asks the Mac to connect through a push, and the two sides connect with WebRTC. This usually takes a few seconds; it depends on push delivery, so it is best effort. It doesn't work when both networks block direct connections (some office and public networks, some mobile carriers). The app then says so; join the Mac to the iPhone's Personal Hotspot instead.
- The Mac must be awake, with the Mac app running.

## Daily use

At the PC:

```
> /denrei:on       (Claude Code)
> $denrei:on       (Codex)
```

The session appears on the phone. When you are back, type in the terminal as usual. To disconnect, press Esc to leave the wait first, then `/denrei:off` or `$denrei:off`.

The menu bar shows whether the daemon runs, whether the local path is up, the number of paired devices, the push state, and the sessions that are rc on.

CLI:

| Command | Purpose |
| --- | --- |
| `denrei status [--all]` | Connected sessions (and disconnected ones with `--all`), the push state and the internet path's state |
| `denrei off` | Disconnect all sessions |
| `denrei pair` | Pair a new device, in the terminal |
| `denrei devices [list\|revoke <name>\|rename]` | Manage paired devices |
| `denrei doctor` | Check the installation (below) |
| `denrei config check` | Validate the config |
| `denrei logs [-f]` | Show daemon logs |

## Configuration

`~/.config/denrei/config.toml` (override with `DENREI_CONFIG`). Every item has a default.

```toml
[transport]
local = true                    # the local path (Bonjour and TCP)
listen_port = 0                 # 0: a port the system chooses
stun = ["stun:stun.cloudflare.com:3478"]   # an empty list leaves only host candidates
port_mapping = true             # ask the router for a mapping (PCP, then NAT-PMP) on the internet path

[push]
alerts_per_hour = 60
# gateway = "https://..."       # set by the Mac app; only self-built apps change it (any URL, http to this Mac included)

[attach]
approval_wait = "10m"           # PC-started turns: how long devices can answer an approval (max 7d)
stop_wait = "7d"                # how long Stop waits for a device instruction; also the approval wait in device-started turns (max 7d)
off_session_close_after = "7d"
closed_session_retention = "7d"
allow_unsafe_modes = false

[limits]
queue_limit = 5
stale_threshold = "10m"
max_launched = 5                # 1 to 50

[launch]
# claude = "/path/to/claude"    # the agent commands launches run; by default the first found in
# codex = "/path/to/codex"      # ~/.local/bin, /opt/homebrew/bin, /usr/local/bin, then PATH
# dev_local_clients = false     # development only: lets local clients (not paired devices) launch

[events]
retain_per_session = 5000
retain_days = 30

[redact]
extra_patterns = []

[log]
level = "info"
```

Builds with the `e2e-unsignaled-classes` Cargo feature, for end-to-end tests on one machine, also take `e2e_allow_unsignaled_classes = true` in `[transport]`: the internet path then uses loopback and private candidates. Other builds refuse the key as unknown, and `scripts/check-release-build.sh` checks that a release build has no such switch.

## `denrei doctor`

Checks the following and prints OK, WARN or FAIL with a fix for each. It never changes anything. The Mac app shows the same checks.

| Check | FAIL / WARN when |
| --- | --- |
| Binary | `denrei` isn't on `PATH`, or isn't where the plugins look for it |
| Keys | missing, or permissions aren't `0600` / `0700` |
| Config | missing or invalid |
| Daemon | the control socket doesn't answer within 5 s |
| Mac app | not running, or without an APNs token: only the local path works (WARN) |
| Local path | the listener or the Bonjour registration failed |
| Internet path | off, because the Mac app has no push binding (WARN: only the local path works), or its last attempt failed or was rejected (WARN), with the reason |
| Gateway | `/v1/healthz` fails (WARN: only the local path works) |
| Devices | none paired (WARN) |
| Claude plugin | not installed, or older than this binary (WARN) |
| Codex plugin | not installed, or hooks not trusted (WARN) |
| Waits | `stop_wait` shorter than 3 days (WARN) |
| Unsafe modes | `allow_unsafe_modes = true` (WARN) |
| Other bridges | another hook bridge's plugin is installed (WARN) |

## Logs

| File | Contents |
| --- | --- |
| `~/Library/Logs/denrei/daemon.jsonl` | Operational log (no content), one JSON object per line: `ts`, `level`, `target`, `msg` and `fields`. Written by the daemon alongside its readable output on standard error. At 10 MiB it moves to `daemon.jsonl.1`, replacing the one there |
| `~/Library/Logs/denrei/audit.jsonl` | Audit log ([06-security](06-security.md#audit-log)) |
| `~/Library/Logs/denrei/daemon.stderr.log` | The daemon's standard output and error, kept by the Mac app: start-up failures and crashes. **Open Logs** in its menu opens this folder |

## Failure behavior

| Event | Behavior | Recovery |
| --- | --- | --- |
| Mac asleep or offline | Devices show the host as unreachable. Commands wait in the device outbox | Automatic on wake. Stale commands are refused and reported |
| Mac app not running | The daemon isn't running either: no connections and no notifications. Hooks return immediately | Open the Mac app |
| Daemon crash | The agents keep running. Hooks return immediately | The Mac app restarts the daemon. Sessions re-sync on their next hook. Waiting `Stop` hooks are gone, so a session needs one input at the PC before the phone can talk to it again |
| No direct connection from this network | The app says so | Personal Hotspot, or the same Wi-Fi |
| Gateway or APNs down | No internet connections and no notifications. Local connections work | Automatic when it is back |
| APNs reports a token as invalid | The sender drops that push address. The owner of the token gets a new binding and sends new addresses over a channel, or as a push with the other side's address | Automatic while one side can still reach the other. If both addresses are stale, connect once over the local path (Personal Hotspot), or pair again |
| Lost phone | — | Revoke it in the Mac app, or `denrei devices revoke <name>` |
| Moving to a new Mac | — | Install the Mac app on the new Mac and pair again. The old host can be removed from the app |

## Backups

- The daemon leaves its state directory (`~/Library/Application Support/denrei`: the database and the host keys) out of Time Machine backups at every start, as `tmutil addexclusion` does. The configuration file and the logs are backed up as usual.
- Restoring the Mac from a backup, or moving to a new Mac, means pairing the devices again: the restored Mac is a new host to them. Copying a state directory back in (from another backup tool, or another Mac) is unsupported. Devices only ever move forward with the host's discovery key epochs and address generations ([05-protocol](05-protocol.md#hello)), so an older copy would leave them unable to find the host or take its pushes. The daemon doesn't try to detect such a copy: anything it could check would be copied along with it.

## Upgrades

- The Mac app contains the daemon and the CLI, so they always match. Updating the app restarts the daemon. Update the plugins together with it; running sessions keep the old hooks until they are restarted.
- The protocol is versioned ([05-protocol](05-protocol.md)). The app works with daemons of the same major version. Devices paired before the direct paths (M4 to M6) lack the discovery key and push addresses, and pair again.
- Until the first release, the protocol may change without a version change or negotiation: update the Mac app and the iOS app together.
- Event log schema migrations run on daemon start.

## Building it yourself

Everything can be built from this repository. A self-built iOS app is a different app from the official one, with its own bundle ID and APNs key, so it also needs its own push gateway.

| Item | Notes |
| --- | --- |
| An Apple Developer Program membership | For push notifications, App Groups, extensions and Live Activities, and for signing the Mac app with Developer ID and a provisioning profile that includes push. Free accounts can't receive pushes, and their builds expire after 7 days |
| Xcode 26, Rust, Node.js | Versions are in `mise.toml`; `mise install` provides them and XcodeGen |
| A Cloudflare account | For your gateway. The free plan is enough for one person |

### Apple Developer setup (once)

1. Create App IDs for the iOS app (for example `com.example.denrei`) with Push Notifications, App Groups (`group.com.example.denrei`, `group.com.example.denrei.widget` and `group.com.example.denrei.share`) and Keychain Sharing, and for its extensions: `.NotificationService` and `.NotificationContent` (the first App Group and Keychain Sharing), `.Widgets` (the `.widget` group only) and `.Share` (the `.share` group only). Create an App ID for the Mac app (for example `com.example.denrei.mac`) with Push Notifications.
2. Create an APNs authentication key (`.p8`). Note its Key ID and your Team ID.
3. Put your bundle ID prefix, team, App Group and gateway URL in `ios/Config/Local.xcconfig` and `mac/Config/Local.xcconfig`. The files are in `.gitignore`; copy them from the `.example` files.

### Deploy your gateway

```sh
cd gateway
npm ci
npx cf auth login --mode sandbox   # every cf command here needs a mode
# TOPIC_IOS and TOPIC_MAC are in cloudflare.config.ts: put your bundle IDs there.
# Deploy one gateway per APNs environment: --mode sandbox for development builds, --mode production for release builds.
npm run secrets -- sandbox --p8 ~/secure/AuthKey_XXXXXXXXXX.p8 --key-id XXXXXXXXXX --team-id XXXXXXXXXX --new-gateway-key
#   writes secrets.sandbox.json (ignored by git, mode 0600), with a new GATEWAY_KEY: an Ed25519 private key for bindings
npx cf deploy --mode sandbox --secrets-file secrets.sandbox.json
curl https://<your-gateway>/v1/healthz        # ok
```

Always pass `--mode` to `cf build` and `cf deploy`. Without it they use the mode `production`, and the configuration refuses any mode other than `sandbox`, `production`, `test` and `development`.

**The `GATEWAY_KEY` is long-lived.** It signs every binding the gateway issues, so changing it makes all of them invalid, and every app has to bind again. Pass `--new-gateway-key` only for a new gateway. To change the APNs values later, run `npm run secrets` again without it: the script keeps the file's key, and without a file it stops instead of making a new key. Keep `secrets.<mode>.json` and back it up: Cloudflare doesn't show a secret's value again, so the file is the only copy of the key.

[gateway/README.md](../../gateway/README.md) describes the configuration and the rate limits. APNs needs HTTP/2, which `cf dev` can't provide locally: check real delivery against a deployed sandbox gateway.

### Build the host side

```sh
mac/scripts/build-universal-daemon.sh   # denrei for arm64 and x86_64, in mac/build/daemon/denrei
cd mac && xcodegen && xcodebuild -scheme DenreiMac -configuration Release   # bundles it
```

[mac/README.md](../../mac/README.md) describes Debug builds, which run without a team or the push entitlement, and signing for push.

`denrei daemon` also runs on its own, without the Mac app, for development. It then offers the local path only. When one is already running, the Mac app uses it instead of starting its own, and its menu says so.

### Build the iOS app

```sh
scripts/build-rtc-xcframework.sh           # denrei-rtc for the app, in ios/build/DenreiRtc.xcframework
cp ios/Config/Local.xcconfig.example ios/Config/Local.xcconfig   # your bundle ID, team and gateway
cd ios
xcodegen
open Denrei.xcodeproj                       # run on your device
```

DenreiKit links the internet path's library, `denrei-rtc`, as the binary target `DenreiRtc`, an xcframework with a slice for iOS devices, one for the simulator and one for macOS (arm64), which `swift test` and `denrei-swift-dev` use. Build it before `swift build`, `swift test`, `xcodegen` or `xcodebuild`, and again after `denrei-rtc` changes; it needs the Rust targets `aarch64-apple-ios`, `aarch64-apple-ios-sim` and `aarch64-apple-darwin` (`rustup target add`). The library is built for size with full LTO, and adds about 1.8 MB to the app's executable as installed (stripped, as an archive build does; a plain `xcodebuild build` keeps the symbols, which about doubles the difference). `DENREI_RTC_XCFRAMEWORK` points DenreiKit at another xcframework, relative to `ios/DenreiKit` (the end-to-end test build below uses it).

Without a device, the app runs in the simulator (no Secure Enclave there: it uses a software key in the Keychain). The simulator shares the Mac's network, so it finds a daemon on the same Mac over the local path. A debug build takes a pairing link from the launch environment, because the simulator can't scan a QR code:

```sh
xcodebuild -project Denrei.xcodeproj -scheme Denrei -destination 'generic/platform=iOS Simulator' \
  -derivedDataPath build/dd build ARCHS=arm64 CODE_SIGN_IDENTITY=-
xcrun simctl install booted build/dd/Build/Products/Debug-iphonesimulator/Denrei.app
SIMCTL_CHILD_DENREI_PAIR_LINK='<link from denrei pair>' xcrun simctl launch booted com.example.denrei
```

### Trying it without the app

The development client pairs and connects like a device over the local path:

```sh
denrei daemon                                  # terminal 1
denrei pair                                    # terminal 2: prints a link below the QR code
denrei dev-client --pair '<link>' --name test  # terminal 3: compare the words, press y at denrei pair
denrei dev-client --local                      # the session list and commands, over the local path
```

`scripts/local-e2e.py` runs the same steps in a temporary directory, and also checks that revoking the device ends its live connection. With `--swift <path>`, the script plays the device with `denrei-swift-dev`, a terminal client built on the app's Swift package, so the client code of the iOS app is checked against the daemon as well.

`scripts/push-e2e.py` checks sealed pushes through the gateway without a phone or the Mac app:

```sh
python3 scripts/push-e2e.py daemon/target/debug/denrei ios/DenreiKit/.build/debug/denrei-swift-dev
```

It runs the daemon with `[push] gateway` set to a fake on this machine, which plays the gateway and APNs and checks the signatures a real gateway checks. The script plays the Mac app (it hands the daemon an APNs token and delivers its pushes over the control socket), and `denrei-swift-dev` plays the device with a token of its own. Both tokens are bound through challenge pushes; the device pairs, then, with no channel open, sends `push.addresses` as a sealed push, which the daemon opens and acknowledges with a sealed push back. It also checks that a tampered push, a replayed one and one from a revoked device are ignored, and that the device still paired gets the discovery key that replaced the revoked device's, with a higher epoch, as a `host.address` push (about a minute after the revocation).

`scripts/liveactivity-e2e.py` checks Live Activity pushes the same way, with `denrei dev-client --device` as the device:

```sh
python3 scripts/liveactivity-e2e.py daemon/target/debug/denrei
```

The fake issues bindings for made-up Live Activity tokens to the device's key, and the dev client signs their addresses (`/la`, `/address`) as the app does for the tokens iOS gives it. The fake checks each `liveactivity` request as the gateway does and turns it into the APNs request the gateway would make, which the script compares in full: a new token gets the session's state at once, a change of state goes at once (into "needs you" at priority 10) while a new tool waits for the coalescing, rc off ends the activity and dismisses it, a session that needs you starts an activity on a device in the background that wants it, with a reference only that device can open, an activity ended on the device stays ended, and revoking the device ends its activities. It takes about a minute. Its fake gateway can be imported by another script that plays the device differently.

`scripts/internet-e2e.py` checks the internet path on one machine, through a fake gateway: the device's `rtc.offer` goes out as a sealed push, the daemon's `rtc.answer` comes back the same way, and the data channel opens over loopback and carries the channel handshake. Loopback candidates are refused outside test builds, so the daemon and the device's library are built with the `e2e-unsignaled-classes` feature, apart from the usual outputs:

```sh
cargo build --manifest-path daemon/Cargo.toml --features e2e-unsignaled-classes --target-dir daemon/target/e2e
python3 scripts/internet-e2e.py daemon/target/e2e/debug/denrei            # the device is denrei dev-client

DENREI_RTC_FEATURES=e2e-unsignaled-classes scripts/build-rtc-xcframework.sh ios/build/e2e/DenreiRtc.xcframework
DENREI_RTC_XCFRAMEWORK=../build/e2e/DenreiRtc.xcframework \
  swift build --package-path ios/DenreiKit --scratch-path ios/DenreiKit/.build-e2e
python3 scripts/internet-e2e.py daemon/target/e2e/debug/denrei --swift ios/DenreiKit/.build-e2e/debug/denrei-swift-dev
```

`DENREI_RTC_FEATURES` needs an output of its own, so the xcframework the app links never has the feature. With `--swift`, `denrei-swift-dev` plays the device, with its own APNs token bound at the fake gateway. `--pair-over-internet` also pairs it over the internet path, with a `pair.offer`, which needs a daemon that answers pairing offers.

## Releasing

The official builds ([ADR-0011](../adr/0011-official-builds-and-push-gateway.md)) are made with two scripts, from a clean checkout with the setup of [Building it yourself](#building-it-yourself). Each one refuses to run without the values it needs, and refuses the examples in the repository (the team `ABCDE12345`, bundle IDs under `com.example`, gateways under `example` or `.invalid`).

| Step | What it needs |
| --- | --- |
| Deploy the production gateway | A Cloudflare account, and the APNs key (`.p8`) from the Apple Developer account |
| Archive and export the iOS app (`ios/scripts/archive.sh`), and upload it | The Apple Developer Program: the team, the App IDs and App Groups, distribution signing; an app record in App Store Connect |
| Sign, notarize and staple the Mac app (`mac/scripts/release.sh`) | The Apple Developer Program: a Developer ID Application certificate, a Developer ID provisioning profile with Push Notifications, and notarization credentials |
| The checks that need no account | `ios/scripts/archive.sh --verify <archive>`, `mac/scripts/release.sh --local-check`, `scripts/check-release-build.sh` |

### Before the first release (once)

1. The [Apple Developer setup](#apple-developer-setup-once), with the release values in `ios/Config/Local.xcconfig` and `mac/Config/Local.xcconfig`: your bundle IDs, your team, and `DENREI_GATEWAY_URL_PRODUCTION`.
2. An app record in App Store Connect for the iOS bundle ID.
3. For the Mac app: a Developer ID Application certificate (with its private key) in the login keychain; a Developer ID provisioning profile for the Mac app's App ID with Push Notifications, installed (double-click it); and notarization credentials in the keychain: `xcrun notarytool store-credentials <profile name>`, with an App Store Connect API key or an app-specific password.
4. The app icon: `ios/Denrei/Resources/Assets.xcassets/AppIcon.appiconset` has a 1024×1024 PNG for the light, dark and tinted appearances, named in its `Contents.json` and drawn from the SVGs in `ios/design/`. Replace all three to change it. App Store Connect refuses an app without one, and `archive.sh` stops before archiving.
5. The production gateway, deployed as in [Deploy your gateway](#deploy-your-gateway), with `production` for `sandbox`:

   ```sh
   cd gateway
   # TOPIC_IOS and TOPIC_MAC in cloudflare.config.ts: the release bundle IDs.
   npm run secrets -- production --p8 ~/secure/AuthKey_XXXXXXXXXX.p8 --key-id XXXXXXXXXX --team-id XXXXXXXXXX --new-gateway-key
   npx cf deploy --mode production --secrets-file secrets.production.json
   curl https://<your-production-gateway>/v1/healthz        # ok
   ```

   The production gateway keeps no request logs, for the App Privacy answer [below](#privacy): `cloudflare.config.ts` turns its Workers Logs, traces and Logpush off on every deploy (`logs` in `gateway/modes.ts`). After the first deploy, check in the Cloudflare dashboard that the Worker's Workers Logs are off and that no Logpush job takes its requests. The dashboard's live view shows live logs without keeping them; `npx cf observability tail` needs Workers Logs, so it works only for the sandbox gateway.

   The APNs key is a Cloudflare secret (`APNS_KEY_P8`), with its Key ID, the Team ID and the `GATEWAY_KEY`. It is in no other place: not in the repository (`secrets*.json` and `.env*` are ignored by git), not in an `.xcconfig`, and never in the apps. `secrets.production.json` (mode `0600`) is the only copy of the `GATEWAY_KEY`: back it up, and keep it off shared machines. Later deploys of the same gateway (`npm run deploy:production`) keep the secrets; pass `--secrets-file` again only when they change.

### The iOS app

```sh
scripts/build-rtc-xcframework.sh          # denrei-rtc, without test features
DEVELOPMENT_TEAM=<team ID> DENREI_EXPORT_OPTIONS=<path>/ExportOptions.plist DENREI_BUILD_NUMBER=<n> \
  ios/scripts/archive.sh                  # ios/build/release/Denrei.xcarchive and export/
```

| Variable | |
| --- | --- |
| `DEVELOPMENT_TEAM` | Required. Your team ID |
| `DENREI_EXPORT_OPTIONS` | Required. An export options plist: `method` `app-store-connect`, and optionally `teamID` (which must match). The script exports with a copy whose `destination` is `export` and whose `manageAppVersionAndBuildNumber` is `false`, so it never uploads, and the build number is the one given |
| `DENREI_BUILD_NUMBER` | The build number of the app and of every extension, which App Store Connect wants higher for each upload of a version. Without it, the project's `CURRENT_PROJECT_VERSION` |
| `DENREI_ASC_KEY_PATH`, `DENREI_ASC_KEY_ID`, `DENREI_ASC_ISSUER_ID` | An App Store Connect API key, for signing without an account signed in to Xcode |

Before archiving, the script refuses a `DENREI_RTC_XCFRAMEWORK`, even an empty one (release builds link `ios/build/DenreiRtc.xcframework`), a denrei-rtc with the end-to-end switch, a Release configuration with `DEBUG` or testability, and a missing app icon. It archives the Release configuration with automatic signing; the archive is signed for development, and the export signs it for distribution. It checks the archive, exports it to `export/`, and checks the `.ipa`:

- the app and its four extensions have the same version and build number, and each has its privacy manifest with both API categories;
- the app declares its encryption, its usage strings and its Bonjour service, and targets the production APNs environment;
- no executable or dylib has the end-to-end switch or a Debug-only hook (Debug builds read a pairing link, a session to open and the demo screens from the launch environment; Release builds don't contain that code), and there is no debug dylib;
- the notification content extension links `UserNotificationsUI`;
- in the `.ipa` only: the signatures verify, every bundle is signed by an Apple distribution identity and has no `get-task-allow`, and the app's `aps-environment` is `production`.

The `.ipa` it checked is the one to upload, with Transporter or `xcrun altool --upload-app`. `ios/scripts/archive.sh --verify <archive or .ipa>` runs the same checks: on an archive without the signature checks, on an `.ipa` with them. Release builds strip symbols when archiving and keep them in the archive's dSYMs; bitcode no longer exists.

In App Store Connect, the build goes to TestFlight, then to review. The answers below are the ones the builds are made for.

### Privacy

Each bundle (the app, the notification service and content extensions, the widgets and the share extension) has a `PrivacyInfo.xcprivacy`:

- No tracking, no tracking domains, and no collected data types.
- APIs that need a reason: file timestamps, `C617.1` (the sizes and modification dates of files in the app's container and its App Groups: caches, queues and lock files, read to age and bound them); user defaults, `CA92.1` (the app's own settings) and `1C8F.1` (the App Group suites the app shares with its own extensions). Every target links DenreiKit and denrei-rtc, so each one declares the same. In denrei-rtc, `fstat` comes from Rust's standard library: denrei-rtc reads no file's metadata, and the standard library's backtrace printer, which reads the loaded images, runs only on a panic while another panic unwinds, or with `RUST_BACKTRACE` set, which the apps never set.
- The automatic recognition language follows the keyboard last used in the app (the notification iOS posts when it changes) and doesn't read the list of active keyboards, an API that needs a reason.

The App Privacy answer, and the manifests' `NSPrivacyCollectedDataTypes` that must match it, are the publisher's to decide, from what the gateway they run keeps. The manifests declare no collected data. The facts:

- Content goes to the user's own Mac, sealed or over an end-to-end encrypted channel. Live Activity updates pass through the gateway in plaintext ([ADR-0008](../adr/0008-minimal-live-activity-content.md)) and aren't kept.
- The gateway forwards each push at once. Its own state is rate-limit counters: the times of recent binds and renewals, and markers of renewals already counted, under an HMAC of the APNs token or the client's address prefix made with a key only the gateway holds. They are kept for abuse prevention, at most about an hour, then deleted; Cloudflare can still restore a Durable Object's deleted data for up to 30 days.
- Its log lines have no tokens, keys or addresses, and with Workers Logs and Logpush off nothing keeps them.

A publisher who judges that this keeps nothing beyond serving each request answers **Data Not Collected**. One who counts the counters as collected data declares Device ID (the push token, under its HMAC), not linked to the user and not used for tracking, for App Functionality, in App Store Connect and in all five manifests. With request logs kept, the answer must be reassessed.

The usage strings: the camera (scanning the pairing QR code, and photos to send), the microphone and speech recognition (dictation, recognized on the device), Face ID (the app lock and approvals), and the local network, with `NSBonjourServices` `_denrei._tcp`. Photos are picked with the system picker, which runs outside the app and needs no permission, and the app never saves to the photo library, so it has neither photo library usage string.

### Export compliance

The app has `ITSAppUsesNonExemptEncryption` set to `YES`. Besides Apple's CryptoKit (the handshake, the channel, sealed messages: P-256 ECDH and ECDSA, HKDF-SHA256, AES-256-GCM, HPKE), it contains encryption of its own: denrei-rtc implements DTLS for the internet path's data channel, with its own ciphers. All of it uses standard algorithms, for the app's own communication.

The answers in App Store Connect:

- The app uses encryption: yes.
- The algorithms: "Standard encryption algorithms instead of, or in addition to, using or accessing the encryption within Apple's operating system". None are proprietary.
- Availability in France: distribution there needs a French encryption declaration uploaded to App Store Connect; without one, leave France out of the app's availability.

If the publisher confirms that the finished app meets the EAR's mass-market criteria and is eligible for License Exception ENC under §740.17(b)(1), it is mass-market encryption software (ECCN 5D992.c) that needs no classification request and, since 2021, no annual self-classification report. Without an `ITSEncryptionExportComplianceCode` (which Apple issues only for approved documentation), each new build asks these questions again in App Store Connect. This is the project's understanding, not legal advice: check Apple's current questions and the regulations before submitting.

### The Mac app

```sh
DEVELOPMENT_TEAM=<team ID> DENREI_DEVELOPER_ID='Developer ID Application: <name> (<team ID>)' \
DENREI_MAC_PROFILE='<profile name>' NOTARY_PROFILE=<profile name> DENREI_BUILD_NUMBER=<n> \
  mac/scripts/release.sh                  # mac/build/release/denrei-for-Mac-<version>-<build>.zip
```

| Variable | |
| --- | --- |
| `DEVELOPMENT_TEAM` | Required. Your team ID |
| `DENREI_DEVELOPER_ID` | Required. The signing identity, as `security find-identity -v -p codesigning` lists it; it must be a Developer ID Application identity of that team, in the keychain |
| `DENREI_MAC_PROFILE` | Required. The name of the Developer ID provisioning profile with Push Notifications |
| `NOTARY_PROFILE` | Required. The `notarytool` keychain profile |
| `DENREI_BUILD_NUMBER` | The build number (`CFBundleVersion`) |

The script builds the universal daemon (`mac/scripts/build-universal-daemon.sh`, which needs the Rust targets `aarch64-apple-darwin` and `x86_64-apple-darwin`) and checks that it is a release build without the end-to-end switch (`scripts/check-release-build.sh`; the build phase also fails a Release build with one). It archives the Release configuration, signed with the Developer ID identity, the profile, the hardened runtime and a secure timestamp: the daemon in `Contents/Helpers/denrei` first, then the app. It checks that the signature verifies, that both executables have the hardened runtime, a Developer ID signature of the team and a timestamp, that neither has `get-task-allow`, that the app's `aps-environment` is `production` and that the profile is embedded. Then it submits a zip of the app with `xcrun notarytool submit --keychain-profile "$NOTARY_PROFILE" --wait`, staples the ticket to the app (`xcrun stapler staple`, then `validate`), checks that Gatekeeper accepts it, and zips the stapled app with its SHA-256.

Gatekeeper's verdicts, with `spctl -a -t exec -vv "denrei for Mac.app"`:

| Build | Verdict |
| --- | --- |
| Notarized and stapled | `accepted`, `source=Notarized Developer ID` (also offline, from the stapled ticket) |
| Developer ID, not notarized | `rejected`, `source=Unnotarized Developer ID` |
| Ad hoc, or unsigned | `rejected` |

`mac/scripts/release.sh --local-check` needs no account. It builds the same Release app unsigned, with the universal daemon if `mac/build/daemon/denrei` is one and otherwise a release daemon for this Mac, signs it ad hoc with the hardened runtime and the release entitlements, and runs the checks that don't need Developer ID: the signature verifies with `codesign --verify --deep --strict`, both executables have the hardened runtime, neither has `get-task-allow`, the APNs environment is production, the app has its icon (drawn from `mac/design/AppIcon.svg`) and its Japanese and no demo code, and the daemon has no end-to-end switch. It shows what `spctl` says, which for an ad hoc signature is `rejected`.
