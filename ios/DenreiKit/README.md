# DenreiKit

The Swift package shared by the iOS app and its extensions ([07-ios-app](../../docs/spec/07-ios-app.md#targets)): the denrei/1 protocol, the device's side of both paths and of the gateway's relay, and what the app shares with its extensions. It is checked against the shared test vectors in `protocol/vectors/denrei-1.json`.

It builds for iOS 26 and macOS 26 (for `swift test` and `denrei-swift-dev`). Besides the system frameworks (Foundation, CryptoKit, Network, Security, and for images and colors ImageIO and UIKit where they exist), it links `denrei-ios`, the device core, the internet path and what an app makes of the Mac's messages in one Rust library, as the binary target `DenreiRtc`: an xcframework that [scripts/build-rtc-xcframework.sh](../../scripts/build-rtc-xcframework.sh) builds into `ios/build/DenreiRtc.xcframework` ([ADR-0012](../../docs/adr/0012-webrtc-with-str0m.md), [ADR-0033](../../docs/adr/0033-one-app-core-in-rust.md)). Build it before `swift build` or `swift test`, and again after `denrei-device`, `denrei-rtc`, `denrei-app` or `denrei-ios` changes. `DENREI_RTC_XCFRAMEWORK` (relative to this directory) points to another build, such as a test build with features of its own.

| Area | Types |
| --- | --- |
| Wire protocol | Ids and encodings (`KeyID`, `Base64URL`, and the internal `Base32`), the `denrei-hs/1` channel handshake and resumption (`Handshake`, `DeviceHandshake`, `DeviceResume`), the record layer (`Channel`), sealed messages (`Sealed`, HPKE), pairing fingerprints (`Fingerprint`), and the local path's Bonjour tags (`LocalTags`) and framing (`LocalFrame`) |
| Application messages | `Hello`, `Command`, `ServerMessage`, `Welcome`, `CommandResult`, and the attachments and vocabulary (`Attachment`, `AttachmentTransfer`, `Vocabulary`). What events, and `welcome`, say of sessions and launches is the app core's to read (`denrei-app`); the types it answers with are here (`SessionSummary`, `Launch`) |
| Local path | Finding the Mac with Bonjour (`LocalBrowser`) and the TCP connection on Network.framework (`TCPTransport`) |
| Internet path | The signaling and `denrei-rtc` attempts (`InternetPath`, `Ice`, `RtcAttempt`), and choosing between the paths (`PathChoice.swift`) |
| Channels and pairing | Pairing links (`PairingLink`), pairing over either path (`Pairing`), and encrypted channels with the acknowledgement, keepalive, silence and resumption rules (`ChannelSession`). `DeviceKeys` takes any `MessageSigner`, so the signing key can live in the Secure Enclave |
| Relay | The signed objects (`Signed`), the host's grants for the device (`Grant`, `GrantBody`, `GrantPurpose`), relay requests (`RelayMessage`), and a client of `POST /v1/relay` on URLSession (`RelayClient`, `RelayError`); the sealed messages exchanged with a host through it, with their signaling messages (`SealedMessage`, `Signal`, `SignalMessage`, `ReplayGuard`); and unpairing through it or on a channel opened for it (`UnpairRelay`, `UnpairChannel`). The app keeps the host's grant in `PairedHost.grant`, renewed by every `welcome` |
| Shared with the extensions | The App Groups and files (`AppGroup`, `SharedPaths`, `SharedFile`, `FileLock`), the keychain group (`Keychain`, `DeviceBox`), the device outbox (`Outbox`), what the share extension leaves (`ShareQueue`, `SharedSessions`), and the links that open a session (`SessionLinks`) |
| Images | Preparing an image for upload (`ImagePreparation`) |
| The app's cores | In the module `DenreiAppCore`: `DeviceCore`, the pairing with Macs and the channels to them, over the C interface of `denrei-device`, and `AppCore`, what the app makes of the Mac's messages, over that of `denrei-app`. The app alone links it, so the extensions stay without it |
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
- **The internet path.** `Pairing.start` takes an `InternetPath` as well. It turns to it only when the link has a pairing grant (`g`), once a local candidate fails or the pairing tag hasn't shown up within `internetAfter` (2 seconds by default). The Mac's answer comes back as the relay's reply.

## denrei-swift-dev

A macOS terminal client built on the package, for checking it against the daemon, the gateway and the end-to-end scripts. Its commands, described at the top of its [main.swift](Sources/denrei-swift-dev/main.swift):

| Command | Does |
| --- | --- |
| `pair` | Pairs with a Mac, over the local path or (`--internet`) through the relay |
| `connect` | Connects as the paired device and prints every message; stdin lines send instructions, launches and images, and drop or resume the channel. With `--internet`, over the internet path, with its offer through the relay: it prints the welcome and exits, unless `--switch --addr` keeps the channel open; stdin then takes `/drop`, `/resume local`, `/resume internet` and `/quit`, and nothing else |
| `forget` | Forgets the paired host and keeps its unpairing to deliver, as the app's Forget does when it can't tell the Mac at once |
| `unpair` | Delivers that unpairing, on a channel opened for it or (`--internet`) through the relay |

Without `--addr`, it finds the daemon with Bonjour, as the app does.

```sh
scripts/build-rtc-xcframework.sh                     # from the repository root, once
cd ios/DenreiKit
swift test
swift build && .build/debug/denrei-swift-dev
python3 ../../scripts/local-e2e.py ../../daemon/target/debug/denrei --swift .build/debug/denrei-swift-dev
```

The scripts that take it with `--swift` or use it on their own are `scripts/local-e2e.py`, `internet-e2e.py`, `attach-e2e-swift.py` and `launch-e2e-swift.py`.
