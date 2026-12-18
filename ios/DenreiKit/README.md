# DenreiKit

The Swift package shared by the iOS app and its extensions ([07-ios-app](../../docs/spec/07-ios-app.md#targets)): the denrei/1 protocol, the device's side of both paths and of push, and what the app shares with its extensions. It is checked against the shared test vectors in `protocol/vectors/denrei-1.json`.

It builds for iOS 26 and macOS 26 (for `swift test` and `denrei-swift-dev`). Besides the system frameworks (Foundation, CryptoKit, Network, Security, and for images, notifications and colors ImageIO, UserNotifications and UIKit where they exist), it links `denrei-rtc`, the internet path, as the binary target `DenreiRtc`: an xcframework that [scripts/build-rtc-xcframework.sh](../../scripts/build-rtc-xcframework.sh) builds into `ios/build/DenreiRtc.xcframework` ([ADR-0012](../../docs/adr/0012-webrtc-with-str0m.md)). Build it before `swift build` or `swift test`, and again after `denrei-rtc` changes. `DENREI_RTC_XCFRAMEWORK` (relative to this directory) points to another build, such as a test build with features of its own.

| Area | Types |
| --- | --- |
| Wire protocol | Ids and encodings (`KeyID`, `Base64URL`, and the internal `Base32`), the `denrei-hs/1` channel handshake and resumption (`Handshake`, `DeviceHandshake`, `DeviceResume`), the record layer (`Channel`), sealed messages (`Sealed`, HPKE), pairing fingerprints (`Fingerprint`), and the local path's Bonjour tags (`LocalTags`) and framing (`LocalFrame`) |
| Application messages | `Hello`, `Command`, `ServerMessage`, `Welcome`, `Event`, `CommandResult`, and the attachments and vocabulary (`Attachment`, `AttachmentTransfer`, `Vocabulary`) |
| Local path | Finding the Mac with Bonjour (`LocalBrowser`) and the TCP connection on Network.framework (`TCPTransport`) |
| Internet path | The signaling and `denrei-rtc` attempts (`InternetPath`, `Ice`, `RtcAttempt`), and choosing between the paths (`PathChoice.swift`) |
| Channels and pairing | Pairing links (`PairingLink`), pairing over either path (`Pairing`), and encrypted channels with the acknowledgement, keepalive, silence and resumption rules (`ChannelSession`). `DeviceKeys` takes any `MessageSigner`, so the signing key can live in the Secure Enclave |
| Push | The gateway's signed objects (`Signed`, `BindingBody`, `ChildBinding`, push addresses with `Address`, push requests with `RequestBody` and `PushBody`) and the payload budgets (`PushBudget`); a gateway client on URLSession (`GatewayClient`: `/v1/bind`, `/v1/bind/confirm`, `/v1/bind/child`, `/v1/push`); the device's binding and the addresses it issues to its hosts (`PushRegistration`); and the sealed pushes exchanged with a host, with their signaling messages (`SealedPush`, `Signal`, `SignalMessage`, `PushPayload`, `ReplayGuard`). The app keeps the Mac app's address for the device in `PairedHost.hostPush`, highest `gen` first |
| Notifications | Opening and checking alerts as the Notification Service Extension does (`AlertReceiver`, `AlertContent`), the verified records that actions act on (`AlertRecords`), the categories and actions (`AlertCategory`, `AlertAction`), and the preferences (`NotificationPrefs`) ([08-notifications](../../docs/spec/08-notifications.md#actions)) |
| Live Activities | The content, the reference of an activity the Mac started, and the commands about them (`LiveActivityContent`, `LiveActivityReference`) |
| Shared with the extensions | The App Groups and files (`AppGroup`, `SharedPaths`, `SharedFile`, `FileLock`), the keychain group (`Keychain`, `DeviceBox`), the device outbox (`Outbox`, `ActionSender`) and what the share extension leaves (`ShareQueue`, `SharedSessions`) |
| Images | Preparing an image for upload (`ImagePreparation`) |
| Text | `UserText` and its catalog (`Localizable.xcstrings`): an error's `description` is English, for the log, and its `userText` is for the screen |

```swift
let pairing = try await Pairing.start(PairingLink(link), keys: keys, name: "My iPhone", model: model)
show(pairing.words)                      // the user compares them with the words at the Mac
var host = try await pairing.outcome()   // keep it, then connect:

let connected = try await ChannelSession.connect(to: host, keys: keys,
                                                hello: Hello(app: .init(version: "1.0")))
try handle(connected.welcome)             // the first message is always the welcome
if host.update(reachedAt: connected.address) { save(host) }  // tried when no tag answers
for try await json in connected.session.messages { try handle(json) }

func handle(_ json: Data) throws {
    switch try ServerMessage(json: json) {
    case .welcome(let w): if host.update(discoveryKey: w.host.discoveryKey) { save(host) }
    case .host(let h): if host.update(discoveryKey: h.discoveryKey) { save(host) }  // a new key
    case .caughtUp: break  // events before this are history; after it, live
    default: break  // events and results
    }
}
```

This is the local path alone.

- **Finding the Mac.** Both calls look for the Mac on the local network (the pairing tag, or the host's discovery tags) and try each candidate in turn: discovery is only a hint, and the pinned host key decides. When no tag answers, the host's last address is tried (the daemon keeps its port).
- **Connecting.** A device connection counts once an authenticated welcome arrives.
- **An explicit address.** Both also take an explicit address (`at: NWEndpoint(hostPort: "127.0.0.1:7400")`).
- **The internet path.** `Pairing.start` takes an `InternetPath` as well. It turns to it only when the link has a pairing address and `push` holds the device's `ios` address (where the Mac's answer goes), once a local candidate fails or the pairing tag hasn't shown up within `internetAfter` (2 seconds by default).

## denrei-swift-dev

A macOS terminal client built on the package, for checking it against the daemon, the gateway and the end-to-end scripts. Its commands, described at the top of its [main.swift](Sources/denrei-swift-dev/main.swift):

| Command | Does |
| --- | --- |
| `bind` | Binds an APNs token at a gateway as the device, reading the challenge push from stdin |
| `pair` | Pairs with a Mac, over the local path or (`--internet`) through the gateway |
| `connect` | Connects as the paired device and prints every message; stdin lines send instructions, launches, images, Live Activity tokens and preferences, and drop or resume the channel. With `--internet`, over the internet path: stdin carries the APNs payloads the device receives, and it prints the welcome and exits, unless `--switch --addr` keeps the channel open; stdin then also takes `/drop`, `/resume local`, `/resume internet` and `/quit`, and nothing else |
| `push` | Seals a message to the paired host and prints the push request, or sends it to a gateway given with `--gateway` |
| `receive` | Opens a push the device received, as the app does |
| `notify` | Handles an alert as the Notification Service Extension does, and prints how it shows |
| `act` | Takes an action on an alert that `notify` kept, as the app does |

Without `--addr`, it finds the daemon with Bonjour, as the app does.

```sh
scripts/build-rtc-xcframework.sh                     # from the repository root, once
cd ios/DenreiKit
swift test
swift build && .build/debug/denrei-swift-dev
python3 ../../scripts/local-e2e.py ../../daemon/target/debug/denrei --swift .build/debug/denrei-swift-dev
.build/debug/denrei-swift-dev push '{"t": "address.ack", "slot": "mac", "gen": 1}' --dir <dir>
```

The scripts that take it with `--swift` or use it on their own are `scripts/local-e2e.py`, `push-e2e.py`, `internet-e2e.py`, `attach-e2e-swift.py`, `launch-e2e-swift.py` and `liveactivity-e2e-swift.py`.
