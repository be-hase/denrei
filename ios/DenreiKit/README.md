# DenreiKit

The Swift package shared by the iOS app and its extensions ([07-ios-app](../../docs/spec/07-ios-app.md#targets)): the messages the app writes and reads itself, the device's keys, notifications, and what the app shares with its extensions. Its second module, `DenreiAppCore`, is the app's way into the Rust code it shares with the Android app, which has the rest of the protocol. What the package has of the protocol is checked against the shared test vectors in `protocol/vectors/denrei-1.json`.

It builds for iOS 26 and macOS 26 (for `swift test` and `denrei-swift-dev`). `DenreiKit` uses only system frameworks (Foundation, CryptoKit, Security, and for images and colors ImageIO and UIKit where they exist). `DenreiAppCore` links `denrei-ios`, one Rust library with the device core, the internet path and what an app makes of the Mac's messages, as the binary target `DenreiRtc`: an xcframework that [scripts/build-rtc-xcframework.sh](../../scripts/build-rtc-xcframework.sh) builds into `ios/build/DenreiRtc.xcframework` ([ADR-0033](../../docs/adr/0033-one-app-core-in-rust.md), [ADR-0035](../../docs/adr/0035-the-iphone-app-on-the-device-core.md)). Build it before `swift build` or `swift test`, and again after `denrei-device`, `denrei-rtc`, `denrei-app` or `denrei-ios` changes.

| Area | Types |
| --- | --- |
| Application messages | `Command`, `ServerMessage`, `Welcome`, `CommandResult`, and the attachments and vocabulary (`Attachment`, `AttachmentTransfer`, `Vocabulary`). What events, and `welcome`, say of sessions and launches is the app core's to read (`denrei-app`); the types it answers with are here (`SessionSummary`, `Launch`) |
| Keys and stored Macs | The device's keys (`DeviceKeys`, which takes any `MessageSigner`, so the signing key can live in the Secure Enclave), what the app keeps of a Mac it is paired with (`PairedHost`), and the encodings and ids (`Base64URL`, `Base32`, `KeyID`) |
| Notifications | What the device registers with a Mac (`NotifySet`, `NotifyAddress`), what a notification says, sealed to the device (`Sealed`, `NotifyPayload`, `NotifyContent`), and what was shown (`NotifyShown`) |
| Shared with the extensions | The App Groups and files (`AppGroup`, `SharedPaths`, `SharedFile`, `FileLock`), the keychain group (`Keychain`, `DeviceBox`), the device outbox (`Outbox`), what the share extension leaves (`ShareQueue`, `SharedSessions`), and the links that open a session (`SessionLinks`) |
| Images | Preparing an image for upload (`ImagePreparation`) |
| The app's cores | In the module `DenreiAppCore`: `DeviceCore`, the pairing with Macs and the channels to them, over the C interface of `denrei-device`, and `AppCore`, what the app makes of the Mac's messages, over that of `denrei-app`. The app alone links it, so the extensions stay without it |
| Text | `UserText` and its catalog (`Localizable.xcstrings`): an error's `description` is English, for the log, and its `userText` is for the screen |

The app gives `DeviceCore` its keys and its Macs, and what the core needs of iOS (`DevicePlatform`: HTTPS, a signature, storing a Mac), and gets events. When to connect, and finding a Mac with Bonjour, are the app's ([04-transport](../../docs/spec/04-transport.md)); `ios/Denrei/Sources/Core/Device.swift` is where it does.

## denrei-swift-dev

A macOS terminal client built on the package, for checking it against the daemon with the end-to-end scripts. Its commands, described at the top of its [main.swift](Sources/denrei-swift-dev/main.swift):

| Command | Does |
| --- | --- |
| `pair` | Pairs with a Mac at an address |
| `connect` | Connects as the paired device and prints every message; stdin lines send instructions, launches and images |

```sh
scripts/build-rtc-xcframework.sh                     # from the repository root, once
cargo build --manifest-path daemon/Cargo.toml
cd ios/DenreiKit
swift test
swift build
python3 ../../scripts/attach-e2e-swift.py ../../daemon/target/debug/denrei .build/debug/denrei-swift-dev
python3 ../../scripts/launch-e2e-swift.py ../../daemon/target/debug/denrei .build/debug/denrei-swift-dev
```

The connection itself, over both paths, is checked by [scripts/device-e2e.py](../../scripts/device-e2e.py), with the device core alone.
