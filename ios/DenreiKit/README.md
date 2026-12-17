# DenreiKit

The Swift implementation of the denrei/1 protocol for the iOS app. It uses Foundation, CryptoKit and
Network only and is checked against the shared test vectors in `protocol/vectors/denrei-1.json`.

- Wire protocol: ids and encodings, the `denrei-hs/1` channel handshake, the record layer, sealed
  messages (HPKE), pairing fingerprints, and the local path's Bonjour tags (`LocalTags`) and
  framing (`LocalFrame`).
- Device client: pairing links (`PairingLink`), pairing (`Pairing`), finding the Mac with Bonjour
  (`LocalBrowser`), the local path's TCP connection on Network.framework (`TCPTransport`),
  encrypted channels with the acknowledgement, keepalive and silence rules (`ChannelSession`),
  and the application messages (`Hello`, `Command`, `ServerMessage`). `DeviceKeys` takes any
  `MessageSigner`, so the signing key can live in the Secure Enclave.
- Push: the gateway's signed objects (`Signed`, bindings, push addresses with `Address`, push
  requests with `RequestBody` and `PushBody`), the bind messages, the pairing push key and the
  payload budgets (`PushBudget`); a gateway client on URLSession (`GatewayClient`: `/v1/bind`,
  `/v1/bind/confirm`, `/v1/push`); the device's binding and the addresses it issues to its
  hosts (`PushRegistration`); and the sealed pushes exchanged with a host, with their signaling
  messages (`SealedPush`, `Signal`, `SignalMessage`, `PushPayload`). The app keeps the Mac
  app's address for the device in `PairedHost.hostPush`, highest `gen` first.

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

Both look for the Mac on the local network (the pairing tag, or the host's discovery tags) and
try each candidate in turn: discovery is only a hint, and the pinned host key decides. A device
connection counts once an authenticated welcome arrives; when no tag answers, the host's last
address is tried (the daemon keeps its port). Both also take an explicit address
(`at: NWEndpoint(hostPort: "127.0.0.1:7400")`).

`denrei-swift-dev` is a macOS terminal client built on the package. `scripts/local-e2e.py --swift`
uses it to check the client against the daemon over the local path. Its `push` command seals a
message to the paired host and prints the push request, or sends it to a gateway given with
`--gateway` (see the comment at the top of its `main.swift`):

```sh
swift test
swift build && .build/debug/denrei-swift-dev
python3 ../../scripts/local-e2e.py ../../daemon/target/debug/denrei --swift .build/debug/denrei-swift-dev
.build/debug/denrei-swift-dev push '{"t": "address.ack", "slot": "mac", "gen": 1}' --dir <dir>
```
