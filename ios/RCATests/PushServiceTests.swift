import CryptoKit
import Foundation
import RCAKit
import Synchronization
import Testing
@testable import RCA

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
    /// Whether storing the host succeeds.
    var storing = true

    init() {
        let host = PairedHost(key: hostKey.publicKey, name: "mac", boxKey: hostBox.publicKey,
                              discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1))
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
    func deviceKeys() throws -> DeviceKeys { device.deviceKeys }
    func boxKey() throws -> P256.KeyAgreement.PrivateKey? { device.box }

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
    func macAddress(gen: UInt64) throws -> Signed {
        let binding = Self.binding(token: "ab", app: "mac", topic: "com.example.rca.mac", owner: hostKey.publicKey,
                                   issued: unixNow())
        return try Address.issue(owner: hostKey, binding: binding, sender: device.signing.publicKey, purpose: .peer,
                                 gen: gen, expires: unixNow() + 86_400)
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
        return ["aps": ["content-available": 1], "rca": ["v": 1, "f": connection.host.id.text, "s": Base64URL.encode(sealed)]]
    }

    /// Opens a push request the device sent to the host: the signaling message in it.
    func opened(_ sent: FakePushGateway.Sent) throws -> [String: JSONValue] {
        guard case .object(let request)? = sent.body["request"], case .string(let body)? = request["body"] else {
            throw RCAError.malformed("request")
        }
        let r = try JSONDecoder().decode([String: JSONValue].self, from: Base64URL.decode(body))
        guard case .string(let payload)? = r["payload"] else { throw RCAError.malformed("payload") }
        let plain = try Sealed.open(.command, hostID: connection.host.id, deviceID: device.deviceKeys.id,
                                    sender: device.signing.publicKey, recipient: hostBox, sealed: Base64URL.decode(payload))
        return try JSONDecoder().decode([String: JSONValue].self, from: plain)
    }
}

@MainActor
struct PushServiceTests {
    let directory = URL.temporaryDirectory.appending(path: "push-\(UUID().uuidString)")
    let config = PushConfig(env: "sandbox", topic: "com.example.rca", gateway: "https://gateway.example.test")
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
                let b = FakeHosts.binding(token: token, app: "ios", topic: "com.example.rca", owner: key,
                                          issued: issued ?? unixNow())
                return (200, #"{"binding":{"body":"\#(b.body)","sig":"\#(b.sig)"}}"#)
            case "/v1/bind": return (202, #"{"ok":true}"#)
            default: return (200, #"{"ok":true}"#)
            }
        }
    }

    func challenge() -> [AnyHashable: Any] {
        ["aps": ["content-available": 1], "rca": ["v": 1, "bind": ["c": Base64URL.encode(Data(count: 32)), "t": unixNow()]]]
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
        #expect(PushConfig.configured("https://rca-gateway.example.workers.dev") == "https://rca-gateway.example.workers.dev")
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
        #expect(service.pairingAddresses(hostKey: hosts.hostKey.publicKey, keys: hosts.device.deviceKeys).isEmpty)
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
        hosts.storing = false
        let push = try hosts.hostAddressPush(gen: 1, discoveryKey: Self.key(2, 2))
        let before = fake.paths.count
        #expect(await service.received(push) == .failed)
        #expect(fake.paths.count == before, "not acknowledged")
        // Over the channel too: nothing to acknowledge.
        let connection = hosts.connection
        let (update, changed) = connection.applyHostDetails(discoveryKey: nil, push: try hosts.macAddress(gen: 2))
        #expect(update == .new(gen: 2) && changed)
        #expect(connection.stored(update, changed: changed) == .ignored)
        hosts.storing = true
        #expect(connection.stored(update, changed: changed) == .new(gen: 2))
        #expect(connection.stored(.same(gen: 2), changed: false) == .same(gen: 2))
    }

    @Test func aWelcomeStatesTheKeyWhateverItsEpoch() throws {
        let hosts = FakeHosts()
        let connection = hosts.connection
        _ = connection.applyHostDetails(discoveryKey: Self.key(8, 8), push: nil)
        // The Mac's database was restored: its welcome has a lower epoch, and is taken.
        let welcome = connection.applyHostDetails(discoveryKey: Self.key(5, 5), push: nil, welcome: true)
        #expect(welcome.changed && connection.host.discoveryKey == Self.key(5, 5).key && connection.host.discoveryEpoch == 5)
        // A `host` message still needs a higher epoch.
        let older = connection.applyHostDetails(discoveryKey: Self.key(4, 4), push: nil)
        #expect(!older.changed && connection.host.discoveryEpoch == 5)
        // The address in a welcome still goes by its generation.
        _ = connection.applyHostDetails(discoveryKey: nil, push: try hosts.macAddress(gen: 3))
        let stale = connection.applyHostDetails(discoveryKey: Self.key(5, 5), push: try hosts.macAddress(gen: 2), welcome: true)
        #expect(stale.0 == .ignored && !stale.changed && connection.host.hostPushGen == 3)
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
        try JSONEncoder().encode(PushRegistration(env: "sandbox", topic: "com.example.rca")).write(to: file)
        #expect(try file.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == false)
        _ = PushService(config: config, directory: directory)
        var reread = file
        reread.removeAllCachedResourceValues()
        #expect(try reread.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true)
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
