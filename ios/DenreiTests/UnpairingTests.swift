import CryptoKit
import DenreiKit
import Foundation
import Testing
@testable import Denrei

extension LoopbackDaemon {
    /// What the device sent on channel `index`.
    func messages(on index: Int) -> [[String: JSONValue]] {
        channels.withLock { $0.count > index ? $0[index].messages : [] }
    }
}

/// Unpairing reaches the other side (docs/spec/06-security.md#unpairing): a Mac forgotten
/// here is told until it acknowledges, and a Mac that removed this device is taken at its word
/// only when it says so with its key and for the enrollment held.
@MainActor
struct UnpairingTests {
    let directory = URL.temporaryDirectory.appending(path: "unpair-\(UUID().uuidString)")
    let config = PushConfig(env: "sandbox", topic: "com.example.denrei", gateway: "https://gateway.example.test")
    let secrets = MemorySecrets()

    /// A bound service whose unpairings are kept in memory.
    func bound(_ hosts: FakeHosts) async -> (PushService, FakePushGateway) {
        let fake = FakePushGateway(store: directory, answer: PushServiceTests.gatewayAnswers())
        let service = PushService(config: config, directory: directory, send: fake.send, unpairings: Unpairings(secrets: secrets))
        service.model = hosts
        service.registered(token: Data(repeating: 0xAB, count: 32))
        await service.tick().value
        let challenge: [AnyHashable: Any] = [
            "aps": ["content-available": 1],
            "denrei": ["v": 1, "bind": ["c": Base64URL.encode(Data(count: 32)), "t": unixNow()]],
        ]
        #expect(await service.received(challenge) == .newData)
        return (service, fake)
    }

    func giveMacAddress(_ hosts: FakeHosts) throws {
        let address = try hosts.macAddress(gen: 1)
        #expect(hosts.connection.updateHost { $0.update(hostPush: address, device: hosts.device.signing.publicKey) != .ignored })
    }

    /// A sealed signaling message from the host, fresh.
    func signal(_ t: String, enrollment: Int64?) -> [String: JSONValue] {
        var message: [String: JSONValue] = [
            "t": .string(t), "id": .string(PushBody.randomID()), "expires": .integer(Int64(unixNow() + 300)),
        ]
        if let enrollment { message["enrollment"] = .integer(enrollment) }
        return message
    }

    func pushes(_ fake: FakePushGateway, after count: Int) -> [FakePushGateway.Sent] {
        fake.sent.withLock { Array($0[count...]) }.filter { $0.path == "/v1/push" }
    }

    @Test func aForgottenMacIsToldByPushUntilItAcknowledges() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, fake) = await bound(hosts)
        try giveMacAddress(hosts)
        await service.tick().value
        let address = try #require(service.registration.issued[hosts.connection.id]?.address)
        let host = hosts.connection.host
        // Forget: kept with this device's address for the Mac, and gone from the list.
        service.unpair(host)
        hosts.hosts = []
        var count = fake.sent.withLock { $0.count }
        await service.tick().value
        var sent = pushes(fake, after: count)
        try #require(sent.count == 1)
        let told = try hosts.opened(sent[0])
        #expect(told["t"] == .string("unpaired") && told["enrollment"] == .integer(1_765_600_000_000))
        #expect(told["reply"] == .object(["body": .string(address.body), "sig": .string(address.sig)]))
        #expect(service.registration.issued[host.id.text] == nil)
        // Not again before its backoff.
        count = fake.sent.withLock { $0.count }
        await service.tick().value
        #expect(pushes(fake, after: count).isEmpty)
        var record = try #require(service.unpairings.record(for: host.id.text))
        #expect(record.kind == .telling && record.attempts == 1 && record.next >= unixNow() + 50)
        // Due again: sent again.
        record.next = 0
        service.unpairings.put(record)
        await service.tick().value
        sent = pushes(fake, after: count)
        #expect(sent.count == 1)
        #expect(try hosts.opened(sent[0])["t"] == .string("unpaired"))

        // An acknowledgement of another enrollment settles nothing.
        #expect(await service.received(try hosts.sealedPush(signal("unpaired.ack", enrollment: 5))) == .noData)
        #expect(service.unpairings.record(for: host.id.text) != nil)
        // From another key: not even opened.
        #expect(await service.received(try hosts.sealedPush(signal("unpaired.ack", enrollment: 1_765_600_000_000), from: P256.Signing.PrivateKey())) != .newData)
        #expect(service.unpairings.record(for: host.id.text) != nil)
        // The Mac's, for this enrollment: done, and nothing more goes.
        let ack = try hosts.sealedPush(signal("unpaired.ack", enrollment: 1_765_600_000_000))
        #expect(await service.received(ack) == .newData)
        #expect(service.unpairings.record(for: host.id.text) == nil)
        #expect(secrets.items[Unpairings.account] == nil)
        // A replay of it does nothing.
        #expect(await service.received(ack) == .noData)
        count = fake.sent.withLock { $0.count }
        await service.tick().value
        #expect(pushes(fake, after: count).isEmpty)
    }

    @Test func aMacWhoseAddressIsGoneIsToldOnlyOnTheLocalNetwork() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, fake) = await bound(hosts)
        try giveMacAddress(hosts)
        service.unpair(hosts.connection.host)
        hosts.hosts = []
        fake.answer.withLock { $0 = { path, _ in path == "/v1/push" ? (410, #"{"error":"unregistered"}"#) : (200, "{}") } }
        await service.tick().value
        // Kept, with what finds the Mac on the local network, but no longer pushed.
        let record = try #require(service.unpairings.all.first)
        #expect(record.findable(now: unixNow()) && !record.reachable(device: hosts.device.signing.publicKey, now: unixNow()))
        #expect(record.host.discoveryKey != nil)
        var again = record
        again.next = 0
        service.unpairings.put(again)
        let count = fake.sent.withLock { $0.count }
        await service.tick().value
        #expect(pushes(fake, after: count).isEmpty)
        #expect(service.unpairings.all.count == 1)
    }

    @Test func aMacThatCantBeFoundNorPushedToIsDropped() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, fake) = await bound(hosts)
        try giveMacAddress(hosts)
        var host = hosts.connection.host
        host.restore(discoveryKey: nil, epoch: 0)
        host.lastAddress = nil
        service.unpair(host)
        hosts.hosts = []
        fake.answer.withLock { $0 = { path, _ in path == "/v1/push" ? (410, #"{"error":"unregistered"}"#) : (200, "{}") } }
        await service.tick().value
        #expect(service.unpairings.all.isEmpty)
    }

    @Test func anUnpairingPastItsTimeIsDropped() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, fake) = await bound(hosts)
        try giveMacAddress(hosts)
        let old = unixNow() - Unpairing.lifetime - 1
        service.unpairings.put(Unpairing(kind: .telling, host: hosts.connection.host, reply: nil, now: old))
        hosts.hosts = []
        let count = fake.sent.withLock { $0.count }
        await service.tick().value
        // Its push address still works, but it is no longer told.
        #expect(pushes(fake, after: count).isEmpty)
        #expect(service.unpairings.all.isEmpty)
    }

    @Test func aMacThatRemovedThisDeviceIsDroppedAcknowledgedAndAnsweredAgain() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, fake) = await bound(hosts)
        try giveMacAddress(hosts)
        let id = hosts.connection.id
        // For an earlier enrollment: this pairing stays.
        #expect(await service.received(try hosts.sealedPush(signal("unpaired", enrollment: 1))) == .noData)
        #expect(hosts.removed.isEmpty && hosts.host(id) != nil)
        // From another key: never acted on.
        _ = await service.received(try hosts.sealedPush(signal("unpaired", enrollment: 1_765_600_000_000), from: P256.Signing.PrivateKey()))
        #expect(hosts.removed.isEmpty)

        var count = fake.sent.withLock { $0.count }
        #expect(await service.received(try hosts.sealedPush(signal("unpaired", enrollment: 1_765_600_000_000))) == .newData)
        #expect(await eventually { hosts.removed == [id] })
        #expect(await eventually { pushes(fake, after: count).count == 1 })
        let ack = try hosts.opened(pushes(fake, after: count)[0])
        #expect(ack["t"] == .string("unpaired.ack") && ack["enrollment"] == .integer(1_765_600_000_000))
        // Kept to answer a repeat; nothing is sent to it otherwise.
        #expect(service.unpairings.record(for: id)?.kind == .told)
        count = fake.sent.withLock { $0.count }
        await service.tick().value
        #expect(pushes(fake, after: count).isEmpty)
        // The Mac didn't hear: it asks again, and is answered again.
        #expect(await service.received(try hosts.sealedPush(signal("unpaired", enrollment: 1_765_600_000_000))) == .newData)
        let again = pushes(fake, after: count)
        #expect(again.count == 1)
        #expect(try hosts.opened(again[0])["t"] == .string("unpaired.ack"))
    }

    @Test func aRemovalThatCantBeSavedIsNotAcknowledged() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        hosts.saves = false
        let (service, fake) = await bound(hosts)
        try giveMacAddress(hosts)
        let id = hosts.connection.id
        let count = fake.sent.withLock { $0.count }
        _ = await service.received(try hosts.sealedPush(signal("unpaired", enrollment: 1_765_600_000_000)))
        #expect(await eventually { hosts.removed == [id] })
        await service.tick().value
        // The Mac keeps telling it; the host comes back from what was saved, and goes then.
        #expect(pushes(fake, after: count).isEmpty)
        #expect(service.unpairings.record(for: id) == nil)
    }

    @Test func bothSidesUnpairingAtOnceSettles() async throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let hosts = FakeHosts()
        let (service, fake) = await bound(hosts)
        try giveMacAddress(hosts)
        let host = hosts.connection.host
        service.unpair(host)
        hosts.hosts = []
        // The Mac removed this device too: acknowledged, and this device stops telling it.
        let count = fake.sent.withLock { $0.count }
        #expect(await service.received(try hosts.sealedPush(signal("unpaired", enrollment: 1_765_600_000_000))) == .newData)
        #expect(service.unpairings.record(for: host.id.text)?.kind == .told)
        let sent = pushes(fake, after: count)
        #expect(try sent.map { try hosts.opened($0)["t"] }.contains(.string("unpaired.ack")))
    }

    @Test func unpairingsSurviveAKeychainThatCantBeReadYet() throws {
        let secrets = MemorySecrets()
        secrets.refusingReads = true
        let store = Unpairings(secrets: secrets)
        let host = FakeHosts().connection.host
        #expect(!store.put(Unpairing(kind: .telling, host: host, reply: nil)))
        #expect(store.record(for: host.id.text) != nil)
        // Once it can be read, what was there and what was made meanwhile are both kept.
        let other = PairedHost(key: P256.Signing.PrivateKey().publicKey, name: "other", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                               discoveryKey: nil, enrollment: 2)
        secrets.items[Unpairings.account] = try JSONEncoder().encode([Unpairing(kind: .told, host: other, reply: nil)])
        secrets.refusingReads = false
        #expect(Set(store.all.map(\.id)) == [host.id.text, other.id.text])
        let read = try JSONDecoder().decode([Unpairing].self, from: try #require(secrets.items[Unpairings.account]))
        #expect(read.count == 2)
        // What finds the Mac is kept only while it is to be told.
        #expect(store.record(for: host.id.text)?.host.discoveryKey != nil)
        #expect(store.record(for: other.id.text)?.host.discoveryKey == nil)
        var told = try #require(store.record(for: host.id.text))
        told.becameTold()
        #expect(told.host.discoveryKey == nil && told.host.lastAddress == nil && !told.findable(now: unixNow()))
    }

    @Test func aMacThatSaysOnTheChannelItRemovedThisDeviceIsDropped() async throws {
        let hosts = FakeHosts()
        let welcome = Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1"}}"#.utf8)
        let daemon = try await LoopbackDaemon(
            hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, unpaired: 1_765_600_000_000)
        let connection = hosts.connection
        let endpoint = daemon.endpoint
        connection.connect = { host, keys, hello, _ throws(ConnectionError) in
            try await ChannelSession.connect(to: host, keys: keys, hello: hello, at: endpoint)
        }
        var removed: [Bool] = []
        connection.removedByHost = { removed.append($0) }
        connection.start()
        defer { connection.stop() }
        #expect(await eventually { removed == [true] })
        // Acknowledged on the channel, for that enrollment.
        #expect(await eventually {
            daemon.messages(on: 0).contains { $0["t"] == .string("unpaired.ack") && $0["enrollment"] == .integer(1_765_600_000_000) }
        })
        // Not tried again.
        try await Task.sleep(for: .seconds(1))
        #expect(daemon.count == 1)
    }

    @Test func anUnpairedForAnotherEnrollmentOnTheChannelLeavesThisOne() async throws {
        let hosts = FakeHosts()
        let welcome = Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1"}}"#.utf8)
        let daemon = try await LoopbackDaemon(hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome, unpaired: 7)
        let connection = hosts.connection
        let endpoint = daemon.endpoint
        connection.connect = { host, keys, hello, _ throws(ConnectionError) in
            try await ChannelSession.connect(to: host, keys: keys, hello: hello, at: endpoint)
        }
        var removed = 0
        connection.removedByHost = { _ in removed += 1 }
        connection.start()
        defer { connection.stop() }
        #expect(await eventually { if case .failed = connection.state { true } else { false } })
        #expect(removed == 0)
        #expect(!daemon.messages(on: 0).contains { $0["t"] == .string("unpaired.ack") })
    }

    @Test func anInternetAttemptRejectedAsRevokedDropsTheMac() async throws {
        let hosts = FakeHosts()
        let connection = hosts.connection
        connection.connect = { _, _, _, _ throws(ConnectionError) in throw .unpaired(enrollment: nil) }
        var removed: [Bool] = []
        connection.removedByHost = { removed.append($0) }
        connection.start()
        defer { connection.stop() }
        // Answered by push: the attempt said nothing on a channel.
        #expect(await eventually { removed == [false] })
    }

    @Test func aCleartextRefusalIsOnlyShownWithAWayToForget() async throws {
        let hosts = FakeHosts()
        let connection = hosts.connection
        connection.connect = { _, _, _, _ throws(ConnectionError) in throw .channel(.aborted("this device is not paired")) }
        var removed = 0
        connection.removedByHost = { _ in removed += 1 }
        connection.start()
        defer { connection.stop() }
        #expect(await eventually { connection.refused })
        #expect(removed == 0)
    }

    @Test func forgettingAnOnlineMacTellsItOnTheChannel() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let device = SoftwareDeviceKeys()
        let hostKey = P256.Signing.PrivateKey()
        let push = PushService(
            config: PushConfig(env: "sandbox", topic: "com.example.denrei", gateway: nil), directory: directory,
            unpairings: Unpairings(secrets: secrets))
        let keys = device.deviceKeys
        let model = AppModel(push: push, store: HostStore(url: directory.appending(path: "hosts.json"), secrets: MemorySecrets()), identity: { keys })
        let host = PairedHost(key: hostKey.publicKey, name: "mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                              discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), enrollment: 1_765_600_000_000)
        try model.add(host)
        let welcome = Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1"}}"#.utf8)
        let daemon = try await LoopbackDaemon(hostKey: hostKey, device: device.signing.publicKey, welcome: welcome)
        let connection = try #require(model.host(host.id.text))
        let endpoint = daemon.endpoint
        connection.connect = { host, keys, hello, _ throws(ConnectionError) in
            try await ChannelSession.connect(to: host, keys: keys, hello: hello, at: endpoint)
        }
        connection.start()
        #expect(await eventually { connection.state == .online })
        model.remove(connection)
        // Gone from the list at once, and kept to tell the Mac until it acknowledges.
        #expect(model.hosts.isEmpty)
        #expect(push.unpairings.record(for: host.id.text)?.kind == .telling)
        #expect(await eventually { push.unpairings.record(for: host.id.text) == nil })
        #expect(daemon.messages(on: 0).contains { $0["t"] == .string("unpaired") })
        #expect(await eventually { connection.state == .offline })
    }

    @Test func aMacPairedButNotKeptIsUnpairedAndPairingAgainEndsThat() throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let device = SoftwareDeviceKeys()
        let push = PushService(
            config: PushConfig(env: "sandbox", topic: "com.example.denrei", gateway: nil), directory: directory,
            unpairings: Unpairings(secrets: secrets))
        let keys = device.deviceKeys
        let model = AppModel(push: push, store: HostStore(url: directory.appending(path: "hosts.json"), secrets: MemorySecrets()), identity: { keys })
        let host = PairedHost(key: P256.Signing.PrivateKey().publicKey, name: "mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                              discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), enrollment: 1_765_600_000_000)
        model.unpairStray(host)
        #expect(push.unpairings.record(for: host.id.text)?.kind == .telling)
        try model.add(host)
        #expect(push.unpairings.record(for: host.id.text) == nil)
        // One kept is never undone this way.
        model.unpairStray(host)
        #expect(push.unpairings.record(for: host.id.text) == nil)
    }

    /// An app without a gateway, with one Mac paired (not connected), found at `endpoint`
    /// when it is to be told of an unpairing.
    func appWithAMac(_ hostKey: P256.Signing.PrivateKey, device: SoftwareDeviceKeys) throws -> (AppModel, PushService, PairedHost) {
        let push = PushService(
            config: PushConfig(env: "sandbox", topic: "com.example.denrei", gateway: nil), directory: directory,
            unpairings: Unpairings(secrets: secrets))
        let keys = device.deviceKeys
        let model = AppModel(push: push, store: HostStore(url: directory.appending(path: "hosts.json"), secrets: MemorySecrets()), identity: { keys })
        let host = PairedHost(key: hostKey.publicKey, name: "mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                              discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1),
                              lastAddress: "127.0.0.1:9", enrollment: 1_765_600_000_000)
        try model.add(host)
        return (model, push, host)
    }

    @Test func aMacForgottenWhileUnreachableIsToldOnTheLocalNetworkLater() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let device = SoftwareDeviceKeys()
        let hostKey = P256.Signing.PrivateKey()
        let (model, push, host) = try appWithAMac(hostKey, device: device)
        // Forgotten while the Mac can't be reached, and no push reaches it: gone from the
        // list, and kept with what finds the Mac.
        model.remove(try #require(model.host(host.id.text)))
        #expect(model.hosts.isEmpty)
        let record = try #require(push.unpairings.record(for: host.id.text))
        #expect(record.kind == .telling && record.host.discoveryKey != nil && record.host.lastAddress == "127.0.0.1:9")
        #expect(record.findable(now: unixNow()))
        #expect(model.unpairing == [PendingUnpairing(id: host.id.text, name: "mac")])

        // Not found at first: kept, and tried again.
        let welcome = Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1","enrollment":1765600000000}}"#.utf8)
        let daemon = try await LoopbackDaemon(hostKey: hostKey, device: device.signing.publicKey, welcome: welcome)
        let endpoint = daemon.endpoint
        var reachable = false
        var tries = 0
        model.unpairDelivery.send = { host, keys, still throws(ConnectionError) in
            tries += 1
            guard reachable else { throw .notFound }
            return try await UnpairChannel.send(to: host, keys: keys, app: .init(version: "test"), at: endpoint, still: still)
        }
        model.unpairDelivery.start()
        defer { model.unpairDelivery.stop() }
        #expect(await eventually { tries == 1 })
        #expect(push.unpairings.record(for: host.id.text) != nil)
        // The Mac is back (the network changed, say): told, and what was kept for it goes.
        reachable = true
        model.unpairDelivery.poke()
        #expect(await eventually { push.unpairings.record(for: host.id.text) == nil })
        #expect(daemon.messages(on: 0).contains { $0["t"] == .string("unpaired") })
        #expect(secrets.items[Unpairings.account] == nil)
        #expect(model.unpairing.isEmpty)
    }

    @Test func aMacPairedAgainMeanwhileIsNotUnpaired() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let device = SoftwareDeviceKeys()
        let (model, push, host) = try appWithAMac(P256.Signing.PrivateKey(), device: device)
        model.remove(try #require(model.host(host.id.text)))
        var asked: Bool?
        model.unpairDelivery.send = { _, _, still throws(ConnectionError) in
            // Paired again as the channel opened: `unpaired` doesn't go.
            try? model.add(host)
            asked = await still()
            throw .closed
        }
        model.unpairDelivery.start()
        defer { model.unpairDelivery.stop() }
        #expect(await eventually { asked != nil })
        #expect(asked == false)
        #expect(model.host(host.id.text) != nil)
        #expect(push.unpairings.record(for: host.id.text) == nil)
    }

    @Test func stoppingDropsWhatWasKeptAndSaysWhatIsLeftToDo() throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, push, host) = try appWithAMac(P256.Signing.PrivateKey(), device: SoftwareDeviceKeys())
        model.remove(try #require(model.host(host.id.text)))
        #expect(model.unpairing.count == 1)
        model.stopUnpairing(host.id.text)
        #expect(push.unpairings.record(for: host.id.text) == nil)
        #expect(secrets.items[Unpairings.account] == nil)
        #expect(model.unpairing.isEmpty)
        #expect(model.removalNotice?.contains("mac") == true)
    }

    @Test func anUnpairingPastItsTimeIsNotTriedOnTheLocalNetwork() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let device = SoftwareDeviceKeys()
        let (model, push, host) = try appWithAMac(P256.Signing.PrivateKey(), device: device)
        model.remove(try #require(model.host(host.id.text)))
        push.unpairings.put(Unpairing(kind: .telling, host: host, reply: nil, now: unixNow() - Unpairing.lifetime - 1))
        var tries = 0
        model.unpairDelivery.send = { _, _, _ throws(ConnectionError) in
            tries += 1
            return .acknowledged
        }
        model.unpairDelivery.start()
        defer { model.unpairDelivery.stop() }
        #expect(await eventually { push.unpairings.record(for: host.id.text) == nil })
        #expect(tries == 0)
    }

    @Test func anUnpairingLeftWaitingForAChannelBeforeARestartIsTried() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, push, host) = try appWithAMac(P256.Signing.PrivateKey(), device: SoftwareDeviceKeys())
        // Forgotten online, and the app ended before the channel's try did: its push waits.
        model.remove(try #require(model.host(host.id.text)))
        var record = try #require(push.unpairings.record(for: host.id.text))
        record.next = unixNow() + PushService.channelWait
        push.unpairings.put(record)
        var tries = 0
        model.unpairDelivery.send = { _, _, _ throws(ConnectionError) in
            tries += 1
            return .acknowledged
        }
        model.unpairDelivery.hold(host.id.text)
        model.unpairDelivery.start()
        defer { model.unpairDelivery.stop() }
        try await Task.sleep(for: .milliseconds(200))
        #expect(tries == 0, "not while the channel tries")
        model.unpairDelivery.release(host.id.text)
        #expect(await eventually { push.unpairings.record(for: host.id.text) == nil })
        #expect(tries == 1)
    }

    @Test func aStrayAnswerOfAnEarlierPairingLeavesALaterForgetAlone() throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, push, host) = try appWithAMac(P256.Signing.PrivateKey(), device: SoftwareDeviceKeys())
        model.remove(try #require(model.host(host.id.text)))
        // A `paired` that crossed an earlier cancel, of an enrollment before this one.
        let earlier = PairedHost(key: host.key, name: "mac", boxKey: host.boxKey,
                                 discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1),
                                 enrollment: 1_765_500_000_000)
        model.unpairStray(earlier)
        #expect(push.unpairings.record(for: host.id.text)?.host.enrollment == 1_765_600_000_000)
    }

    @Test func aMacThatPairedThisDeviceAgainUnkeptGetsItsAddressesAgain() async throws {
        let hosts = FakeHosts()
        // The Mac's enrollment is a later one than the one stored.
        let welcome = Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1","enrollment":1765600000001}}"#.utf8)
        let daemon = try await LoopbackDaemon(hostKey: hosts.hostKey, device: hosts.device.signing.publicKey, welcome: welcome)
        let connection = hosts.connection
        let endpoint = daemon.endpoint
        connection.connect = { host, keys, hello, _ throws(ConnectionError) in
            try await ChannelSession.connect(to: host, keys: keys, hello: hello, at: endpoint)
        }
        var reenrolled = 0
        connection.reenrolled = { reenrolled += 1 }
        connection.start()
        defer { connection.stop() }
        #expect(await eventually { connection.state == .online })
        #expect(reenrolled == 1)
        #expect(connection.host.enrollment == 1_765_600_000_001)
    }

    @Test func theNamesakeWarningNeedsOnlyTheNameTheMacGaveWithTheWords() throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let device = SoftwareDeviceKeys()
        let push = PushService(
            config: PushConfig(env: "sandbox", topic: "com.example.denrei", gateway: nil), directory: directory,
            unpairings: Unpairings(secrets: secrets))
        let keys = device.deviceKeys
        let model = AppModel(push: push, store: HostStore(url: directory.appending(path: "hosts.json"), secrets: MemorySecrets()), identity: { keys })
        let mine = PairedHost(key: P256.Signing.PrivateKey().publicKey, name: "Studio Mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                              discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), enrollment: 1)
        try model.add(mine)
        // Before Words match, from `pair.host`: the id the link pins and the name given.
        let stranger = KeyID(publicKey: P256.Signing.PrivateKey().publicKey).text
        #expect(model.namesake(id: stranger, name: "studio mac")?.id == mine.id.text)
        #expect(model.namesake(id: mine.id.text, name: "Studio Mac") == nil)
    }
}
