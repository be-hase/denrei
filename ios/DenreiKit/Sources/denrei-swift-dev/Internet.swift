import CryptoKit
import DenreiKit
import Foundation
import Network
import Synchronization

// The internet path of denrei-swift-dev: offers go through the gateway, and the pushes the
// device receives come in on stdin.

/// The denrei-rtc configuration from --rtc-config: `stun` and `interfaces`, and switches (such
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
/// host whose pinned key is `hostKey` to `path`. Other messages are printed as skipped. Lines
/// starting with "/" go to `commands`, if given.
func readPushes(
    into path: InternetPath, hostKey: P256.Signing.PublicKey, keys: SoftwareDeviceKeys,
    commands: AsyncStream<String>.Continuation? = nil
) {
    Task.detached {
        var replay = ReplayGuard()
        do {
            for try await line in FileHandle.standardInput.bytes.lines {
                if line.hasPrefix("/"), let commands {
                    commands.yield(line.trimmingCharacters(in: .whitespaces))
                    continue
                }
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
        commands?.finish()
    }
}

func connectInternet(dir: String, gateway: String, config: String?, switchTo local: NWEndpoint?) async {
    var identity = Identity.load(dir: dir)
    let (host, keys) = (identity.paired, identity.keys.deviceKeys)
    let path = internetPath(gateway: gateway, config: config)
    let commands = local == nil ? nil : AsyncStream<String>.makeStream()
    readPushes(into: path, hostKey: host.key, keys: identity.keys, commands: commands?.continuation)
    // The host may not have this device's latest address for answers yet.
    let reply = identity.push?.pending(for: host.id, owner: keys.signer.publicKey, now: unixNow())?.address
    let hello = Hello(app: .init(version: "dev"))
    let progress: @Sendable (InternetProgress) -> Void = { progress in printJSON(["progress": "\(progress)"]) }
    let connected: ChannelSession.Connected
    do {
        connected = try await path.connect(to: host, keys: keys, hello: hello, reply: reply, progress: progress)
    } catch {
        fail("\(error)")
    }
    if case .internet(let pair) = connected.path { printJSON(["open": printable(pair)]) }
    // The enrollment the next sealed messages carry.
    if case .welcome(let welcome)? = try? ServerMessage(json: connected.welcome),
       identity.host?.update(enrollment: welcome.host.enrollment) == true {
        do { try identity.save(dir: dir) } catch { warn("cannot save \(dir): \(error)") }
    }
    print(printable(String(decoding: connected.welcome, as: UTF8.self)))
    let session = connected.session
    guard let local, let commands else {
        await session.close()
        exit(0)
    }
    // --switch: the channel stays, and moves between the paths on /resume.
    let dropped = Mutex(false)
    Task.detached {
        while true {
            do {
                for try await json in session.messages { print(printable(String(decoding: json, as: UTF8.self))) }
                exit(0)
            } catch {
                // Unless the channel ended: kept since /drop, or already moved by /resume.
                // Dropped first: a /resume that ends meanwhile clears it once the channel moved.
                let wasDropped = dropped.withLock { $0 }
                let ended = await session.closeReason != nil
                let kept = await session.kept
                guard !ended, wasDropped || !kept else { fail("connection closed: \(error)") }
                while dropped.withLock({ $0 }), await session.kept { try? await Task.sleep(for: .milliseconds(20)) }
            }
        }
    }
    for await line in commands.stream {
        do {
            switch line {
            case "/quit":
                await session.close()
                exit(0)
            case "/drop":
                dropped.withLock { $0 = true }
                await session.detach(.network("dropped"))
            case "/resume local":
                guard case .resumed = try await session.resume(at: local) else { fail("the daemon refused the resumption") }
                dropped.withLock { $0 = false }
                printJSON(["resumed": "local"])
            case "/resume internet":
                let reconnection = try await path.reconnect(
                    to: host, keys: keys, hello: hello, reply: reply, kept: session, progress: progress)
                guard case .resumed = reconnection else { fail("a new channel instead of the resumption") }
                dropped.withLock { $0 = false }
                printJSON(["resumed": "internet"])
            default:
                warn("with --switch: /drop, /resume local, /resume internet or /quit")
            }
        } catch {
            fail("\(line): \(error)")
        }
    }
    await session.close()
    exit(0)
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
            link, keys: keys.deviceKeys, name: name, model: "denrei-swift-dev", reply: issued.address, push: push)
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
