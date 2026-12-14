# RCAKit

The Swift implementation of the rca/1 wire protocol for the iOS app: ids and encodings, the
`rca-hs/1` channel handshake, the record layer, sealed messages (HPKE), pairing fingerprints and
relay frames. It uses CryptoKit only and is checked against the shared test vectors in
`protocol/vectors/rca-1.json`.

```sh
swift test
```
