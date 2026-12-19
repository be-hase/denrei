import CryptoKit
import Foundation

// Alerts from a host (docs/spec/08-notifications.md): what the Notification Service Extension
// opens and shows, the verified records the actions are taken on, and the commands those
// actions send.

/// The sealed content of an alert, opened and checked against its host's key
/// (docs/spec/08-notifications.md#alert-content).
public struct AlertContent: Sendable {
    public enum Kind: String, Sendable {
        case approval
        case approvalResolved = "approval.resolved"
        case question
        case turn
        case connection
        case problem
    }

    public var id: Data
    public var kind: Kind
    public var session: String
    public var agent: Agent
    public var label: String?
    public var dir: String?
    /// `passive`, `active` or `time-sensitive`.
    public var level: String
    public var title: String
    public var body: String
    /// The event that caused the alert, if it fit.
    public var event: Event?
    /// `approval`: the event carries the whole input and digest, and is displayable.
    public var complete: Bool
    public var epoch: Int64?
    public var gen: Int64?
    public var running: Bool
    /// `approval` and `approval.resolved`: the request's number and the event's `seq`, also
    /// when the event was dropped to fit.
    public var n: Int64?
    public var seq: Int64?
    /// Every number in the alert reads back as written: what is shown is what was sent.
    public var exactNumbers: Bool

    /// Longest title and body shown: the daemon composes them shorter.
    static let maxTitle = 200
    static let maxBody = 400

    /// Reads an opened alert. `nil` if it isn't one, or lacks what every alert has.
    public init?(json: Data) {
        guard let message = try? JSONDecoder().decode(Message.self, from: json), message.t == "alert",
              let idText = message.id, let id = try? Base64URL.decode(idText), id.count == 16,
              let kindText = message.kind, let kind = Kind(rawValue: kindText),
              let session = message.s, !session.isEmpty, let title = message.title, let body = message.body
        else { return nil }
        self.id = id
        self.kind = kind
        self.session = session
        agent = Agent(rawValue: message.agent ?? "")
        label = message.label
        dir = message.dir
        level = message.level ?? "active"
        self.title = String(title.prefix(Self.maxTitle))
        self.body = String(body.prefix(Self.maxBody))
        // An event for another session isn't this alert's.
        event = message.event.flatMap { $0.s == session ? $0 : nil }
        complete = message.complete ?? false
        epoch = message.epoch
        gen = message.gen
        running = message.running ?? false
        // The place of an approval alert, which must agree with its event when it has one.
        var n = message.n
        var seq = message.seq
        if let event {
            let eventN: Int64? = switch (kind, event.body) {
            case (.approval, .approvalRequested(let a)): a.n
            case (.approvalResolved, .approvalResolved(let n, _, _)): n
            default: nil
            }
            if kind == .approval || kind == .approvalResolved {
                guard let eventN, n == nil || n == eventN, seq == nil || seq == event.seq else { return nil }
                n = eventN
                seq = event.seq
            }
        }
        self.n = n
        self.seq = seq
        exactNumbers = JSONReadBack.exact(json)
    }

    /// Whether `t` names an alert (rather than a signaling message).
    public static func isAlert(json: Data) -> Bool {
        (try? JSONDecoder().decode(Kindless.self, from: json))?.t == "alert"
    }

    private struct Kindless: Decodable {
        let t: String?
    }

    private struct Message: Decodable {
        let t: String
        let id: String?
        let kind: String?
        let s: String?
        let agent: String?
        let label: String?
        let dir: String?
        let level: String?
        let title: String?
        let body: String?
        let event: Event?
        let complete: Bool?
        let epoch: Int64?
        let gen: Int64?
        let running: Bool?
        let n: Int64?
        let seq: Int64?

        enum CodingKeys: String, CodingKey {
            case t, id, kind, s, agent, label, dir, level, title, body, event, complete, epoch, gen, running, n, seq
        }

        init(from decoder: any Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            t = try c.decode(String.self, forKey: .t)
            id = try? c.decodeIfPresent(String.self, forKey: .id)
            kind = try? c.decodeIfPresent(String.self, forKey: .kind)
            s = try? c.decodeIfPresent(String.self, forKey: .s)
            agent = try? c.decodeIfPresent(String.self, forKey: .agent)
            label = try? c.decodeIfPresent(String.self, forKey: .label)
            dir = try? c.decodeIfPresent(String.self, forKey: .dir)
            level = try? c.decodeIfPresent(String.self, forKey: .level)
            title = try? c.decodeIfPresent(String.self, forKey: .title)
            body = try? c.decodeIfPresent(String.self, forKey: .body)
            // An event this version can't read is left out, as one that didn't fit.
            event = try? c.decodeIfPresent(Event.self, forKey: .event)
            complete = try? c.decodeIfPresent(Bool.self, forKey: .complete)
            epoch = try? c.decodeIfPresent(Int64.self, forKey: .epoch)
            gen = try? c.decodeIfPresent(Int64.self, forKey: .gen)
            running = try? c.decodeIfPresent(Bool.self, forKey: .running)
            n = try? c.decodeIfPresent(Int64.self, forKey: .n)
            seq = try? c.decodeIfPresent(Int64.self, forKey: .seq)
        }
    }
}

/// The notification categories (docs/spec/08-notifications.md#actions).
public enum AlertCategory {
    /// Allow, Deny (and Allow for session, for Claude), set by the Content Extension next to
    /// the full input.
    public static let approval = "DENREI_APPROVAL"
    /// Open: the approval's full input isn't in the push, or isn't displayable.
    public static let approvalOpen = "DENREI_APPROVAL_OPEN"
    /// Reply.
    public static let turn = "DENREI_TURN"
    public static let question = "DENREI_QUESTION"
    /// Reply and Stop, while the turn still runs.
    public static let turnRunning = "DENREI_TURN_RUNNING"
    public static let questionRunning = "DENREI_QUESTION_RUNNING"
    /// Open.
    public static let problem = "DENREI_PROBLEM"
}

/// The actions' identifiers.
public enum AlertAction: String, Sendable, CaseIterable {
    case allow = "denrei.allow"
    case allowSession = "denrei.allow_session"
    case deny = "denrei.deny"
    case reply = "denrei.reply"
    case stop = "denrei.stop"
    case open = "denrei.open"
}

/// What a verified alert lets the device act on, kept in the App Group as an immutable
/// record under the SHA-256 of its exact sealed payload (`AlertRecords.key`). Actions sign
/// commands from this, never from what the notification says.
public struct AlertRecord: Codable, Sendable, Equatable {
    public struct Approval: Codable, Sendable, Equatable {
        public var n: Int64
        public var tool: String
        public var summary: String
        public var input: JSONValue
        /// What Allow for this session adds (Claude), if anything.
        public var sessionRules: JSONValue?
        /// Masking changed the session rules.
        public var sessionRulesPartial: Bool?
        public var digest: String
        public var diff: String?
        /// The diff doesn't show the whole change.
        public var diffPartial: Bool?
        /// What a diff that stands for one not shown says, by code.
        public var diffDetail: JSONValue?
        public var command: String?
        /// The directory the tool would run in, when the agent sends it.
        public var cwd: String?
        public var options: [Decision]
        /// Daemon time (ms) after which the request goes back to the Mac.
        public var waitUntil: Int64
        /// The full input is here and displayable: only then is Allow offered.
        public var complete: Bool

        enum CodingKeys: String, CodingKey {
            case n, tool, summary, input, digest, diff, command, cwd, options
            // Stored under a name of its own since `complete` also checks that the request
            // reads back as sent: a record from before doesn't read, so it allows nothing.
            case complete = "complete_as_sent"
            case sessionRules = "session_rules"
            case sessionRulesPartial = "session_rules_partial"
            case diffPartial = "diff_partial"
            case diffDetail = "diff_detail"
            case waitUntil = "wait_until"
        }
    }

    /// What a Reply and a Stop bind to.
    public struct Turn: Codable, Sendable, Equatable {
        public var epoch: Int64
        /// The seq of the event the alert is about.
        public var afterSeq: Int64
        public var gen: Int64?
        public var running: Bool

        enum CodingKeys: String, CodingKey {
            case epoch, gen, running
            case afterSeq = "after_seq"
        }
    }

    /// The host's id.
    public var host: String
    public var session: String
    public var agent: Agent
    public var title: String
    public var body: String
    /// When it was made (Unix seconds): records are kept for `AlertRecords.lifetime`.
    public var created: UInt64
    public var approval: Approval?
    public var turn: Turn?

    /// Whether a notification showing `title`, `subtitle` and `body` shows this record:
    /// what the extension set after verifying it (it clears the subtitle). A notification
    /// the extension didn't handle (the payload of a verified alert with other text) gets no
    /// action from the record.
    public func isShown(title: String, subtitle: String, body: String) -> Bool {
        title == self.title && subtitle.isEmpty && body == self.body
    }
}

/// How the extension shows an alert.
public struct AlertPresentation: Sendable, Equatable {
    public enum Level: String, Sendable {
        case passive
        case active
        case timeSensitive = "time-sensitive"
    }

    public var title: String
    public var body: String
    public var thread: String?
    public var category: String?
    public var level: Level?
    public var sound: Bool
    /// What the actions act on, to store before showing.
    public var record: AlertRecord?

    /// What the gateway says of an alert, in the app's language: no details, no actions.
    public static var generic: AlertPresentation {
        AlertPresentation(
            title: "denrei", body: String(localized: "New activity", bundle: .module), thread: nil, category: nil,
            level: nil, sound: false, record: nil)
    }

    /// The gateway's fixed text (docs/spec/08-notifications.md), which `generic` words.
    public static let gatewayBody = "New activity"
    /// The gateway's fixed text of the Mac's answer to an internet attempt.
    public static let gatewaySignalingBody = "Your Mac answered"
}

public enum AlertPlan {
    /// The thread (and collapse id suffix) of a session: the first 16 bytes of SHA-256 over
    /// the host id's text and the session id, in lowercase base32.
    public static func thread(host: KeyID, session: String) -> String {
        let digest = SHA256.hash(data: Data(host.text.utf8) + Data(session.utf8))
        return Base32.encode(Data(digest.prefix(16)))
    }

    /// How a verified alert from `host` is shown, received at `now` (Unix seconds).
    /// `approvalsOpenApp`: the user wants approvals answered in the app (with Face ID).
    public static func present(_ alert: AlertContent, host: KeyID, now: UInt64, approvalsOpenApp: Bool) -> AlertPresentation {
        let level = AlertPresentation.Level(rawValue: alert.level) ?? .active
        let (title, body) = AlertText.shown(alert)
        var p = AlertPresentation(
            title: title, body: body, thread: thread(host: host, session: alert.session), category: nil,
            level: level, sound: level != .passive, record: nil)
        var record = AlertRecord(
            host: host.text, session: alert.session, agent: alert.agent, title: title, body: body,
            created: now, approval: nil, turn: nil)
        switch alert.kind {
        case .approval:
            guard case .approvalRequested(let request)? = alert.event?.body, let digest = request.digest else {
                p.category = AlertCategory.approvalOpen
                return p
            }
            // All of it is here and shown as sent: what Allow would allow.
            let complete = alert.complete && request.displayable && !request.diffPartial && !request.sessionRulesPartial
                && alert.exactNumbers
            record.approval = AlertRecord.Approval(
                n: request.n, tool: request.tool, summary: request.summary, input: request.input,
                sessionRules: request.sessionRules, sessionRulesPartial: request.sessionRulesPartial, digest: digest,
                diff: request.diff, diffPartial: request.diffPartial, diffDetail: request.diffDetail,
                command: request.command, cwd: request.cwd,
                options: request.options,
                waitUntil: request.waitUntil,
                complete: complete)
            p.record = record
            p.category = complete && !approvalsOpenApp ? AlertCategory.approval : AlertCategory.approvalOpen
        case .question, .turn:
            // A reply binds to the rc epoch and the event it answers.
            guard let epoch = alert.epoch, let event = alert.event else { return p }
            let running = alert.running && alert.gen != nil
            record.turn = AlertRecord.Turn(epoch: epoch, afterSeq: event.seq, gen: alert.gen, running: running)
            p.record = record
            p.category = switch (alert.kind == .question, running) {
            case (true, true): AlertCategory.questionRunning
            case (true, false): AlertCategory.question
            case (false, true): AlertCategory.turnRunning
            case (false, false): AlertCategory.turn
            }
        case .problem:
            p.category = AlertCategory.problem
        case .approvalResolved, .connection:
            break
        }
        return p
    }
}

/// The verified records, one file each in a directory of the App Group, never changed once
/// written.
public struct AlertRecords: Sendable {
    public let directory: URL
    /// Set in `userInfo` by the extension on an alert it verified and showed.
    public static let shownKey = "denrei-shown"
    /// How long a record is kept: past any approval's wait and any alert's relevance.
    public static let lifetime: UInt64 = 2 * 86_400

    public init(directory: URL) {
        self.directory = directory
    }

    /// The key of a notification: the SHA-256 of its exact sealed payload, in hex.
    public static func key(sealed: Data) -> String {
        SHA256.hash(data: sealed).map { String(format: "%02x", $0) }.joined()
    }

    /// The key of a delivered notification, from its `userInfo`.
    public static func key(userInfo: [AnyHashable: Any]) -> String? {
        guard case .sealed(_, let sealed)? = PushPayload(userInfo) else { return nil }
        return key(sealed: sealed)
    }

    private func url(_ key: String) -> URL { directory.appending(path: "\(key).json") }

    /// Whether this is the first alert for approval `n` of `session` on `host`: the daemon
    /// sends one again (another id, the same collapse id) when it can't tell whether the
    /// first was delivered. Remembered for as long as records are kept.
    public func firstAlert(host: String, session: String, n: Int64) throws -> Bool {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let name = Self.key(sealed: Data("\(host)\n\(session)\n\(n)".utf8))
        let path = directory.appending(path: "\(name).seen").path(percentEncoded: false)
        let fd = open(path, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0o600)
        if fd < 0, errno == EEXIST { return false }
        guard fd >= 0 else { throw CocoaError(.fileWriteUnknown) }
        close(fd)
        return true
    }

    /// Notes that approval `n` of `session` is no longer open: answered from this device or
    /// elsewhere, as a withdrawal or the app's channel said. Kept as long as records are,
    /// apart from the outbox, whose entry goes once the Mac confirms it.
    public func markResolved(host: String, session: String, n: Int64) {
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let fd = open(resolvedURL(host: host, session: session, n: n).path(percentEncoded: false),
                      O_CREAT | O_WRONLY | O_CLOEXEC, 0o600)
        if fd >= 0 { close(fd) }
    }

    /// Whether approval `n` of `session` is known to be no longer open.
    public func isResolved(host: String, session: String, n: Int64) -> Bool {
        FileManager.default.fileExists(atPath: resolvedURL(host: host, session: session, n: n).path(percentEncoded: false))
    }

    private func resolvedURL(host: String, session: String, n: Int64) -> URL {
        directory.appending(path: "\(Self.key(sealed: Data("\(host)\n\(session)\n\(n)\nresolved".utf8))).done")
    }

    /// The latest approval alert, or its withdrawal, shown for a session (they share the
    /// collapse id `appr:`), with the record its actions act on.
    public struct Latest: Codable, Sendable, Equatable {
        /// The request it is about, then its event: a correction about an earlier request,
        /// logged after a newer one opened, is still earlier.
        public var n: Int64
        public var seq: Int64
        public var title: String
        public var body: String
        public var category: String?
        public var record: String?
    }

    /// The latest of a session's approval alerts shown, if any.
    public func latestApproval(host: String, session: String) -> Latest? {
        (try? Data(contentsOf: latestURL(host: host, session: session)))
            .flatMap { try? JSONDecoder().decode(Latest.self, from: $0) }
    }

    /// Notes `shown` as the latest of its session's approval alerts.
    public func setLatestApproval(host: String, session: String, _ shown: Latest) throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        try JSONEncoder().encode(shown)
            .write(to: latestURL(host: host, session: session), options: [.atomic, .completeFileProtectionUntilFirstUserAuthentication])
    }

    private func latestURL(host: String, session: String) -> URL {
        directory.appending(path: "\(Self.key(sealed: Data("\(host)\n\(session)\nappr".utf8))).latest")
    }

    /// Runs `body` holding a lock that other processes (another extension instance) honor:
    /// alerts can be handled at the same time. It is held only briefly; nil (and `body` not
    /// run) if it can't be had within about 2 s, since the extension has little time.
    public func locked<T>(_ body: () throws -> T) rethrows -> T? {
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let fd = open(directory.appending(path: ".lock").path(percentEncoded: false), O_CREAT | O_RDWR | O_CLOEXEC, 0o600)
        guard fd >= 0 else { return nil }
        defer { close(fd) }
        let deadline = ContinuousClock.now + .seconds(2)
        while flock(fd, LOCK_EX | LOCK_NB) != 0 {
            guard ContinuousClock.now < deadline else { return nil }
            usleep(50_000)
        }
        defer { flock(fd, LOCK_UN) }
        return try body()
    }

    /// Stores `record` under `key`, unless a valid one is there already (the same payload
    /// again). It is written in full aside, then linked into place, which never replaces a
    /// file: a reader finds a whole record or none. One there that can't be read (left by an
    /// interrupted write before this) is replaced.
    public func put(_ record: AlertRecord, key: String) throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        // What a Mac sent this device stays on it: out of backups.
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        var dir = directory
        try? dir.setResourceValues(values)
        let data = try JSONEncoder().encode(record)
        let path = url(key).path(percentEncoded: false)
        let temp = directory.appending(path: ".\(key).\(UUID().uuidString).tmp")
        #if os(iOS)
        try data.write(to: temp, options: [.withoutOverwriting, .completeFileProtectionUntilFirstUserAuthentication])
        #else
        try data.write(to: temp, options: .withoutOverwriting)
        #endif
        let tempPath = temp.path(percentEncoded: false)
        defer { unlink(tempPath) }
        if link(tempPath, path) == 0 { return }
        guard errno == EEXIST else { throw CocoaError(.fileWriteUnknown) }
        if get(key) != nil { return }
        guard rename(tempPath, path) == 0 else { throw CocoaError(.fileWriteUnknown) }
    }

    /// Stores `record` under `key` in place of what is there: for a payload shown with
    /// another alert's text, a record with nothing to act on.
    public func replace(_ record: AlertRecord, key: String) throws {
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let temp = directory.appending(path: ".\(key).\(UUID().uuidString).tmp")
        #if os(iOS)
        try JSONEncoder().encode(record)
            .write(to: temp, options: [.withoutOverwriting, .completeFileProtectionUntilFirstUserAuthentication])
        #else
        try JSONEncoder().encode(record).write(to: temp, options: .withoutOverwriting)
        #endif
        let tempPath = temp.path(percentEncoded: false)
        guard rename(tempPath, url(key).path(percentEncoded: false)) == 0 else {
            unlink(tempPath)
            throw CocoaError(.fileWriteUnknown)
        }
    }

    public func get(_ key: String) -> AlertRecord? {
        guard key.count == 64, key.allSatisfy(\.isHexDigit) else { return nil }
        return (try? Data(contentsOf: url(key))).flatMap { try? JSONDecoder().decode(AlertRecord.self, from: $0) }
    }

    /// Removes records older than `lifetime`, by their files' dates (a record is never
    /// changed once written), without reading them.
    public func prune(now: UInt64) {
        let files = FileManager.default
        guard let urls = try? files.contentsOfDirectory(at: directory, includingPropertiesForKeys: [.contentModificationDateKey])
        else { return }
        let cutoff = Date(timeIntervalSince1970: TimeInterval(now) - TimeInterval(Self.lifetime))
        for url in urls where ["json", "seen", "latest", "done", "tmp"].contains(url.pathExtension) {
            let date = (try? url.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate
            if let date, date < cutoff { try? files.removeItem(at: url) }
        }
    }

    /// Prunes at most once per `every` seconds, the last time kept in a file beside the
    /// records: the extension has little time for each alert.
    public func pruneNow(now: UInt64, every: UInt64 = 6 * 3600) {
        let marker = directory.appending(path: ".pruned")
        let last = (try? String(contentsOf: marker, encoding: .utf8)).flatMap { UInt64($0) }
        if let last, last <= now, now < last + every { return }
        prune(now: now)
        try? String(now).write(to: marker, atomically: true, encoding: .utf8)
    }
}

/// The alert ids seen, shared by every process that opens alerts.
public struct SeenAlerts: Sendable {
    public let file: SharedFile<ReplayGuard>
    /// Ids are remembered this long, well past an alert push's expiry.
    public static let keep: UInt64 = 86_400
    /// An alert whose event is older than this is not shown: its id may be forgotten.
    public static let maxAge: UInt64 = 12 * 3600

    public init(url: URL) {
        file = SharedFile(url: url)
    }

    /// Whether `id` is new; remembers it. Throws if that can't be stored.
    public func accept(_ id: Data, now: UInt64) throws -> Bool {
        try file.update(initial: ReplayGuard()) { guard_ in
            let new = guard_.remember(id: id, until: now + Self.keep, now: now)
            return (new, new)
        }
    }
}

extension ReplayGuard {
    /// Remembers `id` until `until`, for messages without an expiry of their own. False if
    /// it was seen.
    public mutating func remember(id: Data, until: UInt64, now: UInt64) -> Bool {
        prune(now: now)
        guard !contains(id), count < Self.maxSeen else { return false }
        insert(id, until: until)
        return true
    }
}

/// What the Notification Service Extension does with a push: opens it, checks it, and decides
/// how it shows.
public struct AlertReceiver {
    public enum Outcome: Sendable, Equatable {
        /// A verified alert.
        case alert(AlertPresentation, key: String)
        /// A signaling message shown as an alert (the Mac's answer, which the app handles).
        case signaling
        /// Shown with the gateway's text, no actions; `why` goes to the debug log.
        case generic(why: String)
    }

    public var hosts: [PairedHost]
    public var deviceID: KeyID?
    public var box: P256.KeyAgreement.PrivateKey?
    public var records: AlertRecords
    public var seen: SeenAlerts
    public var approvalsOpenApp: Bool

    public init(
        hosts: [PairedHost], deviceID: KeyID?, box: P256.KeyAgreement.PrivateKey?, records: AlertRecords, seen: SeenAlerts,
        approvalsOpenApp: Bool
    ) {
        self.hosts = hosts
        self.deviceID = deviceID
        self.box = box
        self.records = records
        self.seen = seen
        self.approvalsOpenApp = approvalsOpenApp
    }

    public func receive(_ userInfo: [AnyHashable: Any], now: UInt64 = unixNow()) -> Outcome {
        var outcome = Outcome.generic(why: "not handled")
        receive(userInfo, now: now) { outcome = $0 }
        return outcome
    }

    /// Hands what to show to `deliver`; for a session's approval alerts, while holding the
    /// lock that orders them, so one is handed over before a later one is judged.
    public func receive(_ userInfo: [AnyHashable: Any], now: UInt64 = unixNow(), deliver: (Outcome) -> Void) {
        switch opened(userInfo, now: now) {
        case .done(let outcome):
            deliver(outcome)
        case let .ordered(alert, host, presentation, key, order, replay, now):
            let delivered: Void? = records.locked {
                deliver(ordered(alert, host: host, presentation, key: key, order: order, replay: replay, now: now))
            }
            if delivered == nil {
                // Out of order for all it can tell: shown quietly, with nothing to act on
                // (an approval opens the app), and the order left as it was.
                var p = replay ? AlertPresentation.generic : presentation
                p.category = presentation.record?.approval != nil ? AlertCategory.approvalOpen : nil
                p.record = nil
                p.sound = false
                p.level = .passive
                deliver(.alert(p, key: key))
            }
        }
    }

    private enum Step {
        case done(Outcome)
        /// A session's approval alert or withdrawal: shown in its order. `replay`: one seen
        /// before, or too old to tell, which only shows the latest again.
        case ordered(
            AlertContent, host: String, AlertPresentation, key: String, order: (n: Int64, seq: Int64), replay: Bool,
            now: UInt64)
    }

    /// Opens and checks the alert, and what it shows; an approval alert's order is left
    /// for under the lock.
    private func opened(_ userInfo: [AnyHashable: Any], now: UInt64) -> Step {
        func generic(_ why: String) -> Step { .done(.generic(why: why)) }
        guard case .sealed(let from, let sealed)? = PushPayload(userInfo) else { return generic("not a sealed push") }
        guard let host = hosts.first(where: { $0.id.text == from }) else { return generic("from no paired Mac") }
        guard let box, let deviceID else { return generic("no device keys") }
        let json: Data
        do {
            json = try SealedPush.fromHost(sealed, host: host, deviceID: deviceID, box: box)
        } catch {
            return generic("cannot open: \(error)")
        }
        guard AlertContent.isAlert(json: json) else { return .done(.signaling) }
        guard let alert = AlertContent(json: json) else { return generic("an alert that can't be read") }
        let presentation = AlertPlan.present(alert, host: host.id, now: now, approvalsOpenApp: approvalsOpenApp)
        let key = AlertRecords.key(sealed: sealed)
        let order = Self.approvalOrder(alert)
        // Under the same collapse id as the right notification, a replay mustn't show its
        // own text: one of the session's approval alerts shows the latest again instead.
        func replay(_ why: String) -> Step {
            guard let order else { return generic(why) }
            return .ordered(alert, host: host.id.text, presentation, key: key, order: order, replay: true, now: now)
        }
        // Ids are remembered for a day: an older alert, replayed, would show again. A
        // withdrawal may come long after its event (tried again while the gateway was out
        // of reach), and is judged by its order alone.
        if alert.kind != .approvalResolved, let at = alert.event?.at, at < 0 || UInt64(at / 1000) + SeenAlerts.maxAge < now {
            return replay("an alert from long ago")
        }
        do {
            guard try seen.accept(alert.id, now: now) else { return replay("an alert seen before") }
        } catch {
            return generic("cannot keep the alert's id: \(error)")
        }
        guard let order else {
            return .done(.alert(file(presentation, key: key, alert: alert, host: host.id.text, now: now), key: key))
        }
        return .ordered(alert, host: host.id.text, presentation, key: key, order: order, replay: false, now: now)
    }

    /// The session's approval alerts share a collapse id, and APNs keeps no order: one about
    /// an earlier event, delivered late, would replace a withdrawal, its correction or a
    /// newer approval. Then the latest one shows again, quietly, with its actions on its
    /// verified record (filed under this payload too).
    private func ordered(
        _ alert: AlertContent, host: String, _ presentation: AlertPresentation, key: String, order: (n: Int64, seq: Int64),
        replay: Bool, now: UInt64
    ) -> Outcome {
        if alert.kind == .approvalResolved { records.markResolved(host: host, session: alert.session, n: order.n) }
        let latest = records.latestApproval(host: host, session: alert.session)
        if let latest, replay || (latest.n, latest.seq) > (order.n, order.seq) {
            var p = presentation
            p.title = latest.title
            p.body = latest.body
            p.sound = false
            p.level = .passive
            var record = latest.record.flatMap(records.get)
            let own = records.get(key)
            if own != nil, own == record {
                // The latest itself, replayed: its record stays.
            } else if own == nil {
                // A payload not filed before (delivered late): the latest's record is filed
                // under it, so its actions work here too.
                if let latest = record { try? records.put(latest, key: key) }
                if records.get(key) != record { record = nil }
                if record == nil { try? records.put(Self.route(p, alert: alert, host: host, now: now), key: key) }
            } else {
                // A replay's own record, from when it first showed, must neither show nor act
                // under the latest's text, nor be swapped for another request's under an
                // action already taken on it: it becomes one with nothing to act on.
                record = nil
                guard (try? records.replace(Self.route(p, alert: alert, host: host, now: now), key: key)) != nil else {
                    return .generic(why: "cannot file the latest alert's record")
                }
            }
            p.category = record != nil ? latest.category : (latest.category != nil ? AlertCategory.approvalOpen : nil)
            p.record = record
            return .alert(p, key: key)
        }
        if replay { return .generic(why: "an alert seen before, or from long ago") }
        var p = file(presentation, key: key, alert: alert, host: host, now: now)
        // The same approval again (sent again after a delivery whose outcome was unknown): it
        // replaces the first quietly (same collapse id). A marker that can't be kept only
        // costs the quiet.
        if alert.kind == .approval,
           (try? records.firstAlert(host: host, session: alert.session, n: order.n)) == false {
            p.sound = false
            p.level = .passive
        }
        let shown = AlertRecords.Latest(
            n: order.n, seq: order.seq, title: p.title, body: p.body, category: p.category,
            record: p.record != nil ? key : nil)
        // Without it, only the order of a late alert is lost.
        try? records.setLatestApproval(host: host, session: alert.session, shown)
        return .alert(p, key: key)
    }

    /// An approval alert's or withdrawal's place: the request, then the event (from the
    /// alert's `n` and `seq`, which agree with its event when it has one).
    static func approvalOrder(_ alert: AlertContent) -> (n: Int64, seq: Int64)? {
        guard alert.kind == .approval || alert.kind == .approvalResolved, let n = alert.n, let seq = alert.seq else {
            return nil
        }
        return (n, seq)
    }

    /// Stores the record of what `presentation` shows; without it, no actions.
    private func file(_ presentation: AlertPresentation, key: String, alert: AlertContent, host: String, now: UInt64)
        -> AlertPresentation
    {
        var presentation = presentation
        guard let record = presentation.record else {
            // Nothing to act on, but a tap still opens its session.
            try? records.put(Self.route(presentation, alert: alert, host: host, now: now), key: key)
            return presentation
        }
        do {
            try records.put(record, key: key)
        } catch {
            // Without its record, nothing can be acted on: no actions (an approval can
            // still be opened in the app).
            presentation.category = record.approval != nil ? AlertCategory.approvalOpen : nil
            presentation.record = nil
        }
        return presentation
    }

    /// A record with nothing to act on: what was shown, and the session a tap opens.
    static func route(_ p: AlertPresentation, alert: AlertContent, host: String, now: UInt64) -> AlertRecord {
        AlertRecord(
            host: host, session: alert.session, agent: alert.agent, title: p.title, body: p.body, created: now,
            approval: nil, turn: nil)
    }
}

/// Why an action can't be taken.
public enum ActionRefusal: Error, Equatable, Sendable, CustomStringConvertible {
    /// No verified record for the notification.
    case noRecord
    /// The approval went back to the Mac.
    case expired
    /// This device already answered it.
    case answered
    /// It is known to be answered or withdrawn already.
    case resolved
    /// Too long for a channel's message, let alone a push.
    case tooLong
    /// The action isn't offered for what the record holds.
    case notOffered
    case emptyReply

    public var description: String {
        switch self {
        case .noRecord: "nothing verified to act on"
        case .expired: "the request went back to the Mac"
        case .answered: "already answered from this device"
        case .resolved: "the request is no longer open"
        case .tooLong: "too long to send"
        case .notOffered: "not offered for this notification"
        case .emptyReply: "an empty reply"
        }
    }
}

public enum AlertCommand {
    /// The command an action sends, bound to what the record holds. `nowMS` is the time of
    /// the user's action (ms).
    public static func make(
        _ action: AlertAction, record: AlertRecord?, text: String? = nil, nowMS: Int64, commandID: String = UUIDv7.make()
    ) throws(ActionRefusal) -> Command {
        guard let record else { throw .noRecord }
        let sentAt = Date(timeIntervalSince1970: TimeInterval(nowMS) / 1000)
        let op: Command.Op
        switch action {
        case .allow, .allowSession, .deny:
            guard let a = record.approval else { throw .notOffered }
            guard nowMS < a.waitUntil else { throw .expired }
            let decision: Decision
            switch action {
            case .allow:
                guard a.complete, a.options.contains(.allow) else { throw .notOffered }
                decision = .allow
            case .allowSession:
                guard a.complete, record.agent == .claude, a.options.contains(.allowSession), a.hasSessionRules
                else { throw .notOffered }
                decision = .allowSession
            default:
                guard a.options.contains(.deny) else { throw .notOffered }
                decision = .deny
            }
            op = .approvalDecide(session: record.session, n: a.n, decision: decision, digest: a.digest)
        case .reply:
            guard let t = record.turn else { throw .notOffered }
            let text = (text ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            guard !text.isEmpty else { throw .emptyReply }
            op = .promptSend(session: record.session, text: text, epoch: t.epoch, afterSeq: t.afterSeq)
        case .stop:
            guard let t = record.turn, t.running, let gen = t.gen else { throw .notOffered }
            op = .turnStop(session: record.session, gen: gen)
        case .open:
            throw .notOffered
        }
        // The same id as the command: a result over a channel names it.
        return Command(op, id: commandID, commandID: commandID, sentAt: sentAt)
    }
}

extension AlertAction {
    /// The actions offered next to a verified record (the Content Extension's): Allow only
    /// next to the complete request, Allow for this session only for Claude and next to the
    /// rules it adds, Deny and Open when not all of it is here, and Open alone when there is
    /// nothing verified to act on here or the user answers approvals in the app.
    public static func offered(for record: AlertRecord?, approvalsOpenApp: Bool, nowMS: Int64) -> [AlertAction] {
        guard let a = record?.approval, !approvalsOpenApp, nowMS < a.waitUntil else { return [.open] }
        guard a.complete else { return a.options.contains(.deny) ? [.deny, .open] : [.open] }
        var actions: [AlertAction] = []
        if a.options.contains(.allow) { actions.append(.allow) }
        if record?.agent == .claude, a.options.contains(.allowSession), a.hasSessionRules { actions.append(.allowSession) }
        if a.options.contains(.deny) { actions.append(.deny) }
        return actions.isEmpty ? [.open] : actions
    }
}

extension JSONValue {
    /// Indented, with sorted keys, for showing a tool's input.
    public var prettyJSON: String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes]
        return (try? encoder.encode(self)).flatMap { String(data: $0, encoding: .utf8) } ?? ""
    }
}

extension AlertRecord.Approval {
    /// Whether Allow for this session adds rules, and all of them can be shown exactly:
    /// only then is it offered on the notification.
    public var hasSessionRules: Bool {
        sessionRulesPartial != true && !SessionRules.lines(sessionRules).isEmpty && SessionRules.allKnown(sessionRules)
    }
}

/// What Allow for this session grants, for showing: Claude's permission suggestions
/// (docs/spec/05-protocol.md, `approval.requested`), one line each.
public enum SessionRules {
    /// What masking puts in place of a secret.
    static let masked = "[REDACTED]"

    public static func lines(_ rules: JSONValue?) -> [String] {
        guard case .array(let list)? = rules else { return [] }
        return list.flatMap { lines(suggestion: $0) ?? [$0.compactJSON] }
    }

    /// Whether every rule is of a kind and shape read exactly (none shown as raw JSON): a
    /// masked or unknown one isn't, and Allow for this session isn't offered next to it.
    public static func allKnown(_ rules: JSONValue?) -> Bool {
        guard let rules else { return true }
        guard case .array(let list) = rules else { return false }
        return list.allSatisfy { lines(suggestion: $0) != nil }
    }

    /// What one suggestion does; nil if it isn't known exactly (then it is shown as it is:
    /// a rule that isn't shown must not be granted unseen).
    private static func lines(suggestion: JSONValue) -> [String]? {
        // Only values known exactly: one masked in part (docs/spec/06-security.md#masking)
        // isn't, nor anything of a shape not read here.
        guard case .object(let o) = suggestion, !suggestion.containsText(SessionRules.masked) else { return nil }
        let behavior = o["behavior"].flatMap(\.text).flatMap { ["allow", "deny", "ask"].contains($0) ? $0 : nil }
        switch o["type"].flatMap(\.text) {
        case "addRules" where behavior == "allow":
            guard let rules = rules(o) else { return nil }
            return rules
        case "addRules":
            guard let rules = rules(o), let behavior else { return nil }
            return rules.map { rule in
                behavior == "deny"
                    ? String(localized: "Deny: \(rule)", bundle: .module) : String(localized: "Ask: \(rule)", bundle: .module)
            }
        case "replaceRules":
            guard let rules = rules(o), let behavior else { return nil }
            return rules.isEmpty
                ? [String(localized: "Removes every \(Self.name(behavior)) rule", bundle: .module)]
                : [String(localized: "Replaces every \(Self.name(behavior)) rule with: \(rules.joined(separator: ", "))", bundle: .module)]
        case "removeRules":
            guard let rules = rules(o), let behavior else { return nil }
            return rules.map { String(localized: "Removes the \(Self.name(behavior)) rule \($0)", bundle: .module) }
        case "addDirectories":
            guard let dirs = directories(o) else { return nil }
            return dirs.map { String(localized: "Access to \($0)", bundle: .module) }
        case "removeDirectories":
            guard let dirs = directories(o) else { return nil }
            return dirs.map { String(localized: "Removes the added directory \($0)", bundle: .module) }
        case "setMode":
            let modes = ["default", "acceptEdits", "plan", "bypassPermissions", "dontAsk"]
            guard let mode = o["mode"].flatMap(\.text), modes.contains(mode) else { return nil }
            // Claude Code's name of the mode, as it is there.
            return [String(localized: "Mode: \(mode)", bundle: .module)]
        default:
            return nil
        }
    }

    /// What a rule does, as it reads in a sentence.
    private static func name(_ behavior: String) -> String {
        switch behavior {
        case "allow": String(localized: "allow", bundle: .module)
        case "deny": String(localized: "deny", bundle: .module)
        default: String(localized: "ask", bundle: .module)
        }
    }

    /// `Tool(content)` for each rule; nil if any isn't one.
    private static func rules(_ o: [String: JSONValue]) -> [String]? {
        guard case .array(let list)? = o["rules"] else { return nil }
        var out: [String] = []
        for rule in list {
            guard case .object(let r) = rule, let tool = r["toolName"].flatMap(\.text), !tool.isEmpty else { return nil }
            switch r["ruleContent"] {
            case nil: out.append(tool)
            case .string(let content)?: out.append("\(tool)(\(content))")
            default: return nil
            }
        }
        return out
    }

    private static func directories(_ o: [String: JSONValue]) -> [String]? {
        guard case .array(let list)? = o["directories"] else { return nil }
        let dirs = list.compactMap(\.text)
        return dirs.count == list.count ? dirs : nil
    }
}

extension JSONValue {
    /// Whether a string anywhere in it (keys included) contains `needle`.
    func containsText(_ needle: String) -> Bool {
        switch self {
        case .string(let s): s.contains(needle)
        case .array(let list): list.contains { $0.containsText(needle) }
        case .object(let o): o.contains { $0.key.contains(needle) || $0.value.containsText(needle) }
        default: false
        }
    }

    var text: String? {
        if case .string(let s) = self { return s }
        return nil
    }

    /// On one line, with sorted keys.
    public var compactJSON: String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
        return (try? encoder.encode(self)).flatMap { String(data: $0, encoding: .utf8) } ?? ""
    }
}
