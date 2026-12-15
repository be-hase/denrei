import CryptoKit
import Foundation
import RCAKit

// The internet path of rca-swift-dev: offers go through the gateway, and the pushes the
// device receives come in on stdin.

/// The rca-rtc configuration from --rtc-config: `stun` and `interfaces`, and switches (such
/// as those of a test build) as booleans.
func rtcConfig(_ text: String?) -> RtcInstance.Config {
    guard let text else { return RtcInstance.Config() }
    guard let data = text.data(using: .utf8), let object = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any]
    else { fail("--rtc-config must be a JSON object") }
    var config = RtcInstance.Config()
    for (key, value) in object {
        switch (key, value) {
        case ("stun", let list as [String]): config.stun = list
        case ("interfaces", let list as [String]): config.interfaces = list
        case (_, let flag as Bool): config.extra[key] = flag
        default: fail("--rtc-config: \(key) isn't a list of strings or a boolean")
        }
    }
    return config
}

/// The internet path, sending through the gateway at `url`.
func internetPath(gateway url: String, config: String?) -> InternetPath {
    let gateway: GatewayClient
    do { gateway = try GatewayClient(base: url) } catch { fail("--gateway: \(error)") }
    return InternetPath(config: rtcConfig(config)) { body throws(GatewayError) in
        try await gateway.push(body)
        printJSON(["t": "offer.sent"])
    }
}

/// Reads the pushes the device receives from stdin, and hands answers and rejections from the
/// host whose pinned key is `hostKey` to `path`. Other messages are printed as skipped.
func readPushes(into path: InternetPath, hostKey: P256.Signing.PublicKey, keys: SoftwareDeviceKeys) {
    Task.detached {
        var replay = ReplayGuard()
        do {
            for try await line in FileHandle.standardInput.bytes.lines {
                guard let data = line.data(using: .utf8),
                      let userInfo = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
                      case .sealed(_, let sealed)? = PushPayload(userInfo)
                else {
                    warn("not a sealed push; skipped")
                    continue
                }
                let json: Data
                do {
                    json = try SealedPush.fromHost(sealed, hostKey: hostKey, deviceID: keys.deviceKeys.id, box: keys.box)
                } catch {
                    warn("a push that doesn't check out: \(error)")
                    continue
                }
                let now = unixNow()
                replay.prune(now: now)
                guard let signal = Signal.parse(json, now: now, replay: &replay) else {
                    warn("a signaling message that is malformed, expired or replayed")
                    continue
                }
                switch signal {
                case .rtcAnswer, .rtcReject:
                    if !path.answers.deliver(signal, from: KeyID(publicKey: hostKey)) {
                        warn("an answer for no pending attempt; dropped")
                    }
                case .hostAddress: printJSON(["skipped": "host.address"])
                case .addressAck: printJSON(["skipped": "address.ack"])
                case .other(let t): printJSON(["skipped": t])
                }
            }
        } catch {
            warn("stdin: \(error)")
        }
    }
}

func connectInternet(dir: String, gateway: String, config: String?) async {
    let identity = Identity.load(dir: dir)
    let (host, keys) = (identity.paired, identity.keys.deviceKeys)
    let path = internetPath(gateway: gateway, config: config)
    readPushes(into: path, hostKey: host.key, keys: identity.keys)
    // The host may not have this device's latest address for answers yet.
    let reply = identity.push?.pending(for: host.id, owner: keys.signer.publicKey, now: unixNow())?.address
    do {
        let connected = try await path.connect(to: host, keys: keys, hello: Hello(app: .init(version: "dev")), reply: reply) {
            progress in printJSON(["progress": "\(progress)"])
        }
        if case .internet(let pair) = connected.path { printJSON(["open": printable(pair)]) }
        print(printable(String(decoding: connected.welcome, as: UTF8.self)))
        await connected.session.close()
        exit(0)
    } catch {
        fail("\(error)")
    }
}

func pairInternet(link text: String, dir: String, name: String, gateway: String, config: String?) async {
    let link: PairingLink
    do { link = try PairingLink(text) } catch { fail("\(error)") }
    var identity = Identity.stored(dir: dir) ?? Identity(name: name, keys: SoftwareDeviceKeys())
    identity.name = name
    let keys = identity.keys
    guard var registration = identity.push else { fail("pairing over the internet needs a binding: bind first") }
    do {
        registration.forget(host: link.hostID)
        guard let (issued, _) = try registration.address(for: link.hostKey, signer: keys.signing, now: unixNow()) else {
            fail("pairing over the internet needs a binding: bind first")
        }
        identity.push = registration
        // Kept before it is sent, so a generation once given out is never reused.
        try identity.save(dir: dir)
        let path = internetPath(gateway: gateway, config: config)
        readPushes(into: path, hostKey: link.hostKey, keys: keys)
        let push = [PushRegistration.app: issued.address]
        let pairing = try await path.pair(
            link, keys: keys.deviceKeys, name: name, model: "rca-swift-dev", reply: issued.address, push: push)
        try await pairing.confirmed()
        print("Words: \(printable(pairing.words.joined(separator: " ")))")
        print("Waiting for confirmation at the Mac…")
        var host = try await pairing.outcome()
        if let stored = identity.host, stored.id == host.id { host = stored.pairedAgain(as: host) }
        identity.host = host
        try identity.save(dir: dir)
        print(printable("Paired with \(host.name) as \(name) over the internet."))
        exit(0)
    } catch {
        fail("\(error)")
    }
}
