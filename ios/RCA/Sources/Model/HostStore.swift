import Foundation
import RCAKit

/// The paired hosts, in a file in Application Support. (Nothing secret: ids, public keys
/// and relay URLs. It moves to the App Group container with the extensions.)
enum HostStore {
    private static var url: URL {
        URL.applicationSupportDirectory.appending(path: "hosts.json")
    }

    static func load() -> [PairedHost] {
        guard let data = try? Data(contentsOf: url) else { return [] }
        return (try? JSONDecoder().decode([PairedHost].self, from: data)) ?? []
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
