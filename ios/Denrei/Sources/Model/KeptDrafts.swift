import DenreiKit
import Foundation

/// What is written for a Mac and not sent, across restarts of the app, as the core gave it
/// (`daemon/crates/denrei-app/src/drafts.rs`): a file of the app's own, which goes into no backup.
@MainActor
final class KeptDrafts {
    private let url: URL
    /// What isn't in the file yet; nil: nothing.
    private var waiting: JSONValue?
    private var writing: Task<Void, Never>?
    /// Those kept last have New Session's.
    private var hasNew = false
    /// How long the next letters are waited for before it is written.
    private static let pause: Duration = .milliseconds(500)

    init(host: KeyID, directory: URL = URL.applicationSupportDirectory.appending(path: "denrei/drafts")) {
        url = directory.appending(path: host.bytes.map { String(format: "%02x", $0) }.joined() + ".json")
    }

    func read() -> JSONValue? {
        let drafts = (try? Data(contentsOf: url)).flatMap { try? JSONDecoder().decode(JSONValue.self, from: $0) }
        if case .object(let fields)? = drafts { hasNew = fields["new"] != nil }
        return drafts
    }

    /// Takes `drafts` in place of what there is.
    func keep(_ drafts: JSONValue) {
        waiting = drafts
        if case .object(let fields) = drafts {
            // Not there any more, New Session's words may have gone out with a launch.
            let gone = hasNew && fields["new"] == nil
            hasNew = fields["new"] != nil
            if gone || fields.isEmpty || Self.hasSent(fields) { return write() }
        }
        guard writing == nil else { return }
        writing = Task { [self] in
            try? await Task.sleep(for: Self.pause)
            guard !Task.isCancelled else { return }
            write()
        }
    }

    /// An instruction goes out: by its command, kept before that, the Mac runs it once.
    private static func hasSent(_ drafts: [String: JSONValue]) -> Bool {
        guard case .object(let sessions)? = drafts["sessions"] else { return false }
        return sessions.values.contains { if case .object(let words) = $0 { words["sent"] != nil } else { false } }
    }

    /// Writes what waits to be written: the app may end any time from here on.
    func write() {
        writing?.cancel()
        writing = nil
        guard let drafts = waiting else { return }
        waiting = nil
        if case .object(let fields) = drafts, fields.isEmpty {
            try? FileManager.default.removeItem(at: url)
            return
        }
        do {
            try FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
            // Also written with the screen locked, when the Mac's answer comes then.
            try JSONEncoder().encode(drafts).write(to: url, options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
            url.excludeFromBackup()
        } catch {
            Log.shared.add("cannot keep what is written: \(error)")
        }
    }
}
