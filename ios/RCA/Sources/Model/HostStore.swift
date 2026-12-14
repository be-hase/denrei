import Foundation
import RCAKit

/// The paired hosts, in a file in Application Support. (Ids, public keys and each host's
/// discovery key, which only lets the device recognize the Mac's Bonjour announcement. It
/// moves to the App Group container with the extensions.)
enum HostStore {
    private static var url: URL {
        URL.applicationSupportDirectory.appending(path: "hosts.json")
    }

    /// The stored hosts. An entry that can't be read is skipped (and logged), not fatal:
    /// the user pairs that Mac again. One stored without a discovery key loads, and says
    /// it needs pairing again when it can't be found.
    static func load() -> [PairedHost] {
        guard let data = try? Data(contentsOf: url) else { return [] }
        guard let entries = try? JSONDecoder().decode([Entry].self, from: data) else {
            Log.shared.add("cannot read the stored hosts; pair again")
            return []
        }
        let hosts = entries.compactMap(\.host)
        if hosts.count < entries.count {
            Log.shared.add("skipped \(entries.count - hosts.count) stored host(s) that can't be read; pair again")
        }
        return hosts
    }

    /// One stored host, or `nil` if it can't be decoded.
    private struct Entry: Decodable {
        let host: PairedHost?
        init(from decoder: any Decoder) throws { host = try? PairedHost(from: decoder) }
    }

    static func save(_ hosts: [PairedHost]) {
        do {
            try FileManager.default.createDirectory(
                at: URL.applicationSupportDirectory, withIntermediateDirectories: true)
            try JSONEncoder().encode(hosts).write(to: url, options: [.atomic, .completeFileProtection])
        } catch {
            Log.shared.add("cannot save the hosts: \(error)")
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
