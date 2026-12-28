import CryptoKit
import DenreiKit
import Foundation
import Testing
@testable import Denrei

/// Unpairing reaches the other side (docs/spec/06-security.md#unpairing): the device core tells a
/// Mac forgotten here, and the app keeps what it takes to until the core says that it is over; a
/// Mac that removed this device is taken at its word only for the enrollment held.
@MainActor
struct UnpairingTests {
    let directory = URL.temporaryDirectory.appending(path: "unpair-\(UUID().uuidString)")
    let secrets = MemorySecrets()
    /// The locators' Keychain, as the app finds it at its next start.
    let locators = MemorySecrets()

    private func app(_ device: SoftwareDeviceKeys = SoftwareDeviceKeys(), open: @escaping AppModel.Open) -> AppModel {
        AppModel(
            store: HostStore(url: directory.appending(path: "hosts.json"), secrets: locators),
            outbox: Outbox(url: directory.appending(path: "outbox.json")), unpairings: Unpairings(secrets: secrets),
            identity: { device.deviceKeys }, open: open)
    }

    /// The app over a device core that only keeps what it is told.
    private func appWithoutMacs() -> (AppModel, FakeDevice) {
        var device: FakeDevice?
        let model = app { _, hosts, _ in
            device = FakeDevice(hosts: hosts)
            return device
        }
        return (model, device!)
    }

    private func mac(_ key: P256.Signing.PrivateKey = .init(), address: String = "127.0.0.1:9") -> PairedHost {
        PairedHost(key: key.publicKey, name: "mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey, discoveryKey: nil,
                   lastAddress: address, enrollment: 1_765_600_000_000)
    }

    /// ...with one Mac paired.
    private func appWithAMac() throws -> (AppModel, PairedHost, FakeDevice) {
        let (model, device) = appWithoutMacs(), host = mac()
        try model.add(host)
        return (model, host, device)
    }

    /// The app over the device core, with one Mac paired, which is found at `daemon`.
    private func appWithAMac(
        _ hostKey: P256.Signing.PrivateKey, _ device: SoftwareDeviceKeys, at daemon: LoopbackDaemon
    ) throws -> (AppModel, HostConnection) {
        let model = app(device) { Device(keys: $0, hosts: $1, gateway: nil, events: $2) }
        let host = mac(hostKey, address: daemon.address)
        try model.add(host)
        return (model, try #require(model.host(host.id.text)))
    }

    private func untold(_ model: AppModel, _ host: PairedHost, _ how: String, enrollment: Int64 = 1_765_600_000_000) {
        model.heard(link: 0, host: host.id.text, kind: "untold", json: Data(#"{"how":"\#(how)","enrollment":\#(enrollment)}"#.utf8))
    }

    private static let welcome = Data(
        #"{"t":"welcome","clock":1,"sessions":[],"host":{"name":"mac","version":"1","enrollment":1765600000000}}"#.utf8)

    @Test(arguments: ["told", "gone", "unreachable"])
    func aForgottenMacIsKeptUntilTheCoreNeedNotTellIt(how: String) throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, host, device) = try appWithAMac()
        model.remove(try #require(model.host(host.id.text)))
        #expect(model.hosts.isEmpty && model.unpairing == [PendingUnpairing(id: host.id.text, name: "mac")])
        #expect(device.told("remove").map { $0["tell"] } == [.bool(true)])
        // With what finds it.
        #expect(model.unpairings.record(for: host.id.text)?.host.lastAddress == "127.0.0.1:9")
        // Of an earlier pairing: not this one.
        untold(model, host, how, enrollment: 7)
        #expect(model.unpairings.record(for: host.id.text) != nil)
        untold(model, host, how)
        #expect(model.unpairing.isEmpty && secrets.items[Unpairings.account] == nil)
    }

    @Test func aForgetCutShortBeforeTheListWasSavedLeavesTheMacListedAndNotTold() throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (_, host, _) = try appWithAMac()
        // The record was stored, and the app ended before the list without the Mac was saved.
        #expect(Unpairings(secrets: secrets).tell(host))
        let (next, device) = appWithoutMacs()
        #expect(next.host(host.id.text) != nil && next.unpairing.isEmpty)
        #expect(Unpairings(secrets: secrets).all.isEmpty && device.told("unpair").isEmpty)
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
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let device = SoftwareDeviceKeys(), hostKey = P256.Signing.PrivateKey()
        let daemon = try await LoopbackDaemon(
            hostKey: hostKey, device: device.signing.publicKey, welcome: Self.welcome, unpaired: 1_765_600_000_000)
        let (model, connection) = try appWithAMac(hostKey, device, at: daemon)
        connection.start()
        #expect(await eventually { model.hosts.isEmpty })
        #expect(model.notice?.contains("mac") == true && model.unpairings.all.isEmpty)
        // Not tried again.
        try await Task.sleep(for: .seconds(1))
        #expect(daemon.count == 1 && connection.state == .offline)
    }

    @Test func anUnpairedForAnotherEnrollmentLeavesThisOne() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let device = SoftwareDeviceKeys(), hostKey = P256.Signing.PrivateKey()
        let daemon = try await LoopbackDaemon(
            hostKey: hostKey, device: device.signing.publicKey, welcome: Self.welcome, unpaired: 7)
        let (model, connection) = try appWithAMac(hostKey, device, at: daemon)
        connection.start()
        #expect(await eventually { if case .failed = connection.state { true } else { false } })
        #expect(model.hosts.count == 1)
        // Nor does one the core said as it was paired again.
        model.heard(link: 0, host: connection.id, kind: "removed", json: Data(#"{"enrollment":7}"#.utf8))
        #expect(model.hosts.count == 1 && model.notice == nil)
        await connection.stop()?.value
    }

    @Test func aCleartextRefusalIsOnlyShownWithAWayToForget() throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, host, _) = try appWithAMac()
        let connection = try #require(model.host(host.id.text))
        connection.start()
        connection.link("failed", #""error":{"code":"aborted","why":"this device is not paired"}"#)
        #expect(connection.refused && model.hosts.count == 1)
    }

    @Test func forgettingAnOnlineMacTellsItOnTheChannel() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let device = SoftwareDeviceKeys(), hostKey = P256.Signing.PrivateKey()
        let daemon = try await LoopbackDaemon(hostKey: hostKey, device: device.signing.publicKey, welcome: Self.welcome)
        let (model, connection) = try appWithAMac(hostKey, device, at: daemon)
        connection.start()
        #expect(await eventually { connection.state == .online })
        model.remove(connection)
        // Gone from the list at once, and kept to tell the Mac until it acknowledges.
        #expect(model.hosts.isEmpty && connection.state == .offline)
        #expect(model.unpairings.record(for: connection.id) != nil)
        #expect(await eventually { model.unpairings.record(for: connection.id) == nil })
        #expect(daemon.messages(on: 0).contains { $0["t"] == .string("unpaired") })
    }

    @Test func aMacStillToBeToldIsToldAtTheNextStart() async throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let device = SoftwareDeviceKeys(), hostKey = P256.Signing.PrivateKey()
        let daemon = try await LoopbackDaemon(hostKey: hostKey, device: device.signing.publicKey, welcome: Self.welcome)
        #expect(Unpairings(secrets: secrets).tell(mac(hostKey, address: daemon.address)))
        var core: Device?
        let model = app(device) {
            core = Device(keys: $0, hosts: $1, gateway: nil, events: $2)
            return core
        }
        // Only while the app is in the foreground.
        try await Task.sleep(for: .milliseconds(200))
        #expect(daemon.count == 0 && model.unpairings.all.count == 1)
        core?.call("foreground", ["on": true])
        #expect(await eventually { model.unpairings.all.isEmpty })
        #expect(daemon.messages(on: 0).contains { $0["t"] == .string("unpaired") })
        #expect(secrets.items[Unpairings.account] == nil && model.unpairing.isEmpty)
    }

    @Test func aMacPairedButNotKeptIsUnpairedAndPairingAgainEndsThat() throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, kept, device) = try appWithAMac()
        let host = PairedHost(key: P256.Signing.PrivateKey().publicKey, name: "mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                              discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), enrollment: 1_765_600_000_000)
        model.unpairStray(host)
        #expect(model.unpairings.record(for: host.id.text) != nil)
        #expect(device.told("unpair").map { $0["record"] } == [host.inJSON])
        try model.add(host)
        #expect(model.unpairings.record(for: host.id.text) == nil)
        // One kept is never undone this way.
        model.unpairStray(host)
        model.unpairStray(kept)
        #expect(model.unpairings.all.isEmpty)
    }

    @Test func aMacPairedAgainMeanwhileIsNotUnpaired() throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, host, _) = try appWithAMac()
        model.remove(try #require(model.host(host.id.text)))
        try model.add(host)
        #expect(model.unpairings.all.isEmpty && model.unpairing.isEmpty)
        // What the core still says of the forgotten one changes nothing.
        untold(model, host, "gone")
        #expect(model.host(host.id.text) != nil)
        // Forgotten again, it is told again.
        model.remove(try #require(model.host(host.id.text)))
        #expect(model.unpairing.count == 1)
        untold(model, host, "told")
        #expect(model.unpairing.isEmpty)
    }

    @Test func stoppingDropsWhatWasKeptAndSaysWhatIsLeftToDo() throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, host, device) = try appWithAMac()
        model.remove(try #require(model.host(host.id.text)))
        #expect(model.unpairing.count == 1)
        model.stopUnpairing(host.id.text)
        #expect(device.told("stop_unpairing").count == 1)
        #expect(model.unpairing.isEmpty && secrets.items[Unpairings.account] == nil)
        #expect(model.notice?.contains("mac") == true)
    }

    @Test func anUnpairingPastItsTimeIsGivenUp() throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        #expect(Unpairings(secrets: secrets).put(Unpairing(host: mac(), now: unixNow() - Unpairing.lifetime - 1)))
        let (model, device) = appWithoutMacs()
        #expect(model.unpairings.all.isEmpty && device.told("unpair").isEmpty)
    }

    @Test func aStrayAnswerOfAnEarlierPairingLeavesALaterForgetAlone() throws {
        let directory = directory
        defer { try? FileManager.default.removeItem(at: directory) }
        let (model, host, _) = try appWithAMac()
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
        let (model, _, _) = try appWithAMac()
        let mine = PairedHost(key: P256.Signing.PrivateKey().publicKey, name: "Studio Mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                              discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), enrollment: 1)
        try model.add(mine)
        // Before Words match, from `pair.host`: the id the link pins and the name given.
        let stranger = KeyID(publicKey: P256.Signing.PrivateKey().publicKey).text
        #expect(model.namesake(id: stranger, name: "studio mac")?.id == mine.id.text)
        #expect(model.namesake(id: mine.id.text, name: "Studio Mac") == nil)
    }
}
