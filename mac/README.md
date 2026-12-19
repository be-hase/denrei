# denrei for Mac

The macOS menu bar app of denrei ([ADR-0010](../docs/adr/0010-mac-app-runs-the-daemon.md)). It is thin: the Rust daemon holds the protocol and the state, and the app

- bundles the `denrei` binary in `Contents/Helpers/denrei` and runs `denrei daemon` as its child;
- offers on its first start to open at login (`SMAppService`), which its menu can change later;
- registers for remote notifications, and hands its APNs token and every push it receives to the daemon, one at a time and in order: after each start of the daemon the token goes first, and pushes that arrive while the daemon is down wait for it (up to 64, for at most 10 minutes; what is dropped is logged);
- shows the daemon's status, pairing (a QR code and six words) and the paired devices;
- installs the `denrei` command-line tool as a link to the bundled binary. Only an existing link is replaced: a file or folder of the same name is left alone and the install is refused;
- in an official build, updates itself with Sparkle ([Updates](#updates));
- shows the licenses of denrei, of Sparkle and of the crates the bundled binary is built from (Acknowledgements…).

Install it with `brew install --cask be-hase/tap/denrei`, or from the zip on [GitHub Releases](https://github.com/be-hase/denrei/releases) ([09-setup-and-operations](../docs/spec/09-setup-and-operations.md#1-install-the-mac-app)).

It talks to the daemon over the local control socket, like the CLI ([01-architecture](../docs/spec/01-architecture.md#local-control-socket)), and holds no protocol logic.

## Questions without a modal run loop

The app's questions and messages (opening at login on the first start, installing the command-line tool, choosing where to install it, errors) are ordinary windows whose buttons answer, not `NSAlert.runModal()` ([DenreiMac/Sources/Model/Alerts.swift](DenreiMac/Sources/Model/Alerts.swift)).

- **Why.** A modal run loop runs the main run loop in its modal mode until the user answers, and AppKit delivers remote notifications only in the default mode. An open question would hold back the APNs token on the first start, and an internet attempt's offer until after its deadline.
- **How.** Code that shows a question awaits `Alerts.present(_:)`, which returns the button chosen as `runModal()` would. `Alerts.show` shows a message and returns at once.

## Updates

Official builds update themselves with [Sparkle](https://sparkle-project.org) 2 ([ADR-0013](../docs/adr/0013-mac-distribution.md), [DenreiMac/Sources/Model/Updater.swift](DenreiMac/Sources/Model/Updater.swift)).

- **Which builds.** Only a build with `DENREI_SPARKLE_FEED_URL` and `DENREI_SPARKLE_PUBLIC_KEY` (in `Config/Local.xcconfig`, empty by default) has `SUFeedURL` and `SUPublicEDKey` in its `Info.plist`, starts an updater, and shows **Check for Updates…** and **Check for Updates Automatically** in its menu. Other builds have neither.
- **Checks.** Once a day by default, without asking first, and with no system profile. An update a scheduled check finds while the user is busy waits as **Update to denrei for Mac <version>…** in the menu, instead of opening a window over other work.
- **Installing.** Sparkle quits the app to install, which stops the daemon as **Quit** does; the new app starts its own ([09-setup-and-operations](../docs/spec/09-setup-and-operations.md#updating-denrei-for-mac) says what happens to running sessions).
- **Integrity.** An update must be signed with the project's EdDSA key, or come from the same Developer ID team, which is how a new key reaches the apps ([06-security](../docs/spec/06-security.md#updates-of-denrei-for-mac)).
- **No XPC services.** Sparkle's XPC services are for sandboxed apps; the app isn't sandboxed, so a build phase removes them and signs Sparkle's helpers and Sparkle with the app's identity and the hardened runtime (`scripts/prepare-sparkle.sh`).
- **The package** is pinned to one version (`exactVersion` in `project.yml`); `scripts/third-party-notices.py --check` fails until a new version has its notices.

Trying an update locally needs neither the project's key nor the website: build two versions with a throwaway key and a local `http://127.0.0.1` appcast, and sign the zip with `sign_update -f` (`build/spm/artifacts/sparkle/Sparkle/bin`, once `scripts/release.sh --local-check` or an `xcodebuild` with `-clonedSourcePackagesDirPath build/spm` has resolved the package). Use another bundle ID than the real app's, and an ad hoc build, so that its preferences and keychain items are its own.

## Layout

| Path | Contents |
| --- | --- |
| `project.yml` | The XcodeGen spec of `DenreiMac.xcodeproj` (generated, not committed) |
| `Config/` | `Debug.xcconfig`, `Release.xcconfig`, `Base.xcconfig`; your own values go in `Local.xcconfig` |
| `DenreiMac/Sources/` | The app: SwiftUI `MenuBarExtra` and windows (`App/`, `Views/`), an AppKit delegate for remote notifications, the daemon's supervisor and the questions (`Model/`), and the made-up data for screenshots (`Demo/`, left out of Release builds) |
| `DenreiMac/Resources/` | The app's string catalogs, English and Japanese, its icon, and `ThirdPartyNotices.txt`, the licenses its Acknowledgements… window shows (written by `scripts/third-party-notices.py`, [09-setup-and-operations](../docs/spec/09-setup-and-operations.md#third-party-notices)) |
| `design/` | The icon's source: `AppIcon.svg`, drawn at each size into `DenreiMac/Resources/Assets.xcassets/AppIcon.appiconset` |
| `DenreiControl/` | A Swift package with the control socket client, its errors' catalog, and its tests |
| `scripts/bundle-daemon.sh` | The build phase that copies `denrei` into the app, checks its architectures and signs it |
| `scripts/build-universal-daemon.sh` | Builds the universal `denrei` that Release builds bundle |
| `scripts/release.sh` | Builds, signs with Developer ID, notarizes and staples a release, checks one built before (`--verify`), or checks one locally without an account ([09-setup-and-operations](../docs/spec/09-setup-and-operations.md#releasing)) |
| `scripts/prepare-sparkle.sh` | The build phase that removes Sparkle's XPC services and signs Sparkle's helpers and Sparkle |
| `scripts/publish.sh` | Publishes a release: the GitHub release, its item in `site/appcast.xml`, and the Homebrew cask; `--dry-run` publishes nothing ([09-setup-and-operations](../docs/spec/09-setup-and-operations.md#publishing-the-mac-app)) |
| `scripts/appcast.py` | Reads and writes the appcast for `publish.sh` and `release.sh`: the newest build, and a new item |
| `scripts/check-ed-signature.swift` | Checks an EdDSA signature of a file against a public key |
| `homebrew/denrei.rb.template` | The Homebrew cask, which `publish.sh` fills in for the tap `be-hase/homebrew-tap` |

## Building

Xcode 26 and XcodeGen (`mise install` at the repository root provides XcodeGen and Rust). The first block starts at the repository root and leaves the shell in `mac/`, where the commands below run unless a step says otherwise.

```sh
(cd daemon && cargo build --release)       # the binary the app bundles
cd mac
xcodegen generate
xcodebuild -project DenreiMac.xcodeproj -scheme DenreiMac -derivedDataPath build/dd build   # Debug, signed to run locally
open "build/dd/Build/Products/Debug/denrei for Mac.app"
```

The build phase copies `DENREI_DAEMON_BINARY` into the app: by default `daemon/target/release/denrei` in Debug builds, and `mac/build/daemon/denrei` in Release builds (below). To bundle another binary, such as a debug build, set it on the command line or in `Config/Local.xcconfig`:

```sh
xcodebuild -project DenreiMac.xcodeproj -scheme DenreiMac -derivedDataPath build/dd build \
  DENREI_DAEMON_BINARY="$PWD/../daemon/target/debug/denrei"
```

Without the binary, a Debug build warns and the app says it has no bundled daemon; a Release build fails.

The binary must contain every architecture the app is built for (`ARCHS`). A Debug build from Xcode or `xcodebuild` builds only the Mac's own architecture, which `cargo build --release` matches. A Release archive is universal (arm64 and x86_64), and so must the daemon be; the build phase fails a Release build, and warns in a Debug build, when an architecture is missing. To build the universal daemon:

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin   # once
scripts/build-universal-daemon.sh                             # cargo builds both, lipo -create joins them
xcodebuild -project DenreiMac.xcodeproj -scheme DenreiMac -configuration Release \
  -destination 'generic/platform=macOS' build                 # bundles mac/build/daemon/denrei
```

The script runs `cargo build --release -p denrei --target <target>` for `aarch64-apple-darwin` and `x86_64-apple-darwin`, then `lipo -create` into `mac/build/daemon/denrei`.

The app targets macOS 26. It has no Dock icon (`LSUIElement`).

### Tests

The control socket client is tested against a fake daemon on a Unix socket:

```sh
xcodebuild -project DenreiMac.xcodeproj -scheme DenreiMac -derivedDataPath build/dd -destination 'platform=macOS' test
(cd DenreiControl && swift test)                                       # the same, without Xcode
(cd ../daemon && cargo build --features dev-client)                   # the daemon for the next line
(cd DenreiControl && DENREI_BIN="$PWD/../../daemon/target/debug/denrei" swift test)   # also against a real daemon
```

With `DENREI_BIN`, a test starts that daemon in a temporary `DENREI_HOME`, pairs `denrei dev-client` through the client, and renames and revokes the device. `denrei dev-client` exists only in a build with the `dev-client` feature, and the daemon must be one that checks no code signature (a `cargo` build is), since the test pairs from a process that isn't the app.

### Text

The app is in English and Japanese, in the words of [GLOSSARY.md](../ios/GLOSSARY.md). Log text is English only. An error has both: its `description` is for the log, its `localizedDescription` for the screen. What the daemon says is shown in the app's language when the app knows it word for word (`DaemonText`), and as it came otherwise.

After changing text, build, bring the catalogs up to date, and fill in the Japanese. The tests of DenreiKit check that every string in the catalogs has its Japanese, and `--check` that the catalogs have every string of the build.

```sh
xcodebuild -project DenreiMac.xcodeproj -scheme DenreiMac -derivedDataPath build/dd build
../ios/scripts/sync-strings.sh --mac "$PWD/build/dd"          # --check --mac only compares
(cd ../ios/DenreiKit && swift test --filter LocalizationTests)
```

A Debug build can draw its menu's items (as a list), windows and questions with made-up data into PNG files. It shows nothing on the desktop, starts no daemon and exits when done. Release builds leave this out.

```sh
DENREI_DEMO_SCREENS="$PWD/build/screens" "build/dd/Build/Products/Debug/denrei for Mac.app/Contents/MacOS/denrei for Mac" \
  -AppleLanguages "(ja)" -AppleLocale ja_JP
```

## Running unsigned, for development

The Debug configuration has no push entitlement, so it runs without an Apple Developer team, signed to run locally (`CODE_SIGN_IDENTITY = -`) or not signed at all (`CODE_SIGNING_ALLOWED=NO`). Only push is missing: registration fails, the app tells the daemon it has no token, and only the local path works.

- **No team identifier.** Such a build's daemon works as a `cargo` build does: it keeps the host keys as files in the data directory, and checks no code signature on the control socket, so `denrei pair` and any other process of the user can pair.
- **Signed by a team** (below). The build keeps the keys in the login keychain and takes pairing and its own requests only from the app ([06-security](../docs/spec/06-security.md#control-socket)).
- **Debugger.** A Debug build that Xcode signs carries `get-task-allow`, so a debugger running as the same user can attach to the app; Release builds don't.

The app resolves the daemon's paths like the daemon does: `DENREI_HOME` moves everything and `DENREI_CONTROL_SOCK` moves the socket. Both reach the daemon it starts, so a build can be tried without touching the real setup (a socket path must be shorter than 104 bytes):

```sh
DENREI_HOME="$(mktemp -d)" "build/dd/Build/Products/Debug/denrei for Mac.app/Contents/MacOS/denrei for Mac" \
  -DenreiAskedAboutLoginItem YES
```

`-DenreiAskedAboutLoginItem YES` skips the first start's question about opening at login. The app quits on SIGTERM, SIGINT (Ctrl-C) or SIGHUP as from its menu, stopping the daemon.

- **A daemon started elsewhere.** If a daemon already answers on the socket, for example `denrei daemon` in a terminal, the app uses it and its menu says "Using a daemon started elsewhere". When that daemon goes away, the app starts its own.
- **A daemon the app left running** (the app was killed) is stopped and replaced at the next start, even if it no longer answers. The app knows it by the PID and start time it recorded, and checks both again before every signal, so a daemon started through the installed `denrei`, or a process that got the same PID, is never signalled.

## Signing for push

APNs delivers only to an app signed with the push entitlement (`com.apple.developer.aps-environment`) and a provisioning profile that grants it. The app never asks to show notifications: it receives pushes only to hand them to the daemon.

### A Debug build that receives pushes

1. Create an App ID for the Mac app with Push Notifications ([09-setup-and-operations](../docs/spec/09-setup-and-operations.md#apple-developer-setup-once)), and deploy a sandbox gateway ([gateway/README.md](../gateway/README.md#deploy)).
2. Copy `Config/Local.xcconfig.example` to `Config/Local.xcconfig` (git ignores it) and set:

   | Setting | Value |
   | --- | --- |
   | `DENREI_MAC_BUNDLE_ID` | The App ID's bundle ID, such as `com.example.denrei.mac` (the official one is `io.github.be-hase.denrei.mac`). It must be the gateway's `topicMac` |
   | `DEVELOPMENT_TEAM` | Your team ID, such as `ABCDE12345` |
   | `CODE_SIGN_IDENTITY` | `Apple Development` |
   | `DENREI_GATEWAY_URL_SANDBOX` | The sandbox gateway's URL (write `https:/$()/…`: `//` would start a comment) |
   | `DENREI_DEBUG_ENTITLEMENTS` | `DenreiMac/DenreiMac.entitlements`, which gives Debug builds the push entitlement (empty by default, so a build without a team runs as it is) |

3. From the repository root, build the daemon and then the app with automatic signing, letting Xcode make the provisioning profile:

   ```sh
   (cd daemon && cargo build --release)       # the binary the app bundles
   cd mac
   xcodegen generate
   xcodebuild -project DenreiMac.xcodeproj -scheme DenreiMac -derivedDataPath build/dd \
     -allowProvisioningUpdates -allowProvisioningDeviceRegistration build
   open "build/dd/Build/Products/Debug/denrei for Mac.app"
   ```

   `-allowProvisioningDeviceRegistration` registers this Mac with the team the first time; later builds need only `-allowProvisioningUpdates`.

Once the daemon has bound the APNs token at the gateway, the menu shows "Push: ready", with the date the binding expires. Debug builds use the APNs sandbox and `DENREI_GATEWAY_URL_SANDBOX`. The environment and the gateway reach the app as the Info.plist keys `DenreiPushEnvironment` and `DenreiGatewayURL`, and the daemon in `push_token`.

### Release builds

Release builds use APNs production and `DENREI_GATEWAY_URL_PRODUCTION`, and always carry the push entitlement (production).

- **Signing.** They are signed with Developer ID and a Developer ID provisioning profile that includes push: create the profile for the Mac app's App ID, and name it in `Local.xcconfig` (`PROVISIONING_PROFILE_SPECIFIER[config=Release]`; the example shows the settings).
- **Without that setup** a Release build fails at signing; build it with `CODE_SIGNING_ALLOWED=NO` to check that it compiles.
- **Notarization.** A release for others is then notarized (`xcrun notarytool submit`, then `xcrun stapler staple`); `scripts/release.sh` does all of it ([09-setup-and-operations](../docs/spec/09-setup-and-operations.md#releasing)).
- **The bundled `denrei`.** The build phase signs it with the app's identity and the hardened runtime, before the app is signed.

## Files

| Path | What |
| --- | --- |
| `~/Library/Application Support/denrei/control.sock` | The daemon's control socket |
| `~/Library/Logs/denrei/daemon.stderr.log` | The daemon's standard output and error, kept by the app (start-up failures, crashes). Over 5 MB it becomes `daemon.stderr.log.1` at the next start of the daemon. **Open Logs** opens this folder |
| `~/.local/bin/denrei` | The command-line tool, once installed: a link into the app |
| `~/Library/Preferences/<bundle ID>.plist` | The app's preferences: whether it asked about opening at login, and Sparkle's (automatic checks, the last check) |
| `~/Library/Caches/<bundle ID>/`, `~/Library/HTTPStorages/<bundle ID>/` | Sparkle's downloads while it installs an update, and the URL cache of its checks |
| The login keychain, items `denrei host_sign` and `denrei host_box` | The host keys of a build signed by a team. Unsigned and ad hoc builds keep them as `host_sign.pem` and `host_box.pem` in `~/Library/Application Support/denrei/` ([06-security](../docs/spec/06-security.md#host-key-storage)) |

With `DENREI_HOME` set, the socket is `$DENREI_HOME/control.sock` and the logs are in `$DENREI_HOME/logs/`.
