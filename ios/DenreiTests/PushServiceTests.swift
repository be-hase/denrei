import CryptoKit
@testable import DenreiKit
import Foundation
import Network
import Synchronization
import Testing
@testable import Denrei

/// A gateway in memory: it answers each request with `answer` and keeps what it was sent,
/// with the generation stored in push.json at that moment.
nonisolated final class FakePushGateway: Sendable {
    struct Sent: Sendable {
        let path: String
        let body: [String: JSONValue]
        let timeout: TimeInterval
        let storedGeneration: UInt64?
    }

    typealias Answer = @Sendable (String, [String: JSONValue]) async -> (Int, String)

    let sent = Mutex<[Sent]>([])
    let answer: Mutex<Answer>
    let store: URL

    init(store: URL, answer: @escaping Answer) {
        self.store = store
        self.answer = Mutex(answer)
    }

    var send: GatewayClient.Send {
        { [self] request in
            let path = request.url?.path() ?? ""
            let body = (try? JSONDecoder().decode([String: JSONValue].self, from: request.httpBody ?? Data())) ?? [:]
            let stored = (try? Data(contentsOf: store.appending(path: "push.json")))
                .flatMap { try? JSONDecoder().decode(PushRegistration.self, from: $0) }?.generation
            sent.withLock { $0.append(Sent(path: path, body: body, timeout: request.timeoutInterval, storedGeneration: stored)) }
            let reply = answer.withLock { $0 }
            let (status, text) = await reply(path, body)
            let response = HTTPURLResponse(url: request.url!, statusCode: status, httpVersion: nil, headerFields: nil)!
            return (Data(text.utf8), response)
        }
    }

    var paths: [String] { sent.withLock { $0.map(\.path) } }
}

/// The app's side as the push service sees it: one paired host, offline.
@MainActor
final class FakeHosts: PushHosts {
    let device = SoftwareDeviceKeys()
    let hostKey = P256.Signing.PrivateKey()
    let hostBox = P256.KeyAgreement.PrivateKey()
    var hosts: [HostConnection] = []
    var saved = 0
    /// The hosts the Mac removed this device from, by id.
    var removed: [String] = []
    /// Whether storing the host succeeds.
    var storing = true

    init() {
        let host = PairedHost(key: hostKey.publicKey, name: "mac", boxKey: hostBox.publicKey,
                              discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), enrollment: 1_765_600_000_000)
        let connection = HostConnection(host: host, keys: device.deviceKeys)
        connection.hostChanged = { [weak self] in
            guard let self else { return false }
            saved += 1
            return storing
        }
        hosts = [connection]
    }

    var connection: HostConnection { hosts[0] }
    func host(_ id: String) -> HostConnection? { hosts.first { $0.id == id } }
    var saves = true
    func removedByHost(_ connection: HostConnection) -> Bool {
        removed.append(connection.id)
        hosts.removeAll { $0 === connection }
        return saves
    }
    func deviceKeys() throws -> DeviceKeys { device.deviceKeys }
    func boxKey() throws -> P256.KeyAgreement.PrivateKey? { device.box }
    let internetAnswers: InternetAnswers? = InternetAnswers()

    /// A binding body as the gateway issues it (its signature isn't checked by apps).
    nonisolated static func binding(token: String, app: String, topic: String, owner: P256.Signing.PublicKey, issued: UInt64) -> Signed {
        let body: [String: JSONValue] = [
            "v": .integer(1), "token": .string(token), "app": .string(app), "env": .string("sandbox"),
            "topic": .string(topic), "owner": .string(Base64URL.encode(owner.sec1)), "issued": .integer(Int64(issued)),
            "expires": .integer(Int64(issued + PushLifetime.binding)),
        ]
        let text = try! JSONEncoder().encode(body)
        return Signed(body: Base64URL.encode(text), sig: Base64URL.encode(Data(repeating: 9, count: 64)))
    }

    /// The Mac app's address for this device, of generation `gen`.
    func macAddress(gen: UInt64, lasting: UInt64 = 86_400) throws -> Signed {
        let binding = Self.binding(token: "ab", app: "mac", topic: "com.example.denrei.mac", owner: hostKey.publicKey,
                                   issued: unixNow())
        return try Address.issue(owner: hostKey, binding: binding, sender: device.signing.publicKey, purpose: .peer,
                                 gen: gen, expires: unixNow() + lasting)
    }

    /// A sealed `host.address` push from the host, as APNs delivers it: a new address of
    /// generation `gen`, or `address`.
    func hostAddressPush(gen: UInt64 = 0, address: Signed? = nil, discoveryKey: DiscoveryKey) throws -> [AnyHashable: Any] {
        let address = try address ?? macAddress(gen: gen)
        let message: [String: JSONValue] = [
            "t": .string("host.address"), "id": .string(PushBody.randomID()), "expires": .integer(Int64(unixNow() + 300)),
            "push": .object(["body": .string(address.body), "sig": .string(address.sig)]),
            "discovery_key": .string(Base64URL.encode(discoveryKey.key)),
            "discovery_epoch": .integer(Int64(discoveryKey.epoch)),
        ]
        let sealed = try Sealed.seal(.push, hostID: connection.host.id, deviceID: device.deviceKeys.id, signer: hostKey,
                                     recipient: device.box.publicKey, payload: JSONEncoder().encode(message))
        return ["aps": ["content-available": 1], "denrei": ["v": 1, "f": connection.host.id.text, "s": Base64URL.encode(sealed)]]
    }

    /// A sealed push from `signer` (the paired host by default) carrying `message`.
    func sealedPush(_ message: [String: JSONValue], from signer: P256.Signing.PrivateKey? = nil) throws -> [AnyHashable: Any] {
        let signer = signer ?? hostKey
        let id = KeyID(publicKey: signer.publicKey)
        let sealed = try Sealed.seal(.push, hostID: id, deviceID: device.deviceKeys.id, signer: signer,
                                     recipient: device.box.publicKey, payload: JSONEncoder().encode(message))
        return ["aps": ["alert": ["title": "denrei", "loc-key": "Your Mac answered"], "content-available": 1, "mutable-content": 1],
                "denrei": ["v": 1, "f": id.text, "s": Base64URL.encode(sealed)]]
    }

    /// `rtc.answer` for `attempt`, or `rtc.reject` with `code`.
    static func rtcReply(attempt: Data, code: String? = nil) throws -> [String: JSONValue] {
        var message: [String: JSONValue] = [
            "id": .string(PushBody.randomID()), "expires": .integer(Int64(unixNow() + 60)),
            "attempt": .string(Base64URL.encode(attempt)),
        ]
        if let code {
            message["t"] = .string("rtc.reject")
            message["code"] = .string(code)
        } else {
            message["t"] = .string("rtc.answer")
            message["ice"] = try JSONDecoder().decode(JSONValue.self, from: answerIce.json)
        }
        return message
    }

    static let answerIce = try! Ice(
        ufrag: "abcd", pwd: String(repeating: "p", count: 22), fingerprint: Data(repeating: 7, count: 32), candidates: [])

    /// Opens a push request the device sent to the host: the signaling message in it.
    func opened(_ sent: FakePushGateway.Sent) throws -> [String: JSONValue] {
        guard case .object(let request)? = sent.body["request"], case .string(let body)? = request["body"] else {
            throw DenreiError.malformed("request")
        }
        let r = try JSONDecoder().decode([String: JSONValue].self, from: Base64URL.decode(body))
        guard case .string(let payload)? = r["payload"] else { throw DenreiError.malformed("payload") }
        let plain = try Sealed.open(.command, hostID: KeyID(publicKey: hostKey.publicKey), deviceID: device.deviceKeys.id,
                                    sender: device.signing.publicKey, recipient: hostBox, sealed: Base64URL.decode(payload))
        return try JSONDecoder().decode([String: JSONValue].self, from: plain)
    }
}

@MainActor
struct PushServiceTests {
    let directory = URL.temporaryDirectory.appending(path: "push-\(UUID().uuidString)")
    let config = PushConfig(env: "sandbox", topic: "com.example.denrei", gateway: "https://gateway.example.test")
    let token = Data(repeating: 0xAB, count: 32)

    /// Answers binds with 202, confirms with a binding issued at `issued` (now by default),
    /// pushes with 200.
    static func gatewayAnswers(issued: UInt64? = nil) -> FakePushGateway.Answer {
        { path, body in
            switch path {
            case "/v1/bind/confirm":
                guard case .string(let token)? = body["token"], case .string(let owner)? = body["owner"],
                      let key = try? P256.Signing.PublicKey(sec1: Base64URL.decode(owner))
                else { return (400, "{}") }
                let b = FakeHosts.binding(token: token, app: "ios", topic: "com.example.denrei", owner: key,
                                          issued: issued ?? unixNow())
                return (200, #"{"binding":{"body":"\#(b.body)","sig":"\#(b.sig)"}}"#)
            case "/v1/bind": return (202, #"{"ok":true}"#)
            default: return (200, #"{"ok":true}"#)
            }
        }
    }

    func challenge() -> [AnyHashable: Any] {
        ["aps": ["content-available": 1], "denrei": ["v": 1, "bind": ["c": Base64URL.encode(Data(count: 32)), "t": unixNow()]]]
    }

    /// A service with a token, bound through a challenge.
    func bound(_ hosts: FakeHosts, issued: UInt64? = nil) async -> (PushService, FakePushGateway) {
        let fake = FakePushGateway(store: directory, answer: Self.gatewayAnswers(issued: issued))
        let service = PushService(config: config, directory: directory, send: fake.send)
        service.model = hosts
        service.registered(token: token)
        await service.tick().value
        let result = await service.received(challenge())
        #expect(result == .newData)
        return (service, fake)
    }

    @Test func aPlaceholderGatewayIsNone() {
        #expect(PushConfig.configured("https://gateway.example.invalid") == nil)
        #expect(PushConfig.configured("https://invalid") == nil)
        #expect(PushConfig.configured("") == nil)
        #expect(PushConfig.configured("https://denrei-gateway.example.workers.dev") == "https://denrei-gateway.example.workers.dev")
    }

    @Test func aChallengeIsAnsweredWhileFresh() {
        let t: UInt64 = 1_765_700_000
        #expect(PushSchedule.fresh(challenge: t, now: t))
        #expect(PushSchedule.fresh(challenge: t, now: t + 599))
        #expect(!PushSchedule.fresh(challenge: t, now: t + 600))
        // A gateway clock a little ahead is allowed; far ahead is not.
        #expect(PushSchedule.fresh(challenge: t + 60, now: t))
        #expect(!PushSchedule.fresh(challenge: t + 61, now: t))
    }

    @Test func retriesBackOff() {
        #expect(PushSchedule.bindDelay(attempts: 0) == 300)
        #expect(PushSchedule.bindDelay(attempts: 3) == 480)
        #expect(PushSchedule.bindDelay(attempts: 20) == 3600)
        #expect(PushSchedule.resendDelay(attempts: 0) == 60)
        #expect(PushSchedule.resendDelay(attempts: 20) == 6 * 3600)

        var schedule = PushSchedule()
        #expect(schedule.due(0))
        schedule.tried(now: 1000, delay: PushSchedule.resendDelay)
        #expect(!schedule.due(1059) && schedule.due(1060))
        schedule.tried(now: 1060, delay: PushSchedule.resendDelay)
        #expect(schedule.next == 1060 + 120)
        // The gateway's Retry-After wins when it is longer.
        schedule.tried(now: 2000, delay: PushSchedule.resendDelay, retryAfter: 3600)
        #expect(schedule.next == 5600)
        schedule.reset()
        #expect(schedule.due(0))
    }

    @Test func keepsTheRegistrationOfThisBuildOnly() throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let service = PushService(config: config, directory: directory)
        #expect(service.status == .waitingForToken)
        service.registered(token: Data([0xAB, 0x01]))
        #expect(service.registration.token == "ab01")

        // Stored, out of backups, and read back by the same build.
        let file = directory.appending(path: "push.json")
        #expect(try file.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true)
        #expect(PushService(config: config, directory: directory).registration.token == "ab01")
        // Another environment: the token isn't for it.
        var production = config
        production.env = "production"
        #expect(PushService(config: production, directory: directory).registration.token == nil)
        // No gateway: nothing to bind with.
        var none = config
        none.gateway = nil
        #expect(PushService(config: none, directory: directory).status == .unconfigured)
    }

    @Test func anotherGatewayNeedsAFreshBinding() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, _) = await bound(hosts)
        let owner = hosts.device.signing.publicKey
        #expect(service.registration.currentBinding(owner: owner, now: unixNow()) != nil)
        var moved = config
        moved.gateway = "https://other.example.test"
        let after = PushService(config: moved, directory: directory)
        #expect(after.registration.token == service.registration.token, "the APNs token still holds")
        #expect(after.registration.currentBinding(owner: owner, now: unixNow()) == nil)
        #expect(after.registration.needsBinding(owner: owner, now: unixNow()))
    }

    @Test func aChallengeInTheBackgroundIsOnlyConfirmed() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, fake) = await bound(hosts)
        #expect(fake.paths == ["/v1/bind", "/v1/bind/confirm"])
        let sent = fake.sent.withLock { $0 }
        #expect(sent[0].timeout == 15 && sent[1].timeout == PushService.backgroundTimeout)
        #expect(service.registration.currentBinding(owner: hosts.device.signing.publicKey, now: unixNow()) != nil)
        // The device's address for the host waits for the foreground.
        #expect(service.registration.issued.isEmpty)
    }

    @Test func aHostAddressIsAcknowledgedByPushAndTheDevicesOwnFollows() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, fake) = await bound(hosts)
        // In the foreground, the device's address is issued, but the host has given no
        // address to push it with.
        await service.tick().value
        #expect(service.registration.issued[hosts.connection.id]?.pending == true)
        #expect(!fake.paths.contains("/v1/push"))

        let key2 = DiscoveryKey(key: Data(repeating: 2, count: 32), epoch: 2)
        let push = try hosts.hostAddressPush(gen: 1, discoveryKey: key2)
        let before = fake.paths.count
        #expect(await service.received(push) == .newData)
        #expect(hosts.connection.host.hostPushGen == 1 && hosts.connection.host.discoveryKey == key2.key)
        #expect(hosts.connection.host.discoveryEpoch == 2)
        #expect(hosts.saved == 1)
        let sent = fake.sent.withLock { Array($0[before...]) }
        #expect(sent.map(\.path) == ["/v1/push", "/v1/push"])
        #expect(sent.allSatisfy { $0.timeout == PushService.backgroundTimeout })
        let ack = try hosts.opened(sent[0])
        #expect(ack["t"] == .string("address.ack") && ack["slot"] == .string("mac") && ack["gen"] == .integer(1))
        let addresses = try hosts.opened(sent[1])
        #expect(addresses["t"] == .string("push.addresses"))
        // Its generation was stored before it went out.
        let issued = try #require(service.registration.issued[hosts.connection.id])
        #expect(try #require(sent[1].storedGeneration) >= issued.gen)

        // The same push again: refused, also by a service started anew.
        let count = fake.paths.count
        #expect(await service.received(push) == .noData)
        let restarted = PushService(config: config, directory: directory, send: fake.send)
        restarted.model = hosts
        #expect(await restarted.received(push) == .noData)
        #expect(fake.paths.count == count)
    }

    /// Gives the host an address of the Mac app's for this device, as a channel would.
    func giveMacAddress(_ hosts: FakeHosts, gen: UInt64 = 1, lasting: UInt64 = 86_400) throws {
        let address = try hosts.macAddress(gen: gen, lasting: lasting)
        let stored = hosts.connection.updateHost { host in
            host.update(hostPush: address, device: hosts.device.signing.publicKey) != .ignored
        }
        #expect(stored)
    }

    @Test func aBackgroundRefreshRenewsAndPushesTheAddress() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, fake) = await bound(hosts)
        // Bound, with a paired host that has no address yet: soon.
        let start = unixNow()
        #expect(service.nextRefresh(now: start) == Date(timeIntervalSince1970: TimeInterval(start + 3600)))
        try giveMacAddress(hosts)
        let before = fake.paths.count
        #expect(await service.refresh())
        let sent = fake.sent.withLock { Array($0[before...]) }
        #expect(sent.map(\.path) == ["/v1/push"])
        #expect(sent.allSatisfy { $0.timeout == PushService.backgroundTimeout })
        let message = try hosts.opened(sent[0])
        #expect(message["t"] == .string("push.addresses"))
        let issued = try #require(service.registration.issued[hosts.connection.id])
        #expect(issued.pending && issued.expires == issued.issuedAt + PushLifetime.address)
        // Once a day at most, or sooner while an address waits for its acknowledgement.
        let now = unixNow()
        #expect(service.nextRefresh(now: now) == Date(timeIntervalSince1970: TimeInterval(now + 3600)))
        service.acknowledged(host: hosts.connection.host.id, [("ios", issued.gen)])
        #expect(service.nextRefresh(now: now) == Date(timeIntervalSince1970: TimeInterval(now + 86_400)))
    }

    @Test func aSealedPushFromTheHostRenewsTheAddressForIt() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, fake) = await bound(hosts)
        try giveMacAddress(hosts)
        let before = fake.paths.count
        let message: [String: JSONValue] = [
            "t": .string("something.new"), "id": .string(PushBody.randomID()), "expires": .integer(Int64(unixNow() + 300)),
        ]
        #expect(await service.received(try hosts.sealedPush(message)) == .noData)
        let sent = fake.sent.withLock { Array($0[before...]) }
        #expect(sent.map(\.path) == ["/v1/push"])
        #expect(try hosts.opened(sent[0])["t"] == .string("push.addresses"))
        #expect(service.registration.issued[hosts.connection.id]?.pending == true)

        // From a stranger: nothing.
        let stranger = P256.Signing.PrivateKey()
        let count = fake.paths.count
        let other: [String: JSONValue] = [
            "t": .string("something.new"), "id": .string(PushBody.randomID()), "expires": .integer(Int64(unixNow() + 300)),
        ]
        _ = await service.received(try hosts.sealedPush(other, from: stranger))
        #expect(fake.paths.count == count)
    }

    @Test func aNewerMacAddressBringsANewDeviceAddressBack() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, fake) = await bound(hosts)
        try giveMacAddress(hosts, lasting: 20 * 86_400)
        await service.tick().value
        let first = try #require(service.registration.issued[hosts.connection.id])
        service.acknowledged(host: hosts.connection.host.id, [("ios", first.gen)])
        // Stored as if issued two days ago: it ends 28 days from now.
        let file = directory.appending(path: "push.json")
        var json = try #require(try JSONSerialization.jsonObject(with: Data(contentsOf: file)) as? [String: Any])
        var issued = try #require(json["issued"] as? [String: [String: Any]])
        let now = unixNow()
        issued[hosts.connection.id]?["issued_at"] = now - 2 * 86_400
        issued[hosts.connection.id]?["expires"] = now + 28 * 86_400
        json["issued"] = issued
        try JSONSerialization.data(withJSONObject: json).write(to: file)
        let restarted = PushService(config: config, directory: directory, send: fake.send)
        restarted.model = hosts
        #expect(restarted.registration.issued[hosts.connection.id]?.pending == false)

        // The Mac renewed its address, now lasting 30 days: this device's would end first.
        let before = fake.paths.count
        let push = try hosts.hostAddressPush(address: try hosts.macAddress(gen: 2, lasting: PushLifetime.address),
                                             discoveryKey: Self.key(1, 1))
        #expect(await restarted.received(push) == .newData)
        let sent = fake.sent.withLock { Array($0[before...]) }
        #expect(sent.map(\.path) == ["/v1/push", "/v1/push"])
        #expect(try hosts.opened(sent[0])["t"] == .string("address.ack"))
        let addresses = try hosts.opened(sent[1])
        #expect(addresses["t"] == .string("push.addresses"))
        let renewed = try #require(restarted.registration.issued[hosts.connection.id])
        #expect(renewed.gen > first.gen && renewed.pending && renewed.expires >= now + PushLifetime.address)
    }

    @Test func aHostForgottenWhileAPushIsHandledGetsNoAddress() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, fake) = await bound(hosts)
        let id = hosts.connection.host.id
        // Forgotten while the acknowledgement of the Mac's new address is on its way.
        fake.answer.withLock {
            $0 = { path, body in
                if path == "/v1/push" {
                    await MainActor.run {
                        hosts.hosts = []
                        service.forget(host: id)
                    }
                }
                return await Self.gatewayAnswers()(path, body)
            }
        }
        let before = fake.paths.count
        #expect(await service.received(try hosts.hostAddressPush(gen: 1, discoveryKey: Self.key(2, 2))) == .newData)
        let sent = fake.sent.withLock { Array($0[before...]) }
        #expect(sent.map(\.path) == ["/v1/push"])
        #expect(try hosts.opened(sent[0])["t"] == .string("address.ack"))
        // Nothing issued for it, nor pushed to it, then or later.
        #expect(service.registration.issued.isEmpty)
        await service.tick().value
        #expect(await service.refresh())
        #expect(fake.paths.count == before + 1)
        #expect(service.registration.issued.isEmpty && service.registration.generation == 0)
    }

    nonisolated static func key(_ byte: UInt8, _ epoch: UInt64) -> DiscoveryKey {
        DiscoveryKey(key: Data(repeating: byte, count: 32), epoch: epoch)
    }

    @Test func anOlderAddressDoesntRollTheDiscoveryKeyBack() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, fake) = await bound(hosts)
        #expect(await service.received(try hosts.hostAddressPush(gen: 2, discoveryKey: Self.key(3, 3))) == .newData)
        let count = fake.paths.count
        // Delayed: an older address, with the key of its time.
        #expect(await service.received(try hosts.hostAddressPush(gen: 1, discoveryKey: Self.key(2, 2))) == .noData)
        #expect(hosts.connection.host.discoveryKey == Self.key(3, 3).key && hosts.connection.host.hostPushGen == 2)
        #expect(fake.paths.count == count, "nothing to acknowledge")
    }

    @Test func aDelayedPushOfTheHeldAddressDoesntRollTheDiscoveryKeyBack() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, _) = await bound(hosts)
        let address = try hosts.macAddress(gen: 2)
        // The address came with key 2 over the channel; then the Mac replaced the key
        // (another device was revoked), and the channel brought key 3 alone.
        _ = hosts.connection.applyHostDetails(discoveryKey: Self.key(2, 2), push: address)
        _ = hosts.connection.applyHostDetails(discoveryKey: Self.key(3, 3), push: nil)
        // A push of that same address, sent before the key was replaced, arrives late.
        #expect(await service.received(try hosts.hostAddressPush(address: address, discoveryKey: Self.key(2, 2))) == .newData)
        #expect(hosts.connection.host.discoveryKey == Self.key(3, 3).key && hosts.connection.host.discoveryEpoch == 3)
        #expect(hosts.connection.host.hostPushGen == 2)
    }

    @Test func aNewerKeyInAPushIsKeptWhateverItsAddress() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, _) = await bound(hosts)
        #expect(await service.received(try hosts.hostAddressPush(gen: 3, discoveryKey: Self.key(2, 2))) == .newData)
        // An older address with a newer key: the key is the host's, the address isn't kept.
        #expect(await service.received(try hosts.hostAddressPush(gen: 1, discoveryKey: Self.key(4, 4))) == .newData)
        #expect(hosts.connection.host.discoveryKey == Self.key(4, 4).key && hosts.connection.host.hostPushGen == 3)
    }

    @Test func anAnswerForAReplacedTokenIsIgnored() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let newToken = Data(repeating: 0xCD, count: 32)
        let fake = FakePushGateway(store: directory, answer: Self.gatewayAnswers())
        let service = PushService(config: config, directory: directory, send: fake.send)
        service.model = hosts
        let first = Self.gatewayAnswers()
        fake.answer.withLock {
            $0 = { path, body in
                // The token changes while the bind for the old one is under way.
                if path == "/v1/bind", body["token"] == .string(String(repeating: "ab", count: 32)) {
                    await MainActor.run { service.registered(token: newToken) }
                }
                return await first(path, body)
            }
        }
        service.registered(token: token)
        await service.tick().value
        let tokens = fake.sent.withLock { $0.filter { $0.path == "/v1/bind" }.map { $0.body["token"] } }
        #expect(tokens == [.string(String(repeating: "ab", count: 32)), .string(String(repeating: "cd", count: 32))],
                "the new token is bound at once, not after the old one's backoff")
    }

    @Test func aRefusedRenewalBindsAfresh() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        // A binding with 20 days left: it is renewed.
        let (service, fake) = await bound(hosts, issued: unixNow() - 380 * 86_400)
        let answers = Self.gatewayAnswers()
        fake.answer.withLock {
            $0 = { path, body in
                if path == "/v1/bind", body["renew"] != nil { return (403, #"{"error":"binding signature"}"#) }
                return await answers(path, body)
            }
        }
        await service.tick().value
        let binds = fake.sent.withLock { $0.filter { $0.path == "/v1/bind" }.map { $0.body["renew"] != nil } }
        #expect(binds == [false, true, false])
        #expect(service.registration.binding == nil)
    }

    /// Puts a directory where `name` is written, so writing it fails.
    func blockWrites(_ name: String) throws {
        let path = directory.appending(path: name)
        try? FileManager.default.removeItem(at: path)
        try FileManager.default.createDirectory(at: path, withIntermediateDirectories: true)
    }

    @Test func aGenerationThatCantBeStoredIsntSent() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, fake) = await bound(hosts)
        try blockWrites("push.json")
        let before = fake.paths.count
        #expect(await service.received(try hosts.hostAddressPush(gen: 1, discoveryKey: Self.key(2, 2))) == .newData)
        // The acknowledgement goes; this device's new address doesn't, nor is it kept.
        #expect(fake.paths.count == before + 1)
        #expect(try hosts.opened(fake.sent.withLock { $0.last! })["t"] == .string("address.ack"))
        #expect(service.registration.issued.isEmpty && service.registration.generation == 0)
        #expect(service.pairingReply(hostKey: hosts.hostKey.publicKey, keys: hosts.device.deviceKeys) == nil)
        #expect(service.registration.generation == 0)
    }

    @Test func aMessageWhoseIdCantBeStoredIsntActedOn() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, fake) = await bound(hosts)
        try blockWrites("push-seen.json")
        let push = try hosts.hostAddressPush(gen: 1, discoveryKey: Self.key(2, 2))
        let before = fake.paths.count
        #expect(await service.received(push) == .failed)
        #expect(hosts.connection.host.hostPush == nil && fake.paths.count == before, "not kept, not acknowledged")
        // Once it can be stored, the same message (sent again by the host) is taken.
        try FileManager.default.removeItem(at: directory.appending(path: "push-seen.json"))
        #expect(await service.received(push) == .newData)
        #expect(hosts.connection.host.hostPushGen == 1)
    }

    @Test func aHostThatCantBeStoredDoesntAcknowledgeItsAddress() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, fake) = await bound(hosts)
        let connection = hosts.connection
        hosts.storing = false
        let address = try hosts.macAddress(gen: 1)
        let before = fake.paths.count
        #expect(await service.received(try hosts.hostAddressPush(address: address, discoveryKey: Self.key(2, 2))) == .failed)
        #expect(fake.paths.count == before, "not acknowledged")
        // Not kept in memory either: the host sends it again, and then it is new.
        #expect(connection.host.hostPush == nil && connection.host.discoveryEpoch == 1)
        hosts.storing = true
        #expect(await service.received(try hosts.hostAddressPush(address: address, discoveryKey: Self.key(2, 2))) == .newData)
        let ack = try hosts.opened(try #require(fake.sent.withLock { Array($0[before...]) }.first))
        #expect(ack["t"] == .string("address.ack") && ack["gen"] == .integer(1))
        #expect(connection.host.hostPushGen == 1 && connection.host.discoveryEpoch == 2)

        // Over the channel: nothing to acknowledge, and the same address offered again is new.
        hosts.storing = false
        let next = try hosts.macAddress(gen: 2)
        var (update, changed) = connection.applyHostDetails(discoveryKey: nil, push: next)
        #expect(update == .new(gen: 2) && changed)
        #expect(connection.stored(update, changed: changed) == .ignored)
        #expect(connection.host.hostPushGen == 1, "back to what was stored")
        hosts.storing = true
        (update, changed) = connection.applyHostDetails(discoveryKey: nil, push: next)
        #expect(update == .new(gen: 2) && connection.stored(update, changed: changed) == .new(gen: 2))
        #expect(connection.stored(.same(gen: 2), changed: false) == .same(gen: 2))
    }

    @Test func aFailedSaveEndsTheChannelAndTheNextWelcomeIsStored() async throws {
        let hosts = FakeHosts()
        let address = try hosts.macAddress(gen: 2)
        let rotated = Self.key(5, 5)
        let welcome = try JSONEncoder().encode([
            "t": JSONValue.string("welcome"), "clock": .integer(1), "sessions": .array([]),
            "host": .object([
                "name": .string("mac"), "version": .string("1"),
                "discovery_key": .string(Base64URL.encode(rotated.key)), "discovery_epoch": .integer(5),
                "push": .object(["body": .string(address.body), "sig": .string(address.sig)]),
            ]),
        ])
        let daemon = try await LoopbackDaemon(hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome)
        let host = PairedHost(key: hosts.hostKey.publicKey, name: "mac", boxKey: hosts.hostBox.publicKey,
                              discoveryKey: Self.key(1, 1), enrollment: 1_765_600_000_000)
        let connection = HostConnection(host: host, keys: hosts.device.deviceKeys)
        var storing = false
        var stored: [PairedHost] = []
        connection.hostChanged = { [unowned connection] in
            if storing { stored.append(connection.host) }
            return storing
        }
        let endpoint = daemon.endpoint
        connection.connect = { host, keys, hello, _ throws(ConnectionError) in
            try await ChannelSession.connect(to: host, keys: keys, hello: hello, at: endpoint)
        }
        connection.start()
        defer { connection.stop() }
        // The welcome's key and address can't be stored: rolled back, not acknowledged, and
        // the channel ends.
        #expect(await eventually { daemon.ended(0) })
        #expect(daemon.acks(on: 0).isEmpty)
        #expect(connection.host.discoveryEpoch == 1 && connection.host.hostPush == nil)
        storing = true
        // The next channel's welcome brings them again, and they are stored.
        #expect(await eventually { !daemon.acks(on: 1).isEmpty })
        #expect(daemon.acks(on: 1).first?["gen"] == .integer(2))
        #expect(connection.host.discoveryKey == rotated.key && connection.host.discoveryEpoch == 5)
        #expect(stored.last?.discoveryEpoch == 5 && stored.last?.hostPushGen == 2)
    }

    @Test func aLastAddressThatCantBeStoredKeepsTheChannel() async throws {
        let hosts = FakeHosts()
        let welcome = Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1"}}"#.utf8)
        let daemon = try await LoopbackDaemon(hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome)
        let host = PairedHost(key: hosts.hostKey.publicKey, name: "mac", boxKey: hosts.hostBox.publicKey,
                              discoveryKey: Self.key(1, 1), enrollment: 1_765_600_000_000)
        let connection = HostConnection(host: host, keys: hosts.device.deviceKeys)
        var tries = 0
        connection.hostChanged = {
            tries += 1
            return false
        }
        let endpoint = daemon.endpoint
        connection.connect = { host, keys, hello, _ throws(ConnectionError) in
            try await ChannelSession.connect(to: host, keys: keys, hello: hello, at: endpoint)
        }
        connection.start()
        defer { connection.stop() }
        // Only a cache: its failure is logged, and the channel stays.
        #expect(await eventually { connection.state == .online })
        #expect(tries == 1 && connection.host.lastAddress != nil)
        try await Task.sleep(for: .milliseconds(1500))
        #expect(daemon.count == 1 && !daemon.ended(0) && connection.state == .online)
    }

    @Test func aChannelMessageCantRollTheDiscoveryKeyBack() async throws {
        let hosts = FakeHosts()
        let connection = hosts.connection
        // A newer address and its key came by push.
        _ = connection.updateHost {
            $0.update(hostAddress: try! hosts.macAddress(gen: 2), discoveryKey: Self.key(2, 2),
                      device: hosts.device.signing.publicKey).changed
        }
        // A welcome written before it, with the older address and key.
        let older = connection.applyHostDetails(discoveryKey: Self.key(1, 1), push: try hosts.macAddress(gen: 1))
        #expect(older.0 == .ignored && !older.changed)
        #expect(connection.host.discoveryKey == Self.key(2, 2).key)
        // A key-only message from before it, read after (buffered, say): not kept either, and
        // nothing is left to repair once the channel is lost.
        let buffered = connection.applyHostDetails(discoveryKey: Self.key(1, 1), push: nil)
        #expect(!buffered.changed && connection.host.discoveryKey == Self.key(2, 2).key)
        // A newer key, alone or with an address of any generation, is kept.
        let current = connection.applyHostDetails(discoveryKey: Self.key(3, 3), push: nil)
        #expect(current.changed && connection.host.discoveryKey == Self.key(3, 3).key)
        let newer = connection.applyHostDetails(discoveryKey: Self.key(1, 1), push: try hosts.macAddress(gen: 3))
        #expect(newer.0 == .new(gen: 3) && newer.changed && connection.host.discoveryKey == Self.key(3, 3).key)
    }

    @Test func theSameAddressOverTheChannelKeepsTheNewestKey() throws {
        let hosts = FakeHosts()
        let connection = hosts.connection
        let address = try hosts.macAddress(gen: 2)
        _ = connection.applyHostDetails(discoveryKey: Self.key(2, 2), push: address)
        // The same address again, with the key of its issue, after the key was replaced.
        _ = connection.applyHostDetails(discoveryKey: Self.key(3, 3), push: nil)
        let same = connection.applyHostDetails(discoveryKey: Self.key(2, 2), push: address)
        #expect(same.0 == .same(gen: 2) && !same.changed)
        #expect(connection.host.discoveryKey == Self.key(3, 3).key && connection.host.discoveryEpoch == 3)
    }

    @Test func storedFilesLeaveBackupsAtStart() throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let file = directory.appending(path: "push.json")
        try JSONEncoder().encode(PushRegistration(env: "sandbox", topic: "com.example.denrei")).write(to: file)
        #expect(try file.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == false)
        _ = PushService(config: config, directory: directory)
        var reread = file
        reread.removeAllCachedResourceValues()
        #expect(try reread.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true)
    }

    @Test func anAnswerReachesItsPendingAttemptOnce() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let service = PushService(config: config, directory: directory)
        service.model = hosts
        let answers = try #require(hosts.internetAnswers)
        let attempt = Data(repeating: 9, count: 16)
        let events = try answers.open(host: hosts.hostKey.publicKey, mode: .device, attempt: attempt)
        let push = try hosts.sealedPush(FakeHosts.rtcReply(attempt: attempt))
        // In the foreground, both the remote notification and `willPresent` hand it on: it is
        // acted on once.
        let first = Task { await service.received(push) }
        let second = Task { await service.received(push) }
        let results = [await first.value, await second.value]
        #expect(results.filter { $0 == .newData }.count == 1 && results.contains(.noData))
        #expect(try await events.next() == .reply(.answer(FakeHosts.answerIce)))
        // The same push again later is a replay too.
        #expect(await service.received(push) == .noData)
        // One for an attempt that isn't pending is dropped.
        let other = try hosts.sealedPush(FakeHosts.rtcReply(attempt: Data(repeating: 8, count: 16)))
        #expect(await service.received(other) == .noData)
        // A rejection reaches it too.
        let reject = try hosts.sealedPush(FakeHosts.rtcReply(attempt: attempt, code: "busy"))
        #expect(await service.received(reject) == .newData)
        #expect(try await events.next() == .reply(.reject("busy")))
    }

    @Test func aPairingAnswerOpensWithTheKeyFromTheLink() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let service = PushService(config: config, directory: directory)
        service.model = hosts
        let answers = try #require(hosts.internetAnswers)
        // A Mac that isn't paired yet: only its pairing attempt's answer is taken.
        let mac = P256.Signing.PrivateKey()
        let attempt = Data(repeating: 5, count: 16)
        let push = try hosts.sealedPush(FakeHosts.rtcReply(attempt: attempt), from: mac)
        #expect(await service.received(push) == .noData)
        let events = try answers.open(host: mac.publicKey, mode: .pairing, attempt: attempt)
        let again = try hosts.sealedPush(FakeHosts.rtcReply(attempt: attempt), from: mac)
        #expect(await service.received(again) == .newData)
        #expect(try await events.next() == .reply(.answer(FakeHosts.answerIce)))
        // Signed by another key under that Mac's id: not opened.
        let forged = try hosts.sealedPush(FakeHosts.rtcReply(attempt: attempt), from: P256.Signing.PrivateKey())
        var tampered = forged
        tampered["denrei"] = ["v": 1, "f": KeyID(publicKey: mac.publicKey).text, "s": (forged["denrei"] as! [String: Any])["s"]!]
        #expect(await service.received(tampered) == .failed)
        // Anything else from it is ignored.
        let other = try hosts.sealedPush(
            ["t": .string("address.ack"), "id": .string(PushBody.randomID()), "expires": .integer(Int64(unixNow() + 60)),
             "slot": .string("ios"), "gen": .integer(1)], from: mac)
        #expect(await service.received(other) == .noData)
        answers.close(host: KeyID(publicKey: mac.publicKey), attempt: attempt)
    }

    @Test func ignoresPushesThatArentForIt() async {
        defer { try? FileManager.default.removeItem(at: directory) }
        var none = config
        none.gateway = nil
        let service = PushService(config: none, directory: directory)
        #expect(await service.received(["aps": ["content-available": 1]]) == .noData)
        // No gateway in this build: a challenge isn't answered.
        #expect(await service.received(challenge()) == .noData)
    }
}

/// Timing tests of `withDeadline`, one at a time: one holds the main actor, which would make
/// another's timer late.
@Suite(.serialized) @MainActor
struct DeadlineTests {
    @Test func theDeadlineCountsFromTheStart() async {
        let clock = ContinuousClock()
        let start = clock.now
        let result = await withDeadline(.seconds(1), fallback: 0) {
            // Holds the main actor for a second before it suspends, so the timer gets it late.
            let end = clock.now + .seconds(1)
            while clock.now < end {}
            try? await Task.sleep(for: .seconds(10))
            return 1
        }
        #expect(result == 0)
        #expect(clock.now - start < .milliseconds(1600), "not a second more after the work let go")
    }

    @Test func theDeadlineDoesntWaitForWorkThatIgnoresCancellation() async {
        let clock = ContinuousClock()
        let start = clock.now
        let result = await withDeadline(.milliseconds(100), fallback: 0) {
            // Blocks a thread off the main actor, and can't be cancelled.
            await Task.detached { _ = usleep(2_000_000) }.value
            return 1
        }
        #expect(result == 0)
        #expect(clock.now - start < .seconds(1))
    }

    @Test func workThatEndsPastTheDeadlineGetsTheFallback() async {
        let result = await withDeadline(.milliseconds(100), fallback: 0) {
            // Holds the main actor past the deadline, and ends before the timer gets it.
            let clock = ContinuousClock()
            let end = clock.now + .milliseconds(300)
            while clock.now < end {}
            return 1
        }
        #expect(result == 0)
    }

    @Test func backgroundWorkHasADeadline() async {
        let clock = ContinuousClock()
        let start = clock.now
        let result = await withDeadline(.milliseconds(100), fallback: 0) {
            try? await Task.sleep(for: .seconds(10))
            return 1
        }
        #expect(result == 0)
        #expect(clock.now - start < .seconds(5))
    }
}

/// A daemon on 127.0.0.1 for one paired device: on each channel it answers the handshake,
/// sends `welcome` once `hello` arrives, and keeps what the device sent.
nonisolated final class LoopbackDaemon: Sendable {
    struct Closed: Error {}
    /// An accepted connection. (`NWConnection` is thread-safe but not marked `Sendable`.)
    struct Accepted: @unchecked Sendable { let nw: NWConnection }

    private let listener: NWListener
    let port: NWEndpoint.Port
    let welcome: Data
    /// Per channel: the messages the device sent, and whether the channel has ended.
    final class Channels: Sendable {
        let list = Mutex<[(messages: [[String: JSONValue]], ended: Bool)]>([])
        /// `push.prefs` results still to send without the preferences stored.
        let barePrefs = Mutex(0)
        func withLock<R>(_ body: (inout [(messages: [[String: JSONValue]], ended: Bool)]) -> R) -> R {
            list.withLock { body(&$0) }
        }
    }
    let channels = Channels()

    /// What a command is answered with, in place of `ok`: nil for `ok`.
    typealias Answer = @Sendable ([String: JSONValue]) -> [String: JSONValue]?
    /// What is sent ahead of a command's result (events it caused).
    typealias Ahead = @Sendable ([String: JSONValue]) -> [Data]

    /// With `answering`, the daemon also sends `caught_up` after the welcome and answers
    /// every command `ok` (`push.prefs` with the preferences it was given) or as `answer`
    /// says, sending `replay` between the welcome and `caught_up` and `afterCaughtUp` right
    /// after `caught_up`.
    init(
        hostKey: P256.Signing.PrivateKey, device: P256.Signing.PublicKey, welcome: Data, answering: Bool = false,
        replay: [Data] = [], afterCaughtUp: [Data] = [], barePrefs: Int = 0, ahead: Ahead? = nil,
        answer: Answer? = nil, unpaired: Int64? = nil
    ) async throws {
        self.welcome = welcome
        channels.barePrefs.withLock { $0 = barePrefs }
        let params = NWParameters.tcp
        params.requiredLocalEndpoint = .hostPort(host: "127.0.0.1", port: .any)
        listener = try NWListener(using: params)
        let (ready, readyNow) = AsyncStream<Bool>.makeStream()
        let channels = channels
        listener.newConnectionHandler = { nw in
            let accepted = Accepted(nw: nw)
            Task {
                await Self.serve(
                    accepted, hostKey: hostKey, device: device, welcome: welcome, answering: answering,
                    replay: replay, afterCaughtUp: afterCaughtUp, ahead: ahead, answer: answer, unpaired: unpaired,
                    channels: channels)
            }
        }
        listener.stateUpdateHandler = { state in
            switch state {
            case .ready: readyNow.yield(true)
            case .failed: readyNow.yield(false)
            default: break
            }
        }
        listener.start(queue: DispatchQueue(label: "denrei.test.daemon"))
        var states = ready.makeAsyncIterator()
        guard await states.next() == true, let port = listener.port else { throw Closed() }
        self.port = port
    }

    deinit { listener.cancel() }

    var endpoint: NWEndpoint { .hostPort(host: "127.0.0.1", port: port) }

    private static func serve(
        _ accepted: Accepted, hostKey: P256.Signing.PrivateKey, device: P256.Signing.PublicKey, welcome: Data,
        answering: Bool, replay: [Data], afterCaughtUp: [Data], ahead: Ahead?, answer: Answer?, unpaired: Int64?,
        channels: Channels
    ) async {
        let nw = accepted.nw
        nw.start(queue: DispatchQueue(label: "denrei.test.daemon.connection"))
        let index = channels.withLock { $0.append((messages: [], ended: false)); return $0.count - 1 }
        defer {
            nw.cancel()
            channels.withLock { $0[index].ended = true }
        }
        do {
            let h = try HostHandshake.respond(hostKey: hostKey, m1: try await frame(nw))
            send(nw, h.m2)
            let channel = try h.finish(m3: try await frame(nw), check: .key(device))
            while true {
                guard let plain = try channel.open(try await frame(nw)), !plain.isEmpty,
                      let message = try? JSONDecoder().decode([String: JSONValue].self, from: plain)
                else { continue }
                channels.withLock { $0[index].messages.append(message) }
                // A revoked device's channel: `unpaired` in place of welcome, and nothing more.
                if message["t"] == .string("hello"), let unpaired {
                    send(nw, try channel.seal(Data(#"{"t":"unpaired","enrollment":\#(unpaired)}"#.utf8)))
                    continue
                }
                // The device unpaired itself: acknowledged, and the channel ends.
                if message["t"] == .string("unpaired") {
                    send(nw, try channel.seal(Data(#"{"t":"unpaired.ack","enrollment":1765600000000}"#.utf8)))
                    try? await Task.sleep(for: .milliseconds(50))
                    return
                }
                if message["t"] == .string("hello") {
                    send(nw, try channel.seal(welcome))
                    if answering {
                        for message in replay { send(nw, try channel.seal(message)) }
                        send(nw, try channel.seal(Data(#"{"t":"caught_up"}"#.utf8)))
                        for message in afterCaughtUp { send(nw, try channel.seal(message)) }
                    }
                }
                if answering, message["t"] == .string("cmd"), case .string(let id)? = message["id"] {
                    var result: [String: JSONValue] = ["t": .string("result"), "id": .string(id), "ok": .bool(true)]
                    if let fields = answer?(message) { result.merge(fields) { $1 } }
                    for event in ahead?(message) ?? [] { send(nw, try channel.seal(event)) }
                    if let prefs = message["prefs"] {
                        let bare = channels.barePrefs.withLock { n -> Bool in
                            guard n > 0 else { return false }
                            n -= 1
                            return true
                        }
                        if !bare { result["data"] = .object(["prefs": prefs]) }
                    }
                    send(nw, try channel.seal(JSONEncoder().encode(result)))
                }
            }
        } catch {}
    }

    private static func frame(_ nw: NWConnection) async throws -> Data {
        let header = try await read(nw, 4)
        let length = try LocalFrame.length(header: header)
        return length == 0 ? Data() : try await read(nw, length)
    }

    private static func read(_ nw: NWConnection, _ count: Int) async throws -> Data {
        try await withCheckedThrowingContinuation { k in
            nw.receive(minimumIncompleteLength: count, maximumLength: count) { data, _, _, error in
                if let error { k.resume(throwing: error) } else if let data, data.count == count {
                    k.resume(returning: data)
                } else {
                    k.resume(throwing: Closed())
                }
            }
        }
    }

    private static func send(_ nw: NWConnection, _ payload: Data) {
        nw.send(content: try? LocalFrame.encode(payload), completion: .idempotent)
    }

    /// The channels so far.
    var count: Int { channels.withLock { $0.count } }
    func ended(_ index: Int) -> Bool { channels.withLock { $0.count > index && $0[index].ended } }
    func commands(on index: Int, op: String) -> [[String: JSONValue]] {
        channels.withLock { $0.count > index ? $0[index].messages : [] }.filter { $0["op"] == .string(op) }
    }
    func acks(on index: Int) -> [[String: JSONValue]] {
        channels.withLock { $0.count > index ? $0[index].messages : [] }.filter { $0["op"] == .string("address.ack") }
    }
}

/// Waits until `condition` holds, for up to `limit`.
@MainActor
func eventually(_ limit: Duration = .seconds(10), _ condition: () -> Bool) async -> Bool {
    let end = ContinuousClock.now + limit
    while !condition() {
        if ContinuousClock.now >= end { return false }
        try? await Task.sleep(for: .milliseconds(20))
    }
    return true
}
