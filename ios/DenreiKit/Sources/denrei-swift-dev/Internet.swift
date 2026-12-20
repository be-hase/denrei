import CryptoKit
import DenreiKit
import Foundation
import Network
import Synchronization

// The internet path of denrei-swift-dev: offers go through the relay, and the answers come
// back in its replies.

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

/// The internet path, sending through the relay at `url`.
func internetPath(gateway url: String, config: String?) -> InternetPath {
    let relay: RelayClient
    do { relay = try RelayClient(base: url) } catch { fail("--gateway: \(error)") }
    return InternetPath(config: rtcConfig(config)) { message, grant, signer throws(RelayError) in
        printJSON(["t": "offer.sent"])
        return try await relay.send(message, grant: grant, signer: signer)
    }
}

/// The lines starting with "/" read from stdin, for --switch.
func readCommands() -> AsyncStream<String> {
    let (stream, continuation) = AsyncStream<String>.makeStream()
    Task.detached {
        do {
            for try await line in FileHandle.standardInput.bytes.lines where line.hasPrefix("/") {
                continuation.yield(line.trimmingCharacters(in: .whitespaces))
            }
        } catch {
            warn("stdin: \(error)")
        }
        continuation.finish()
    }
    return stream
}

func connectInternet(dir: String, gateway: String, config: String?, switchTo local: NWEndpoint?) async {
    var identity = Identity.load(dir: dir)
    let (host, keys) = (identity.paired, identity.keys.deviceKeys)
    let path = internetPath(gateway: gateway, config: config)
    let commands = local == nil ? nil : readCommands()
    let hello = Hello(app: .init(version: "dev"))
    let progress: @Sendable (InternetProgress) -> Void = { progress in printJSON(["progress": "\(progress)"]) }
    let connected: ChannelSession.Connected
    do {
        connected = try await path.connect(to: host, keys: keys, hello: hello, progress: progress)
    } catch {
        fail("\(error)")
    }
    if case .internet(let pair) = connected.path { printJSON(["open": printable(pair)]) }
    // The enrollment the next sealed messages carry, and the new grant.
    if case .welcome(let welcome)? = try? ServerMessage(json: connected.welcome) {
        let enrolled = identity.host?.update(enrollment: welcome.host.enrollment) == true
        let granted = identity.host?.update(grant: welcome.host.grant, device: keys.signer.publicKey) == true
        if enrolled || granted {
            do { try identity.save(dir: dir) } catch { warn("cannot save \(dir): \(error)") }
        }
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
    for await line in commands {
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
                    to: host, keys: keys, hello: hello, kept: session, progress: progress)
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

func pairInternet(link text: String, dir: String, name: String, gateway: String, config: String?, decline: Bool) async {
    let link: PairingLink
    do { link = try PairingLink(text) } catch { fail("\(error)") }
    var identity = Identity.stored(dir: dir) ?? Identity(name: name, keys: SoftwareDeviceKeys())
    identity.name = name
    let keys = identity.keys
    do {
        let path = internetPath(gateway: gateway, config: config)
        let pairing = try await path.pair(link, keys: keys.deviceKeys, name: name, model: "denrei-swift-dev")
        let host = try await decide(pairing, decline: decline)
        try paired(host, identity: &identity, dir: dir)
        print(printable("Paired with \(host.name) as \(name) over the internet."))
        exit(0)
    } catch {
        fail("\(error)")
    }
}
