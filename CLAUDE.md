# Denrei

Remote control for Claude Code and Codex from an iPhone or an Android phone: the phone talks to the Mac directly, and a small gateway relays the sealed requests that set up connections over the internet, and passes sealed notifications on to Apple's and Google's push services; it never carries the conversation. [README.md](README.md) explains the pieces and the repository map; [docs/spec/](docs/spec/00-overview.md) is the design.

`AGENTS.md`, which Codex reads, is a link to this file: change this one.

## Where things are

| Path | What | Language |
| --- | --- | --- |
| `daemon/` | Cargo workspace: `denrei` (binary: daemon, CLI), `denrei-daemon`, `denrei-proto` (wire protocol), `denrei-rtc` (internet path), `denrei-device` (the device side, for both apps), `denrei-app` (what an app makes of the Mac's messages; both apps are on it), `denrei-ios` (`denrei-device`, `denrei-rtc` and `denrei-app` as the one library the iOS app links). `vendor/` holds changed copies of str0m crates | Rust |
| `.claude-plugin/`, `.agents/plugins/` | Marketplaces with no plugin in them, for Macs that still have them configured. Keep both ([ADR-0025](docs/adr/0025-no-agent-plugins.md)) | JSON |
| `mac/` | Denrei for Mac, the menu bar app that bundles and runs the daemon; `DenreiControl/` is its control socket package, `DenreiVideo/` the program that cuts stills out of videos for the daemon | Swift |
| `ios/` | The iOS app and its extensions; `DenreiKit/` is the package they share: messages, keys, notifications, shared files, and the way into the Rust library; `AppStore/` has the App Store texts | Swift |
| `android/` | The Android app; it builds and loads `denrei-device`, with `denrei-app` in it ([README](android/README.md)) | Kotlin |
| `gateway/` | The gateway, a Cloudflare Worker: the relay and the notifications | TypeScript |
| `protocol/` | Test vectors (`vectors/denrei-1.json`, used by Rust, Swift and TypeScript), the scenarios both apps play in their tests ([README](protocol/scenarios/README.md)) and the fingerprint word list | JSON, text |
| `docs/spec/`, `docs/adr/`, `docs/model/` | Specification, decision records, formal models (Quint and ProVerif; the Kani proofs are in the crates) | Markdown, Quint, ProVerif |
| `scripts/` | End-to-end checks, the build of the iOS app's Rust library (an xcframework), the release build check, third-party notices | Python, shell |
| `site/` | The website on GitHub Pages, with the Mac app's Sparkle appcast | HTML |

Toolchains are pinned in `mise.toml` (Rust, Node, XcodeGen, Java); `mise install` provides them. Xcode 26 builds the apps. The iOS library also needs the Rust targets `aarch64-apple-ios`, `aarch64-apple-ios-sim` and `aarch64-apple-darwin` (`rustup target add`), a release of the Mac app `aarch64-apple-darwin` and `x86_64-apple-darwin`, and the Android app `aarch64-linux-android` and `x86_64-linux-android`, the Android SDK and its NDK.

## Building and checking

Run each from the repository root. Nothing checks a push: GitHub Actions only deploys the website, so run what a change touches before pushing it.

```sh
# Rust
cargo fmt --manifest-path daemon/Cargo.toml --all
cargo clippy --manifest-path daemon/Cargo.toml --workspace --all-targets
cargo test --manifest-path daemon/Cargo.toml --workspace
cargo build --manifest-path daemon/Cargo.toml --features dev-client   # for the dev client and most e2e scripts
cargo build --manifest-path daemon/Cargo.toml --release               # the binary a Debug Mac app bundles

# Gateway
(cd gateway && npm ci && npm run typecheck && npm test)

# Swift: build the Rust library first, and again after denrei-proto, denrei-device, denrei-rtc, denrei-app or denrei-ios changes
scripts/build-rtc-xcframework.sh
(cd ios/DenreiKit && swift test)
(cd mac/DenreiControl && swift test)
(cd mac/DenreiControl && DENREI_BIN="$PWD/../../daemon/target/debug/denrei" swift test)   # also against a real daemon (a dev-client build)
(cd mac && xcodegen generate && xcodebuild -project DenreiMac.xcodeproj -scheme DenreiMac -derivedDataPath build/dd -destination 'platform=macOS' test)
(cd ios && xcodegen generate && xcodebuild -project Denrei.xcodeproj -scheme Denrei -destination 'platform=iOS Simulator,name=<simulator>' -derivedDataPath build/dd test)   # DenreiTests
```

- **Android:** `(cd android && ./gradlew :app:testDebugUnitTest :app:assembleDebug)`. `scripts/android-emulator.py` runs a daemon with fake agents for the app in an emulator.
- **End-to-end checks.** `scripts/*-e2e*.py` run a daemon in a temporary directory and never touch the real setup. Each script's header says what to build; [08-setup-and-operations](docs/spec/08-setup-and-operations.md#end-to-end-checks) describes most of them. Their agents are fakes (`scripts/fake_agents.py`): no model is called.
- **Trying the host side by hand.** `denrei dev-client` stands in for the phone ([README](README.md#the-host-side-in-a-terminal)). Next to a running Denrei for Mac, give the daemon and the dev client one `DENREI_HOME` of their own.
- **Trying the Mac app as people have it.** Started from a shell with `open`, it gets the shell's `PATH` and variables, which hides what is missing when it starts from the Finder or at login. Start it with `env -i HOME="$HOME" PATH=/usr/bin:/bin open <app>`. Don't run the app's own binary to ask for its version, which starts a second copy: `Contents/Helpers/denrei --version` answers.
- **The two apps against each other.** `scripts/scenarios.py compare` plays random conversations in both and compares what they show; `record` writes what the shared scenarios expect. Run `compare` after a change to what an app makes of the Mac's messages; with `--against <checkout>` it compares the iPhone's app with an earlier one.
- **How the screens look.** `scripts/screens.py take <directory>` draws both apps' screens, and `compare <before> <after>` shows what differs. Take them before and after a change to an app: what isn't meant to look different comes out the same. The iPhone's sheets, menus and settings need `take --taps`, and some of those differ each time.
- **Formal models.** [docs/model/](docs/model/README.md) says how to run Quint, ProVerif and Kani.
- **Xcode projects** are generated by XcodeGen from `project.yml` and not committed: change `project.yml`, never the `.xcodeproj`.

## Rules that span components

- **One conversation, wherever the user is.** Being able to use it from the Mac and the phone at once is the ideal. Handing it from one to the other is for where the agent can't do that, and happens by itself, without a step the user has to know of.
- **The spec describes the code.** A change in behavior changes `docs/spec/` (and the READMEs it touches) in the same commit. A decision that closes off alternatives gets an ADR. Open questions go in `docs/open-questions.md`.
- **The spec and READMEs describe the current design** in the present tense, as if it had always been this way: no history, no "previously", no "now", no comparison with other projects or earlier versions. Git keeps the history. ADRs and `docs/open-questions.md` are the exception: they carry dates, and say what amends or supersedes what (their headers say how).
- **The protocol has two ends and a gateway.** A change to the wire format changes `denrei-proto` together with what else reads or writes it: `denrei-daemon`, `denrei dev-client`, `denrei-device` (the apps' connections and pairing), `denrei-app` (what the Mac says of sessions and launches, for both apps), the messages and notifications each app handles itself (DenreiKit, and the Kotlin code in `android/`), and the gateway when it touches relay requests, grants or notifications. `protocol/vectors/denrei-1.json` is what they test against; `DENREI_UPDATE_VECTORS=1 cargo test -p denrei-proto --test vectors` (in `daemon/`) rewrites it after a deliberate change. The apps update apart, so follow the revision rules (`rev`, `min_rev`) in [05-protocol](docs/spec/05-protocol.md#versions-and-compatibility). Changes to the session lifecycle, the record layer or the handshake are checked against the models in `docs/model/`; keep the models in step with the spec.
- **The database only goes forward.** A schema change is a new file in `daemon/crates/denrei-daemon/migrations/`, added at the end of `MIGRATIONS` in `store.rs`; one that has run on a Mac is never edited. A daemon refuses a database with migrations it doesn't know, so a Mac that ran a build with a new one can't go back to an earlier release.
- **Debug and Release builds use different gateways.** Debug builds of the apps take the development gateway of the local settings (the sandbox one), Release builds the production one; with none set, an app works on the local network only. A phone and a Mac on different ones reach each other on the local network only, and no notification arrives ([Local settings](docs/spec/08-setup-and-operations.md#local-settings)).
- **`denrei hook` does nothing, and stays.** A plugin may still be installed on any Mac, and a hook that exits with 2 or prints something blocks the agent: whatever its arguments and input, it exits 0 with no output but for Denrei's `on` command ([02-agent-adapters](docs/spec/02-agent-adapters.md#the-agent-plugins)).
- **Test switches stay out of releases.** The Cargo features `dev-client` and `e2e-unsignaled-classes` are for development only; `scripts/check-release-build.sh` refuses a binary with either. Don't make release code depend on them.
- **The privacy policy says what the apps send and keep.** A change to either changes `site/privacy/` and `site/ja/privacy/` too, and the privacy answers in [08-setup-and-operations](docs/spec/08-setup-and-operations.md#privacy).
- **The name is Denrei** in everything people read, Denrei for Mac where the Mac app is meant, and Denrei Mobile in the App Store. Lowercase `denrei` is for the command, URLs, paths and IDs.
- **Two languages.** The apps are in English (the source) and Japanese. New strings go in the `.xcstrings` catalogs with a Japanese translation that uses the words in [ios/GLOSSARY.md](ios/GLOSSARY.md); `ios/scripts/sync-strings.sh` (its header says how to run it; `--check` changes nothing) and DenreiKit's `LocalizationTests` check them. The Android app takes its texts from the iOS catalogs, and its own from `android/strings/Android.xcstrings`; its unit tests check them. The website has English and Japanese pages too (`site/`, `site/ja/`).
- **Dependencies carry notices.** After `daemon/Cargo.lock`, a Swift package or `android/app/gradle.lockfile` changes, run `scripts/third-party-notices.py` and commit the regenerated `ThirdPartyNotices.txt` files; `--check` fails until they are current. The notices depend on the Rust toolchain too, which is why `mise.toml` pins it.
- **The gateway is deployed with Cloudflare's `cf` CLI** and configured in `gateway/cloudflare.config.ts`; there is no `wrangler.toml`. Pass `--mode` to every `cf` command: without it, `cf deploy` uses `production`. The package scripts pass it.
- **No secrets in the repository.** It is public, so every push is published. Signing keys, APNs and FCM keys, `gateway/secrets.*.json`, `google-services*.json`, `android/local.properties` and `Local.xcconfig` files stay untracked.
- **Deploying and releasing need an explicit OK.** Deploying the gateway, publishing a Mac or an Android release (`mac/scripts/publish.sh`, `android/scripts/publish.sh`; `--dry-run` publishes nothing), pushing the Homebrew tap, and submitting to the App Store all reach users. So does pushing `site/` to `main`, `site/appcast.xml` included: the website deploys from it. GitHub releases are immutable. Making a key or an account with a service needs its own OK too.

## Working with the maintainer

- **Chat in Japanese**, progress notes included. Only what goes into the repository is in English.
- **What is seen is shown first.** A change to a screen, or to how something is used, is shown as before and after pictures, and one to wording as a list of old and new texts. It lands after an OK. One such change at a time.
- **Only what was agreed.** Anything more, found on the way, is a suggestion of its own.
- **Bug fixes that change nothing seen** go on without asking, also when found on the way, with a short report.
- **Ask one question at a time**, at the end of the message, naming what would be done and to what.
- **Push to `main`**, without a branch on GitHub or a pull request unless asked for. Other sessions push too: `git fetch` first, and look at what came in. They also run on the same Mac: leave worktrees, simulators, emulators and daemons you didn't start alone. What deploys or releases, `site/` included, still needs its OK first (above).
- **Codex reviews every step** before the next one: `codex exec -m gpt-6.2-sol -c model_reasoning_effort=high --sandbox read-only "…" < /dev/null`, told to read files only.
- **The iPhone app** is installed on the maintainer's iPhone whenever a build is ready and checked; say afterwards what is new. `ios/scripts/install.sh <build number>` builds the release (ad hoc, on the production gateway), checks it and installs it from this Mac ([A release build on your iPhone](docs/spec/08-setup-and-operations.md#a-release-build-on-your-iphone)).
  - **TestFlight** is for when this Mac can't reach the iPhone, and for the last try before the App Store. Never upload unasked: when the iPhone can't be reached, ask what to do.
  - **The build number** goes up with each upload. A build of an experimental branch has one with a period, such as 1.1, so that it never takes the number of `main`'s next build.
- **Swapping or restarting Denrei for Mac** ends the sessions it runs, so that needs an OK each time.
- **Builds for the maintainer's iPhone, Android phone and Mac are Release builds** of the newest code, on the production gateway; `android/scripts/install.sh` puts one on the Android phone, without the release key. A change to the gateway, to how connections are set up or notifications are sent, or to the encryption is tried on the sandbox gateway first: with Debug builds, on both at once, and both go back afterwards.
- **Both apps.** What changes on the iPhone's screens changes on Android's too. They share colors, words and what can be done; Android keeps Material's layout and controls.
- **Color marks, it doesn't write.** Yellow marks what waits for the user and warnings, blue what is under way, red what failed, grey what is over. Of the texts that say a state, only a failure's is colored, in red.
- **Say what a feature doesn't cover** before it is released, and check what goes away before something is removed.
- **A maintained library before one of our own** for a solved problem. Propose it first: its license, its last release, what it sends over the network.

## Writing

- Code, comments, docs and commit messages are in English. Plain words and short sentences; say what a thing does and why.
- Commit messages: a subject that says what changed in a sentence, without a type prefix, then a body in prose when the subject isn't enough.
- Japanese texts read as written in Japanese, not as a translation, with the words of the glossary: plain noun headings, short sentences, nothing said twice. A button is one plain word; an explanation comes only where it is needed.
