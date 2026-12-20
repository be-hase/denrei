import Foundation

/// A command waiting in the device outbox (docs/spec/04-transport.md#connection-lifecycle-device):
/// not sent yet, or sent and not confirmed by a channel.
public struct OutboxEntry: Codable, Sendable, Identifiable, Equatable {
    public var commandID: String
    /// The host's id.
    public var host: String
    public var session: String
    /// The command as it goes out, JSON, with its `command_id`, `id` (the same) and
    /// `sent_at`.
    public var json: Data
    /// What it does ("Allow Bash", "Reply"), for the log. The user sees `userText`.
    public var summary: String
    /// For an approval decision, the tool it decides on.
    public var tool: String?
    /// When the user acted, ms since the Unix epoch (or chose to send it again).
    public var created: Int64
    /// When the user first acted (ms): what `created` was before any Send Again.
    public var first: Int64?
    /// When it went out over a channel (ms): sent, but not confirmed.
    public var pushed: Int64?
    /// For an approval decision, the request's `n`: it is answered once.
    public var approval: Int64?

    public var id: String { commandID }

    /// A command that goes only over a channel (a launch) is never kept here.
    public struct ChannelOnly: Error {}

    /// The command is kept with its `command_id` as its `id` too: a channel waits for its
    /// result by that, and every attempt (sent again, or over another channel) is the same.
    public init(
        command: Command, host: String, session: String, summary: String, approval: Int64? = nil,
        tool: String? = nil
    ) throws {
        guard !command.op.channelOnly else { throw ChannelOnly() }
        commandID = command.commandID
        self.host = host
        self.session = session
        var kept = command
        kept.id = command.commandID
        json = try JSONEncoder().encode(kept)
        self.summary = summary
        created = command.sentAt
        first = command.sentAt
        self.approval = approval
        self.tool = tool
    }

    /// Older than this (ms), the daemon refuses it: the app shows it as not sent, to send
    /// again or discard.
    public static let staleAfter: Int64 = 10 * 60 * 1000
    /// The summary of an instruction shared from another app.
    public static let sharedSummary = "Shared"

    public func stale(nowMS: Int64) -> Bool { nowMS - created > Self.staleAfter }

    /// How long after the user first acted a command may be sent again: within the time
    /// the daemon keeps results by `command_id` (7 days), so one it already ran returns its
    /// result instead of running again.
    public static let renewableFor: Int64 = 6 * 86_400 * 1000

    public func renewable(nowMS: Int64) -> Bool { nowMS - (first ?? created) < Self.renewableFor }
}

/// The device outbox, a file in the App Group shared by the app and its extensions.
public struct Outbox: Sendable {
    public let file: SharedFile<[OutboxEntry]>
    static let maxEntries = 200
    /// The file's size cap: a few long replies, many decisions.
    static let maxBytes = 2 * 1024 * 1024

    public init(url: URL) {
        file = SharedFile(url: url)
    }

    public var entries: [OutboxEntry] { file.read() ?? [] }

    public func entries(host: String) -> [OutboxEntry] { entries.filter { $0.host == host } }

    /// Adds `entry`. False (and nothing added) if a decision on the same approval is already
    /// there: it is answered once from this device. Throws `SharedFileError.full` rather than
    /// let a waiting command go: the user discards some in the app.
    @discardableResult
    public func add(_ entry: OutboxEntry) throws -> Bool {
        try file.update(initial: [], maxBytes: Self.maxBytes) { list in
            if let n = entry.approval,
               list.contains(where: { $0.host == entry.host && $0.session == entry.session && $0.approval == n })
            {
                return (false, false)
            }
            guard list.count < Self.maxEntries else { throw SharedFileError.full }
            list.append(entry)
            return (true, true)
        }
    }

    /// Whether this device has already answered approval `n` of `session`.
    public func answered(host: String, session: String, n: Int64) -> Bool {
        entries.contains { $0.host == host && $0.session == session && $0.approval == n }
    }

    /// It went out at `nowMS`.
    public func pushed(_ commandID: String, nowMS: Int64) throws {
        try file.update(initial: []) { list in
            guard let i = list.firstIndex(where: { $0.commandID == commandID }) else { return (false, ()) }
            list[i].pushed = nowMS
            return (true, ())
        }
    }

    /// Takes a command out: its result was seen, or the user discarded it.
    @discardableResult
    public func remove(_ commandID: String) throws -> OutboxEntry? {
        try file.update(initial: []) { list in
            guard let i = list.firstIndex(where: { $0.commandID == commandID }) else { return (false, nil) }
            return (true, list.remove(at: i))
        }
    }

    /// Sends a command again: the same command, with `sent_at` now, so it isn't refused as
    /// stale.
    @discardableResult
    public func renew(_ commandID: String, nowMS: Int64) throws -> OutboxEntry? {
        try file.update(initial: []) { list in
            guard let i = list.firstIndex(where: { $0.commandID == commandID }), list[i].renewable(nowMS: nowMS),
                  var object = try? JSONSerialization.jsonObject(with: list[i].json) as? [String: Any]
            else { return (false, nil) }
            object["sent_at"] = nowMS
            object["id"] = commandID
            list[i].json = try JSONSerialization.data(withJSONObject: object, options: [.sortedKeys])
            list[i].first = list[i].first ?? list[i].created
            list[i].created = nowMS
            // `pushed` stays: one that went out may have been acted on.
            return (true, list[i])
        }
    }
}
