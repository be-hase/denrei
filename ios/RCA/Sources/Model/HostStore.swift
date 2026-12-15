import Foundation
import RCAKit

/// The paired hosts. The file in Application Support holds what isn't sensitive (ids,
/// public keys, names). What finds a host on the network, its discovery key and last
/// address, stays in a Keychain item per host that never leaves this device: not synced, and
/// not restored onto another device from a backup. (The file moves to the App Group
/// container with the extensions.)
enum HostStore {
    private static var url: URL {
        URL.applicationSupportDirectory.appending(path: "hosts.json")
    }

    private static func account(_ id: KeyID) -> String { "host.\(id.text).locator" }

    /// What finds a host on the network.
    private struct Locator: Codable {
        var discoveryKey: Data?
        var lastAddress: String?

        enum CodingKeys: String, CodingKey {
            case discoveryKey = "discovery_key"
            case lastAddress = "last_address"
        }

        var isEmpty: Bool { discoveryKey == nil && lastAddress == nil }
    }

    /// The stored hosts. An entry that can't be read is skipped (and logged), not fatal:
    /// the user pairs that Mac again. A locator found in the file (where earlier versions
    /// kept it) moves to the Keychain.
    static func load() -> [PairedHost] {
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
            if hosts[i].discoveryKey != nil || hosts[i].lastAddress != nil { inFile = true }
            do {
                if let item = try Keychain.read(account(hosts[i].id)) {
                    let locator = try JSONDecoder().decode(Locator.self, from: item)
                    hosts[i].discoveryKey = locator.discoveryKey ?? hosts[i].discoveryKey
                    hosts[i].lastAddress = locator.lastAddress ?? hosts[i].lastAddress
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
    /// one copy of each exists. A host without one (its item couldn't be read) keeps the
    /// item it has. Items of hosts no longer listed go after the file.
    static func save(_ hosts: [PairedHost]) {
        let before = (try? Data(contentsOf: url)).flatMap { try? JSONDecoder().decode([Entry].self, from: $0) } ?? []
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys  // the same locator encodes the same: not rewritten
        let file = hosts.map { host -> PairedHost in
            var stripped = host
            let locator = Locator(discoveryKey: host.discoveryKey, lastAddress: host.lastAddress)
            guard !locator.isEmpty else { return stripped }
            do {
                try Keychain.write(account(host.id), encoder.encode(locator))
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
                at: URL.applicationSupportDirectory, withIntermediateDirectories: true)
            try JSONEncoder().encode(file).write(to: url, options: [.atomic, .completeFileProtection])
        } catch {
            Log.shared.add("cannot save the hosts: \(error)")
            return
        }
        let kept = Set(hosts.map(\.id))
        for gone in before.compactMap(\.host?.id) where !kept.contains(gone) {
            Keychain.delete(account(gone))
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
