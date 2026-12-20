import CryptoKit
import DenreiKit
import Foundation
import Testing
@testable import Denrei

/// Unpairing reaches the other side (docs/spec/06-security.md#unpairing): a Mac forgotten
/// here is told until it acknowledges, through the relay or on the local network, and a Mac
/// that removed this device is taken at its word only when it says so with its key and for
/// the enrollment held.
@MainActor
struct UnpairingTests {
    let directory = URL.temporaryDirectory.appending(path: "unpair-\(UUID().uuidString)")
    let secrets = MemorySecrets()

    /// An app without a gateway, with one Mac paired (not connected), found at `endpoint`
    /// when it is to be told of an unpairing.
    func appWithAMac(
        _ hostKey: P256.Signing.PrivateKey, device: SoftwareDeviceKeys, findable: Bool = true, grant: Bool = false
    ) throws -> (AppModel, PairedHost) {
        let keys = device.deviceKeys
        let model = AppModel(
            store: HostStore(url: directory.appending(path: "hosts.json"), secrets: MemorySecrets()),
            outbox: Outbox(url: directory.appending(path: "outbox.json")), unpairings: Unpairings(secrets: secrets),
            relay: nil, identity: { keys })
        var host = PairedHost(key: hostKey.publicKey, name: "mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                              discoveryKey: findable ? DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1) : nil,
                              lastAddress: findable ? "127.0.0.1:9" : nil, enrollment: 1_765_600_000_000)
        if grant {
            let given = host.update(
                grant: try FakeHosts.grant(host: hostKey, sender: device.signing.publicKey, expires: unixNow() + 86_400),
                device: device.signing.publicKey)
            #expect(given)
        }
        try model.add(host)
        return (model, host)
    }

    @Test func aForgottenMacIsToldThroughTheRelayFirst() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, host) = try appWithAMac(P256.Signing.PrivateKey(), device: SoftwareDeviceKeys(), grant: true)
        model.remove(try #require(model.host(host.id.text)))
        #expect(model.unpairing == [PendingUnpairing(id: host.id.text, name: "mac")])
        var relayed = 0
        var local = 0
        model.unpairDelivery.relay = { told, _ throws(ConnectionError) in
            #expect(told.id == host.id && told.enrollment == 1_765_600_000_000)
            relayed += 1
            return .acknowledged
        }
        model.unpairDelivery.local = { _, _, _ throws(ConnectionError) in
            local += 1
            throw .notFound
        }
        model.unpairDelivery.start()
        defer { model.unpairDelivery.stop() }
        #expect(await eventually { model.unpairings.record(for: host.id.text) == nil })
        #expect(relayed == 1 && local == 0)
        #expect(secrets.items[Unpairings.account] == nil)
        #expect(model.unpairing.isEmpty)
    }

    @Test func aRelayThatFailsWaitsItsBackoffAndTheLocalNetworkIsTried() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, host) = try appWithAMac(P256.Signing.PrivateKey(), device: SoftwareDeviceKeys(), grant: true)
        model.remove(try #require(model.host(host.id.text)))
        var relayed = 0
        var local = 0
        model.unpairDelivery.relay = { _, _ throws(ConnectionError) in
            relayed += 1
            throw .relay(.offline)
        }
        model.unpairDelivery.local = { _, _, _ throws(ConnectionError) in
            local += 1
            throw .notFound
        }
        model.unpairDelivery.start()
        defer { model.unpairDelivery.stop() }
        #expect(await eventually { local == 1 })
        #expect(relayed == 1)
        let record = try #require(model.unpairings.record(for: host.id.text))
        #expect(record.attempts == 1 && record.next >= unixNow() + 50)
        // Poked again (the network changed): the local network is tried, the relay not yet.
        model.unpairDelivery.poke()
        #expect(await eventually { local == 2 })
        #expect(relayed == 1)
    }

    @Test func aForgetCutShortBeforeTheListWasSavedLeavesTheMacListedAndNotTold() throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let device = SoftwareDeviceKeys()
        let hosts = MemorySecrets()
        let store = HostStore(url: directory.appending(path: "hosts.json"), secrets: hosts)
        let first = AppModel(
            store: store, outbox: Outbox(url: directory.appending(path: "outbox.json")),
            unpairings: Unpairings(secrets: secrets), relay: nil, identity: { device.deviceKeys })
        let host = PairedHost(key: P256.Signing.PrivateKey().publicKey, name: "mac",
                              boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                              discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1),
                              lastAddress: "127.0.0.1:9", enrollment: 1_765_600_000_000)
        try first.add(host)
        // The record was stored, and the app ended before the list without the Mac was saved.
        #expect(Unpairings(secrets: secrets).tell(host))

        let next = AppModel(
            store: store, outbox: Outbox(url: directory.appending(path: "outbox.json")),
            unpairings: Unpairings(secrets: secrets), relay: nil, identity: { device.deviceKeys })
        #expect(next.host(host.id.text) != nil)
        #expect(next.unpairing.isEmpty)
        #expect(Unpairings(secrets: secrets).all.isEmpty)
    }

    @Test func aMacThatSaysItRemovedThisDeviceAlreadySettlesIt() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, host) = try appWithAMac(P256.Signing.PrivateKey(), device: SoftwareDeviceKeys(), findable: false, grant: true)
        model.remove(try #require(model.host(host.id.text)))
        model.unpairDelivery.relay = { _, _ throws(ConnectionError) in .gone }
        model.unpairDelivery.start()
        defer { model.unpairDelivery.stop() }
        #expect(await eventually { model.unpairings.record(for: host.id.text) == nil })
    }

    @Test func withoutAGrantOnlyTheLocalNetworkIsTried() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, host) = try appWithAMac(P256.Signing.PrivateKey(), device: SoftwareDeviceKeys())
        model.remove(try #require(model.host(host.id.text)))
        var relayed = 0
        model.unpairDelivery.relay = { _, _ throws(ConnectionError) in
            relayed += 1
            return .acknowledged
        }
        model.unpairDelivery.local = { _, _, _ throws(ConnectionError) in .acknowledged }
        model.unpairDelivery.start()
        defer { model.unpairDelivery.stop() }
        #expect(await eventually { model.unpairings.record(for: host.id.text) == nil })
        #expect(relayed == 0)
    }

    @Test func aMacThatCantBeFoundNorReachedIsDropped() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, host) = try appWithAMac(P256.Signing.PrivateKey(), device: SoftwareDeviceKeys(), findable: false)
        model.remove(try #require(model.host(host.id.text)))
        var tries = 0
        model.unpairDelivery.local = { _, _, _ throws(ConnectionError) in
            tries += 1
            return .acknowledged
        }
        model.unpairDelivery.start()
        defer { model.unpairDelivery.stop() }
        #expect(await eventually { model.unpairings.all.isEmpty })
        #expect(tries == 0)
    }

    @Test func anOlderRecordReadsAndOneThatWasToldDoesnt() throws {
        let host = FakeHosts().connection.host
        let telling = try JSONEncoder().encode(Unpairing(host: host))
        var object = try #require(try JSONSerialization.jsonObject(with: telling) as? [String: Any])
        object["kind"] = "told"
        let told = try JSONSerialization.data(withJSONObject: object)
        object["kind"] = "telling"
        object["expires"] = nil
        let endless = try JSONSerialization.data(withJSONObject: object)
        secrets.items[Unpairings.account] = Data("[".utf8) + telling + Data(",".utf8) + told + Data(",".utf8) + endless + Data("]".utf8)
        let store = Unpairings(secrets: secrets)
        // Both of the host's telling records read; the told one doesn't.
        #expect(store.all.count == 1)
        #expect(store.record(for: host.id.text)?.host.enrollment == 1_765_600_000_000)
    }

    @Test func unpairingsSurviveAKeychainThatCantBeReadYet() throws {
        let secrets = MemorySecrets()
        secrets.refusingReads = true
        let store = Unpairings(secrets: secrets)
        let host = FakeHosts().connection.host
        #expect(!store.put(Unpairing(host: host)))
        #expect(store.record(for: host.id.text) != nil)
        // Once it can be read, what was there and what was made meanwhile are both kept.
        let other = PairedHost(key: P256.Signing.PrivateKey().publicKey, name: "other", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                               discoveryKey: nil, enrollment: 2)
        secrets.items[Unpairings.account] = try JSONEncoder().encode([Unpairing(host: other)])
        secrets.refusingReads = false
        #expect(Set(store.all.map(\.id)) == [host.id.text, other.id.text])
        let read = try JSONDecoder().decode([Unpairing].self, from: try #require(secrets.items[Unpairings.account]))
        #expect(read.count == 2)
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
        var removed = 0
        connection.removedByHost = { removed += 1 }
        connection.start()
        defer { connection.stop() }
        #expect(await eventually { removed == 1 })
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
        connection.removedByHost = { removed += 1 }
        connection.start()
        defer { connection.stop() }
        #expect(await eventually { if case .failed = connection.state { true } else { false } })
        #expect(removed == 0)
    }

    @Test func anInternetAttemptRejectedAsRevokedDropsTheMac() async throws {
        let hosts = FakeHosts()
        let connection = hosts.connection
        connection.connect = { _, _, _, _ throws(ConnectionError) in throw .unpaired(enrollment: nil) }
        var removed = 0
        connection.removedByHost = { removed += 1 }
        connection.start()
        defer { connection.stop() }
        #expect(await eventually { removed == 1 })
    }

    @Test func aCleartextRefusalIsOnlyShownWithAWayToForget() async throws {
        let hosts = FakeHosts()
        let connection = hosts.connection
        connection.connect = { _, _, _, _ throws(ConnectionError) in throw .channel(.aborted("this device is not paired")) }
        var removed = 0
        connection.removedByHost = { removed += 1 }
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
        let (model, host) = try appWithAMac(hostKey, device: device)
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
        #expect(model.unpairings.record(for: host.id.text) != nil)
        #expect(await eventually { model.unpairings.record(for: host.id.text) == nil })
        #expect(daemon.messages(on: 0).contains { $0["t"] == .string("unpaired") })
        #expect(await eventually { connection.state == .offline })
    }

    @Test func aMacPairedButNotKeptIsUnpairedAndPairingAgainEndsThat() throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, kept) = try appWithAMac(P256.Signing.PrivateKey(), device: SoftwareDeviceKeys())
        let host = PairedHost(key: P256.Signing.PrivateKey().publicKey, name: "mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                              discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), enrollment: 1_765_600_000_000)
        model.unpairStray(host)
        #expect(model.unpairings.record(for: host.id.text) != nil)
        try model.add(host)
        #expect(model.unpairings.record(for: host.id.text) == nil)
        // One kept is never undone this way.
        model.unpairStray(host)
        model.unpairStray(kept)
        #expect(model.unpairings.all.isEmpty)
    }

    @Test func aMacForgottenWhileUnreachableIsToldOnTheLocalNetworkLater() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let device = SoftwareDeviceKeys()
        let hostKey = P256.Signing.PrivateKey()
        let (model, host) = try appWithAMac(hostKey, device: device)
        // Forgotten while the Mac can't be reached, and with no grant for the relay: gone
        // from the list, and kept with what finds the Mac.
        model.remove(try #require(model.host(host.id.text)))
        #expect(model.hosts.isEmpty)
        let record = try #require(model.unpairings.record(for: host.id.text))
        #expect(record.host.discoveryKey != nil && record.host.lastAddress == "127.0.0.1:9")
        #expect(record.findable())
        #expect(model.unpairing == [PendingUnpairing(id: host.id.text, name: "mac")])

        // Not found at first: kept, and tried again.
        let welcome = Data(#"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1","enrollment":1765600000000}}"#.utf8)
        let daemon = try await LoopbackDaemon(hostKey: hostKey, device: device.signing.publicKey, welcome: welcome)
        let endpoint = daemon.endpoint
        var reachable = false
        var tries = 0
        model.unpairDelivery.local = { host, keys, still throws(ConnectionError) in
            tries += 1
            guard reachable else { throw .notFound }
            return try await UnpairChannel.send(to: host, keys: keys, app: .init(version: "test"), at: endpoint, still: still)
        }
        model.unpairDelivery.start()
        defer { model.unpairDelivery.stop() }
        #expect(await eventually { tries == 1 })
        #expect(model.unpairings.record(for: host.id.text) != nil)
        // The Mac is back (the network changed, say): told, and what was kept for it goes.
        reachable = true
        model.unpairDelivery.poke()
        #expect(await eventually { model.unpairings.record(for: host.id.text) == nil })
        #expect(daemon.messages(on: 0).contains { $0["t"] == .string("unpaired") })
        #expect(secrets.items[Unpairings.account] == nil)
        #expect(model.unpairing.isEmpty)
    }

    @Test func aMacPairedAgainMeanwhileIsNotUnpaired() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let device = SoftwareDeviceKeys()
        let (model, host) = try appWithAMac(P256.Signing.PrivateKey(), device: device)
        model.remove(try #require(model.host(host.id.text)))
        var asked: Bool?
        model.unpairDelivery.local = { _, _, still throws(ConnectionError) in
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
        #expect(model.unpairings.record(for: host.id.text) == nil)
    }

    @Test func stoppingDropsWhatWasKeptAndSaysWhatIsLeftToDo() throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, host) = try appWithAMac(P256.Signing.PrivateKey(), device: SoftwareDeviceKeys())
        model.remove(try #require(model.host(host.id.text)))
        #expect(model.unpairing.count == 1)
        model.stopUnpairing(host.id.text)
        #expect(model.unpairings.record(for: host.id.text) == nil)
        #expect(secrets.items[Unpairings.account] == nil)
        #expect(model.unpairing.isEmpty)
        #expect(model.notice?.contains("mac") == true)
    }

    @Test func anUnpairingPastItsTimeIsNotTriedOnTheLocalNetwork() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let device = SoftwareDeviceKeys()
        let (model, host) = try appWithAMac(P256.Signing.PrivateKey(), device: device)
        model.remove(try #require(model.host(host.id.text)))
        model.unpairings.put(Unpairing(host: host, now: unixNow() - Unpairing.lifetime - 1))
        var tries = 0
        model.unpairDelivery.local = { _, _, _ throws(ConnectionError) in
            tries += 1
            return .acknowledged
        }
        model.unpairDelivery.start()
        defer { model.unpairDelivery.stop() }
        #expect(await eventually { model.unpairings.record(for: host.id.text) == nil })
        #expect(tries == 0)
    }

    @Test func anUnpairingLeftWaitingForAChannelBeforeARestartIsTried() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, host) = try appWithAMac(P256.Signing.PrivateKey(), device: SoftwareDeviceKeys())
        // Forgotten online: held while the channel open at Forget tries.
        model.remove(try #require(model.host(host.id.text)))
        var tries = 0
        model.unpairDelivery.local = { _, _, _ throws(ConnectionError) in
            tries += 1
            return .acknowledged
        }
        model.unpairDelivery.hold(host.id.text)
        model.unpairDelivery.start()
        defer { model.unpairDelivery.stop() }
        try await Task.sleep(for: .milliseconds(200))
        #expect(tries == 0, "not while the channel tries")
        model.unpairDelivery.release(host.id.text)
        #expect(await eventually { model.unpairings.record(for: host.id.text) == nil })
        #expect(tries == 1)
    }

    @Test func aStrayAnswerOfAnEarlierPairingLeavesALaterForgetAlone() throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, host) = try appWithAMac(P256.Signing.PrivateKey(), device: SoftwareDeviceKeys())
        model.remove(try #require(model.host(host.id.text)))
        // A `paired` that crossed an earlier cancel, of an enrollment before this one.
        let earlier = PairedHost(key: host.key, name: "mac", boxKey: host.boxKey,
                                 discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1),
                                 enrollment: 1_765_500_000_000)
        model.unpairStray(earlier)
        #expect(model.unpairings.record(for: host.id.text)?.host.enrollment == 1_765_600_000_000)
    }

    @Test func theNamesakeWarningNeedsOnlyTheNameTheMacGaveWithTheWords() throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, _) = try appWithAMac(P256.Signing.PrivateKey(), device: SoftwareDeviceKeys())
        let mine = PairedHost(key: P256.Signing.PrivateKey().publicKey, name: "Studio Mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                              discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), enrollment: 1)
        try model.add(mine)
        // Before Words match, from `pair.host`: the id the link pins and the name given.
        let stranger = KeyID(publicKey: P256.Signing.PrivateKey().publicKey).text
        #expect(model.namesake(id: stranger, name: "studio mac")?.id == mine.id.text)
        #expect(model.namesake(id: mine.id.text, name: "Studio Mac") == nil)
    }
}
