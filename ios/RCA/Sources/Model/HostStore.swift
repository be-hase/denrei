import Foundation
import RCAKit

/// Where secrets are kept: the Keychain in the app.
protocol SecretStore {
    func read(_ account: String) throws -> Data?
    /// Replaces the item in place (never deleting it first).
    func write(_ account: String, _ data: Data) throws
    func delete(_ account: String)
}

struct KeychainStore: SecretStore {
    func read(_ account: String) throws -> Data? { try Keychain.read(account) }
    func write(_ account: String, _ data: Data) throws { try Keychain.write(account, data) }
    func delete(_ account: String) { Keychain.delete(account) }
}

/// The paired hosts. The file in Application Support holds what isn't sensitive (ids,
/// public keys, names). What finds a host on the network, its discovery key and last
/// address, stays in a Keychain item per host that never leaves this device: not synced, and
/// not restored onto another device from a backup. (The file moves to the App Group
/// container with the extensions.)
///
/// The file holds a host's locator only when it couldn't be written to the Keychain (or
/// from before locators moved there), so a locator in the file is always the newer one.
struct HostStore {
    static let standard = HostStore(
        url: URL.applicationSupportDirectory.appending(path: "hosts.json"), secrets: KeychainStore())

    let url: URL
    let secrets: any SecretStore

    private static func account(_ id: KeyID) -> String { "host.\(id.text).locator" }

    /// What finds a host on the network.
    private struct Locator: Codable {
        var discoveryKey: Data?
        var lastAddress: String?

        enum CodingKeys: String, CodingKey {
            case discoveryKey = "discovery_key"
            case lastAddress = "last_address"
        }

        init(discoveryKey: Data?, lastAddress: String?) {
            self.discoveryKey = discoveryKey
            self.lastAddress = lastAddress
        }

        init(_ host: PairedHost) { self.init(discoveryKey: host.discoveryKey, lastAddress: host.lastAddress) }

        var isEmpty: Bool { discoveryKey == nil && lastAddress == nil }
    }

    /// The stored hosts. An entry that can't be read is skipped (and logged), not fatal:
    /// the user pairs that Mac again. A locator found in the file wins over the Keychain's
    /// (it is the newer one), and is moved to the Keychain; it leaves the file only once
    /// that write succeeded.
    func load() -> [PairedHost] {
        guard let data = try? Data(contentsOf: url) else { return [] }
        guard let entries = try? JSONDecoder().decode([Entry].self, from: data) else {
            Log.shared.add("cannot read the stored hosts; pair again")
            return []
        }
        var hosts = entries.compactMap(\.host)
        if hosts.count < entries.count {
            Log.shared.add("skipped \(entries.count - hosts.count) stored host(s) that can't be read; pair again")
        }
        var inFile = false
        for i in hosts.indices {
            let fromFile = Locator(hosts[i])
            if !fromFile.isEmpty { inFile = true }
            do {
                if let item = try secrets.read(Self.account(hosts[i].id)) {
                    let stored = try JSONDecoder().decode(Locator.self, from: item)
                    hosts[i].discoveryKey = fromFile.discoveryKey ?? stored.discoveryKey
                    hosts[i].lastAddress = fromFile.lastAddress ?? stored.lastAddress
                }
            } catch {
                Log.shared.add("cannot read how to find host \(hosts[i].id.text.prefix(6)): \(error)")
            }
        }
        if inFile { save(hosts) }
        return hosts
    }

    /// One stored host, or `nil` if it can't be decoded.
    private struct Entry: Decodable {
        let host: PairedHost?
        init(from decoder: any Decoder) throws { host = try? PairedHost(from: decoder) }
    }

    /// Saves `hosts`. Each locator is updated in place in the Keychain (never deleted and
    /// added again), and the file is written only once those are stored, so at every moment
    /// one copy of each exists. A locator the Keychain refuses stays in the file. A host
    /// without one (its item couldn't be read) keeps the item it has. Items of hosts no
    /// longer listed go after the file.
    func save(_ hosts: [PairedHost]) {
        let before = (try? Data(contentsOf: url)).flatMap { try? JSONDecoder().decode([Entry].self, from: $0) } ?? []
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys  // the same locator encodes the same: not rewritten
        let file = hosts.map { host -> PairedHost in
            var stripped = host
            let locator = Locator(host)
            guard !locator.isEmpty else { return stripped }
            do {
                try secrets.write(Self.account(host.id), encoder.encode(locator))
                stripped.discoveryKey = nil
                stripped.lastAddress = nil
            } catch {
                // Kept in the file rather than lost; moved again at the next start.
                Log.shared.add("cannot keep how to find host \(host.id.text.prefix(6)) in the Keychain: \(error)")
            }
            return stripped
        }
        do {
            try FileManager.default.createDirectory(
                at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            try JSONEncoder().encode(file).write(to: url, options: [.atomic, .completeFileProtection])
        } catch {
            Log.shared.add("cannot save the hosts: \(error)")
            return
        }
        let kept = Set(hosts.map(\.id))
        for gone in before.compactMap(\.host?.id) where !kept.contains(gone) {
            secrets.delete(Self.account(gone))
        }
    }
}

/// A small in-memory log of events and ids, without content, for Settings > Debug log.
@MainActor
@Observable
final class Log {
    static let shared = Log()
    private(set) var lines: [String] = []

    func add(_ line: String) {
        let stamp = Date.now.formatted(date: .omitted, time: .standard)
        lines.append("\(stamp) \(line)")
        if lines.count > 500 { lines.removeFirst(lines.count - 500) }
    }
}
