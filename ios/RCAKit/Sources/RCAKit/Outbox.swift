import Foundation

/// A command waiting in the device outbox (docs/spec/04-transport.md#connection-lifecycle-device):
/// not sent yet, or sent as a push and not confirmed by a channel.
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
    /// When it went out, as a push or over a channel (ms): sent, but not confirmed.
    public var pushed: Int64?
    /// For an approval decision, the request's `n`: it is answered once.
    public var approval: Int64?

    public var id: String { commandID }

    /// A command that goes only over a channel (a launch) is never kept here.
    public struct ChannelOnly: Error {}

    /// The command is kept with its `command_id` as its `id` too: a channel waits for its
    /// result by that, and every attempt (sent again, sealed or over a channel) is the same.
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

    /// The push went out at `nowMS`.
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
            // `pushed` stays: a push that went out may have been acted on.
            return (true, list[i])
        }
    }
}

/// Sends a notification action: the command goes into the outbox first, then out as an
/// urgent sealed push to the Mac app (docs/spec/08-notifications.md#actions).
public struct ActionSender: Sendable {
    public enum Outcome: Sendable, Equatable {
        /// The push went out; the command waits in the outbox for its result.
        case sent(commandID: String)
        /// In the outbox, not sent: the app sends it on its next channel.
        case notSent(commandID: String, why: String)
        /// Too large for a push (a long reply): in the outbox, for the next channel.
        case tooLarge(commandID: String)
        /// Couldn't be put in the outbox: nothing was sent, and nothing will be.
        case notKept(why: String)
        case refused(ActionRefusal)
    }

    public var outbox: Outbox
    /// Where requests known to be resolved are noted: one is not answered again.
    public var records: AlertRecords?
    public var post: @Sendable (PushBody) async throws(GatewayError) -> Void

    public init(
        outbox: Outbox, records: AlertRecords? = nil, post: @escaping @Sendable (PushBody) async throws(GatewayError) -> Void
    ) {
        self.outbox = outbox
        self.records = records
        self.post = post
    }

    public func act(
        _ action: AlertAction, record: AlertRecord?, text: String? = nil, host: PairedHost?, keys: DeviceKeys,
        nowMS: Int64 = Date.now.unixMilliseconds
    ) async -> Outcome {
        let command: Command
        do {
            command = try AlertCommand.make(action, record: record, text: text, nowMS: nowMS)
        } catch {
            return .refused(error)
        }
        guard let record else { return .refused(.noRecord) }
        guard let host, host.id.text == record.host else { return .refused(.noRecord) }
        if action.decides, let n = record.approval?.n,
           records?.isResolved(host: record.host, session: record.session, n: n) == true {
            return .refused(.resolved)
        }
        let entry: OutboxEntry
        do {
            entry = try OutboxEntry(
                command: command, host: record.host, session: record.session,
                summary: Self.summary(action, record: record), approval: action.decides ? record.approval?.n : nil,
                tool: action.decides ? record.approval?.tool : nil)
            // One that no channel takes would hold up those after it: never kept.
            guard entry.json.count <= Channel.maxPlaintext else { return .refused(.tooLong) }
            guard try outbox.add(entry) else { return .refused(.answered) }
        } catch {
            return .notKept(why: "cannot keep the command: \(error)")
        }
        let body: PushBody
        do {
            body = try SealedPush.toHost(entry.json, host: host, keys: keys, urgent: true, now: UInt64(nowMS / 1000))
        } catch .tooLarge {
            return .tooLarge(commandID: entry.commandID)
        } catch {
            return .notSent(commandID: entry.commandID, why: error.description)
        }
        do {
            try await post(body)
        } catch {
            return .notSent(commandID: entry.commandID, why: error.description)
        }
        try? outbox.pushed(entry.commandID, nowMS: Date.now.unixMilliseconds)
        return .sent(commandID: entry.commandID)
    }

    /// Sends `command` (a Live Activity's Stop) as `act` does: into the outbox, then out as
    /// an urgent sealed push to the Mac app.
    public func send(
        _ command: Command, host: PairedHost, session: String, summary: String, keys: DeviceKeys,
        nowMS: Int64 = Date.now.unixMilliseconds
    ) async -> Outcome {
        let entry: OutboxEntry
        do {
            entry = try OutboxEntry(command: command, host: host.id.text, session: session, summary: summary)
            guard try outbox.add(entry) else { return .refused(.answered) }
        } catch {
            return .notKept(why: "cannot keep the command: \(error)")
        }
        let body: PushBody
        do {
            body = try SealedPush.toHost(entry.json, host: host, keys: keys, urgent: true, now: UInt64(nowMS / 1000))
        } catch .tooLarge {
            return .tooLarge(commandID: entry.commandID)
        } catch {
            return .notSent(commandID: entry.commandID, why: error.description)
        }
        do {
            try await post(body)
        } catch {
            return .notSent(commandID: entry.commandID, why: error.description)
        }
        try? outbox.pushed(entry.commandID, nowMS: Date.now.unixMilliseconds)
        return .sent(commandID: entry.commandID)
    }

    static func summary(_ action: AlertAction, record: AlertRecord) -> String {
        let tool = record.approval?.tool ?? ""
        return switch action {
        case .allow: "Allow \(tool)"
        case .allowSession: "Allow \(tool) for this session"
        case .deny: "Deny \(tool)"
        case .reply: "Reply"
        case .stop: "Stop"
        case .open: "Open"
        }
    }
}

extension AlertAction {
    /// A decision on an approval.
    public var decides: Bool { self == .allow || self == .allowSession || self == .deny }
}
