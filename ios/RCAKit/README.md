# RCAKit

The Swift implementation of the rca/1 protocol for the iOS app. It uses Foundation and CryptoKit
only and is checked against the shared test vectors in `protocol/vectors/rca-1.json`.

- Wire protocol: ids and encodings, the `rca-hs/1` channel handshake, the record layer, sealed
  messages (HPKE), pairing fingerprints and relay frames.
- Device client: pairing links (`PairingLink`), pairing (`Pairing`), the relay WebSocket with its
  keepalive (`WebSocketTransport`), encrypted channels with the acknowledgement rules
  (`ChannelSession`), and the application messages (`Hello`, `Command`, `ServerMessage`).
  `DeviceKeys` takes any `MessageSigner`, so the signing key can live in the Secure Enclave.

```swift
let pairing = try await Pairing.start(PairingLink(link), keys: keys, name: "My iPhone", model: model)
show(pairing.words)                      // the user compares them with the words at the Mac
let host = try await pairing.outcome()   // keep it, then connect:

let session = try await ChannelSession.connect(to: host, keys: keys)
try await session.send(Hello(app: .init(version: "1.0")))
for try await json in session.messages {
    switch try ServerMessage(json: json) { /* welcome, then events and results */ }
}
```

`rca-swift-dev` is a macOS terminal client built on the package. `scripts/relay-e2e.py --swift`
uses it to check the client against the daemon and a local relay.

```sh
swift test
swift build && .build/debug/rca-swift-dev
```
