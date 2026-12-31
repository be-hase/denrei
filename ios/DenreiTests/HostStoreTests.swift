import CryptoKit
import DenreiKit
import Foundation
import Testing
@testable import Denrei

/// Secrets in memory, whose writes and reads can be made to fail.
/// Used by one thread at a time.
nonisolated final class MemorySecrets: SecretStore, @unchecked Sendable {
    struct Refused: Error {}

    var items: [String: Data] = [:]
    var refusingWrites = false
    var refusingReads = false

    func read(_ account: String) throws -> Data? {
        if refusingReads { throw Refused() }
        return items[account]
    }

    func write(_ account: String, _ data: Data) throws {
        if refusingWrites { throw Refused() }
        items[account] = data
    }

    func delete(_ account: String) -> Bool {
        if refusingWrites { return false }
        items[account] = nil
        return true
    }
}

@MainActor
struct HostStoreTests {
    let secrets = MemorySecrets()
    let store: HostStore
    let url: URL

    init() {
        url = FileManager.default.temporaryDirectory
            .appending(path: "denrei-tests-\(UUID().uuidString)").appending(path: "hosts.json")
        store = HostStore(url: url, secrets: secrets)
    }

    func host(key: UInt8, address: String? = "192.0.2.1:7400") -> PairedHost {
        PairedHost(
            key: P256.Signing.PrivateKey().publicKey, name: "mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
            discoveryKey: DiscoveryKey(key: Data(repeating: key, count: 32), epoch: UInt64(key)), lastAddress: address, enrollment: 1_765_600_000_000)
    }

    var fileHoldsALocator: Bool {
        get throws {
            let text = try String(contentsOf: url, encoding: .utf8)
            return text.contains("discovery_key") || text.contains("discovery_epoch") || text.contains("last_address")
                || text.contains("addresses") || text.contains("grant")
        }
    }

    @Test func aStoredFileLeavesBackupsWithoutBeingLoaded() throws {
        let url = URL.temporaryDirectory.appending(path: "hosts-\(UUID().uuidString).json")
        defer { try? FileManager.default.removeItem(at: url) }
        try Data("[]".utf8).write(to: url)
        HostStore(url: url, secrets: MemorySecrets()).excludeFromBackup()
        var reread = url
        reread.removeAllCachedResourceValues()
        #expect(try reread.resourceValues(forKeys: [.isExcludedFromBackupKey]).isExcludedFromBackup == true)
    }

    @Test func theLocatorIsKeptOutOfTheFile() throws {
        let mac = host(key: 1)
        store.save([mac])
        #expect(try !fileHoldsALocator)
        #expect(secrets.items.count == 1)
        let loaded = try #require(store.load().first)
        #expect(loaded.id == mac.id && loaded.discoveryKey == mac.discoveryKey && loaded.lastAddress == mac.lastAddress)
        #expect(loaded.discoveryEpoch == 1)
    }

    @Test func theGrantIsKeptOutOfTheFile() throws {
        var mac = host(key: 1)
        let grant = Signed(body: "e30", sig: Base64URL.encode(Data(repeating: 9, count: 64)))
        mac.restore(grant: grant)
        store.save([mac])
        #expect(try !fileHoldsALocator)
        #expect(try #require(store.load().first).grant == grant)
    }

    /// A Mac's own addresses locate it as its last address does: in the Keychain, with a
    /// revision, and in the file only when the Keychain refuses them.
    @Test func theAddressesAreKeptWithTheLocator() throws {
        var mac = host(key: 1)
        _ = mac.update(addresses: ["192.168.1.20:7300", "[fd00::20]:7300"])
        store.save([mac])
        #expect(try !fileHoldsALocator)
        #expect(try #require(store.load().first).addresses == mac.addresses)

        _ = mac.update(addresses: ["192.168.1.21:7300"])
        secrets.refusingWrites = true
        store.save([mac])
        #expect(try fileHoldsALocator, "kept in the file rather than lost")
        secrets.refusingWrites = false
        #expect(try #require(store.load().first).addresses == ["192.168.1.21:7300"], "the newer copy wins")
        #expect(try !fileHoldsALocator)
    }

    @Test func aLocatorWithoutAnEpochReadsAsEpoch0() throws {
        let mac = host(key: 1)
        store.save([mac])
        let account = "host.\(mac.id.text).locator"
        let item = try #require(secrets.items[account])
        var locator = try #require(try JSONSerialization.jsonObject(with: item) as? [String: Any])
        #expect(locator["discovery_epoch"] as? Int == 1)
        locator["discovery_epoch"] = nil
        secrets.items[account] = try JSONSerialization.data(withJSONObject: locator)
        var loaded = try #require(store.load().first)
        #expect(loaded.discoveryKey == mac.discoveryKey && loaded.discoveryEpoch == 0)
        // The epoch of the key that replaces it is stored.
        loaded.restore(discoveryKey: Data(repeating: 5, count: 32), epoch: 1)
        store.save([loaded])
        #expect(try #require(store.load().first).discoveryEpoch == 1)
    }

    @Test func savingSucceedsOnlyWithTheFileWritten() throws {
        let mac = host(key: 1)
        #expect(store.save([mac]))
        // The Keychain refuses it, but the file keeps it.
        secrets.refusingWrites = true
        #expect(store.save([mac]))
        // Neither can keep it.
        try FileManager.default.removeItem(at: url)
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        #expect(!store.save([mac]))
        // A new host whose locator reached only the Keychain: the file doesn't list it.
        secrets.refusingWrites = false
        let other = host(key: 2)
        #expect(!store.save([mac, other]))
    }

    @Test func aSaveThatFailsPutsTheKeychainBack() throws {
        var mac = host(key: 1)
        #expect(store.save([mac]))
        let account = "host.\(mac.id.text).locator"
        let before = secrets.items[account]
        // A new key, and a new host: their items are written, then the file can't be.
        mac.restore(discoveryKey: Data(repeating: 2, count: 32), epoch: 2)
        let other = host(key: 3)
        try FileManager.default.removeItem(at: url)
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        #expect(!store.save([mac, other]))
        #expect(secrets.items[account] == before, "back to what it held")
        #expect(secrets.items["host.\(other.id.text).locator"] == nil, "none before, none now")
    }

    @Test func aLocatorTheKeychainRefusedWinsAtTheNextStart() throws {
        var mac = host(key: 1)
        store.save([mac])
        // The Mac's key changes and it moves, but the Keychain refuses the update.
        mac.restore(discoveryKey: Data(repeating: 2, count: 32), epoch: 2)
        mac.lastAddress = "192.0.2.9:7400"
        secrets.refusingWrites = true
        store.save([mac])
        #expect(try fileHoldsALocator, "kept in the file rather than lost")
        // Still refused at the next start: the file's copy is used, and stays.
        var loaded = try #require(store.load().first)
        #expect(loaded.discoveryKey == mac.discoveryKey && loaded.lastAddress == mac.lastAddress)
        #expect(try fileHoldsALocator)
        // Accepted later: moved to the Keychain, then out of the file.
        secrets.refusingWrites = false
        loaded = try #require(store.load().first)
        #expect(loaded.discoveryKey == mac.discoveryKey && loaded.lastAddress == mac.lastAddress)
        #expect(try !fileHoldsALocator)
        loaded = try #require(store.load().first)
        #expect(loaded.discoveryKey == mac.discoveryKey && loaded.lastAddress == mac.lastAddress)
    }

    @Test func aNewerKeychainCopyBeatsAnOlderOneLeftInTheFile() throws {
        var mac = host(key: 1)
        store.save([mac])
        // The Keychain refuses a change: the file keeps it.
        mac.restore(discoveryKey: Data(repeating: 2, count: 32), epoch: 2)
        secrets.refusingWrites = true
        store.save([mac])
        // The next change reaches the Keychain, but the file isn't rewritten (the app is
        // killed in between, say): it still holds the older locator.
        secrets.refusingWrites = false
        let older = try Data(contentsOf: url)
        mac.restore(discoveryKey: Data(repeating: 3, count: 32), epoch: 3)
        mac.lastAddress = "192.0.2.9:7400"
        store.save([mac])
        try older.write(to: url)
        #expect(try fileHoldsALocator)
        // The newer copy wins, and the older one leaves the file.
        let loaded = try #require(store.load().first)
        #expect(loaded.discoveryKey == mac.discoveryKey && loaded.lastAddress == mac.lastAddress)
        #expect(try !fileHoldsALocator)
        #expect(try #require(store.load().first).discoveryKey == mac.discoveryKey)
    }

    @Test func copiesFromBeforeRevisionsPreferTheFile() throws {
        var mac = host(key: 1)
        // Written by an earlier version: no revisions, and the file's copy is the newer one.
        secrets.items["host.\(mac.id.text).locator"] = Data(#"{"last_address":"192.0.2.1:7400"}"#.utf8)
        mac.lastAddress = "192.0.2.9:7400"
        try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        try JSONEncoder().encode([mac]).write(to: url)
        let loaded = try #require(store.load().first)
        #expect(loaded.lastAddress == "192.0.2.9:7400" && loaded.discoveryKey == mac.discoveryKey)
        #expect(try !fileHoldsALocator)
        #expect(try #require(store.load().first).lastAddress == "192.0.2.9:7400")
    }

    @Test func anUnreadableItemIsNotErased() throws {
        let mac = host(key: 1)
        store.save([mac])
        let item = secrets.items
        secrets.refusingReads = true
        let loaded = store.load()
        #expect(loaded.first?.discoveryKey == nil)
        store.save(loaded)
        #expect(secrets.items == item)
    }

    @Test func aForgottenHostsLocatorGoes() throws {
        let (a, b) = (host(key: 1), host(key: 2))
        store.save([a, b])
        #expect(secrets.items.count == 2)
        store.save([b])
        #expect(secrets.items.count == 1)
        #expect(store.load().map(\.id) == [b.id])
    }
}

@MainActor
struct PairingStorageTests {
    let directory = URL.temporaryDirectory.appending(path: "pairing-\(UUID().uuidString)")
    let device = SoftwareDeviceKeys()

    func model(store url: URL) -> AppModel {
        let keys = device.deviceKeys
        return AppModel(
            store: HostStore(url: url, secrets: MemorySecrets()), outbox: Outbox(url: directory.appending(path: "outbox.json")),
            unpairings: Unpairings(secrets: MemorySecrets()), identity: { keys }, open: FakeDevice.open)
    }

    func paired() -> PairedHost {
        PairedHost(key: P256.Signing.PrivateKey().publicKey, name: "mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                   discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), lastAddress: "192.0.2.1:7400", enrollment: 1_765_600_000_000)
    }

    @Test func aPairedMacThatCantBeSavedIsntAdded() throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        // Where hosts.json goes is a directory: it can't be written.
        let url = directory.appending(path: "hosts.json")
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        let model = model(store: url)
        #expect(throws: AppModel.SaveFailed.self) { try model.add(paired()) }
        #expect(model.hosts.isEmpty, "not added, so never connected")
    }

    @Test func aPairedMacIsSavedBeforeItIsAdded() throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let url = directory.appending(path: "hosts.json")
        let model = model(store: url)
        let host = paired()
        try model.add(host)
        #expect(model.hosts.map(\.id) == [host.id.text])
        #expect(HostStore(url: url, secrets: MemorySecrets()).load().first?.id == host.id)
    }

    /// A Mac's name is its own to choose: one that reads as another paired Mac's is told,
    /// and the same Mac paired again isn't its own namesake.
    @Test func aNewMacNamedLikeAPairedOneIsTold() throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let model = model(store: directory.appending(path: "hosts.json"))
        let mine = PairedHost(
            key: P256.Signing.PrivateKey().publicKey, name: "Studio Mac", boxKey: P256.KeyAgreement.PrivateKey().publicKey,
            discoveryKey: DiscoveryKey(key: Data(repeating: 1, count: 32), epoch: 1), enrollment: 1_765_600_000_000)
        try model.add(mine)
        func named(_ name: String) -> PairedHost {
            PairedHost(key: P256.Signing.PrivateKey().publicKey, name: name, boxKey: P256.KeyAgreement.PrivateKey().publicKey,
                       discoveryKey: DiscoveryKey(key: Data(repeating: 2, count: 32), epoch: 1), enrollment: 1)
        }
        for name in ["Studio Mac", " studio mac ", "Studio  Mac", "StudioMac", "Ｓｔｕｄｉｏ Mac", "Stúdio Mac"] {
            #expect(model.namesake(of: named(name))?.id == mine.id.text, "\(name)")
        }
        #expect(model.namesake(of: named("Studio Mac 2")) == nil)
        // The user's name for it counts too, and its own still does.
        model.hosts[0].rename("Work Mac")
        var renamed = mine
        renamed.alias = "Work Mac"
        model.hosts[0].stored(renamed)
        #expect(["work mac", "Studio Mac"].allSatisfy { model.namesake(of: named($0))?.hostName == "Work Mac" })
        var again = mine
        again.name = "Studio Mac"
        #expect(model.namesake(of: again) == nil)
    }

    @Test func sharesAreTakenIntoTheOutboxOrKeptAsFailures() throws {
        defer { try? FileManager.default.removeItem(at: directory) }
        let model = model(store: directory.appending(path: "hosts.json"))
        let host = paired()
        try model.add(host)
        let queue = SharedPaths.shares
        let text = try queue.add(host: host.id.text, session: "claude:s", text: "hi", staged: [])
        let orphan = try queue.add(host: "gone", session: "claude:s", text: "x", staged: [])
        defer {
            queue.remove(text.id)
            queue.remove(orphan.id)
            _ = try? model.outbox.remove(text.id)
        }
        model.takeShares()
        // Without images: into the outbox, as it was shared.
        #expect(!queue.entries.contains { $0.id == text.id })
        let kept = try #require(model.outbox.entries.first { $0.commandID == text.id })
        #expect(kept.summary == OutboxEntry.sharedSummary && kept.created == text.created)
        // For a Mac no longer paired: kept as a failure, until discarded.
        #expect(model.failedShares.contains { $0.id == orphan.id && $0.failure != nil })
        model.discardShare(orphan.id)
        #expect(!queue.entries.contains { $0.id == orphan.id } && !model.failedShares.contains { $0.id == orphan.id })
    }
}
