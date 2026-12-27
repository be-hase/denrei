import DenreiKit
import Foundation

// A session's timeline, as the core in Rust has it (`daemon/crates/denrei-app`).

/// One row of a session's timeline.
struct TimelineItem: Identifiable {
    enum Kind {
        case user(text: String, origin: Origin, attachments: [Attachment] = [])
        case assistant(markdown: String, final: Bool)
        case tool(Tool)
        case notice(Said, level: NoticeLevel)
        /// What a command the daemon ran said (`command.output`): its name, its text, the
        /// question it answers (`/btw`), and what the text is: nil for Markdown, `diff` for a
        /// unified diff (`/diff`), another for plain text.
        case output(name: String, markdown: String, title: String? = nil, format: String? = nil)
    }

    struct Tool {
        var id: String?
        private var named: Said
        var name: String { named.text }
        var summary: String
        private var given: Input
        var input: JSONValue {
            switch given {
            case .value(let value): value
            case .text(let text): JSONValue(text: text) ?? .null
            }
        }
        var diff: String?
        /// What a diff that stands for one not shown says, by code.
        var diffDetail: JSONValue? = nil
        /// nil while running.
        var ok: Bool?
        var excerpt: String?
        /// An image the agent read, or the tool returned.
        var image: Attachment?
        /// Its approval was denied, so it never ran (`ok` is false).
        var denied = false
        /// It doesn't run any more, and nothing tells how it went (`ok` is nil).
        var untold = false

        private enum Input {
            case value(JSONValue)
            /// As it was sent: read only when its details show.
            case text(String)
        }

        init(
            id: String? = nil, name: String, summary: String, input: JSONValue, diff: String? = nil, diffDetail: JSONValue? = nil,
            ok: Bool? = nil, excerpt: String? = nil, untold: Bool = false
        ) {
            self.id = id
            named = .plain(name)
            self.summary = summary
            given = .value(input)
            self.diff = diff
            self.diffDetail = diffDetail
            self.ok = ok
            self.excerpt = excerpt
            self.untold = untold
        }
    }

    /// The event's sequence number, or a local id for rows made on this device.
    let id: String
    var at: Date
    var kind: Kind
    /// A device's instruction: its command, whose delivery the row shows.
    var commandID: String? = nil
    /// An instruction that runs a slash command: its name and arguments (its text is what the
    /// agent got).
    var command: PromptCommand? = nil
    /// The files a reply names, which open from its row.
    var files: ReplyFiles? = nil
    /// How far a device's instruction got.
    var delivery: Delivery? = nil
    /// Why it wasn't delivered.
    var failure: FailedPrompt? = nil
    /// For a notice that can be acted on.
    var next: NextStep? = nil
}

/// A notice with a short title, what to do next, and the command for it.
struct NextStep {
    var title: Said
    var next: Said
    var hint: String?
}

/// The pages and images on the Mac that a reply names, and the event that says so.
struct ReplyFiles: Equatable {
    var session: String
    var seq: Int64
    var files: [NamedFile]
}

/// How far an instruction sent from a device got, as its `prompt.state` events say
/// (docs/spec/05-protocol.md#promptstate).
enum Delivery: Equatable {
    /// Handed to the Mac: no answer yet.
    case sending
    case queued(position: Int?)
    /// Codex: handed to its `Stop` hook; delivered once Codex goes on with it.
    case sent
    case delivered
    /// Handed to the agent, with no sign it got it.
    case unconfirmed
    /// Dropped, or refused: it never reached the agent (its row says why).
    case notDelivered

    var text: String {
        switch self {
        case .sending: String(localized: "Sending…")
        case .queued(let position?): String(localized: "Queued (position \(position))")
        case .queued(nil): String(localized: "Queued")
        case .sent: String(localized: "Sent to Codex")
        case .delivered: String(localized: "Delivered")
        case .unconfirmed: String(localized: "May not have arrived")
        case .notDelivered: String(localized: "Not delivered")
        }
    }

    /// The mark beside its text.
    var symbol: String {
        switch self {
        case .sending, .queued: "clock"
        case .sent: "arrow.up.circle"
        case .delivered: "checkmark.circle"
        case .unconfirmed: "exclamationmark.circle"
        case .notDelivered: "xmark.circle"
        }
    }
}

/// An instruction sent from a device that hasn't reached the agent yet: shown at the end
/// of the timeline until its `message.user` comes.
struct PendingPrompt: Identifiable, Equatable {
    var commandID: String
    var text: String
    var images: Int
    var delivery: Delivery
    /// The slash command it runs.
    var command: PromptCommand?
    /// How many times the Mac refused it before, sent again with Send Again.
    var failures: Int
    /// Its text isn't all the Mac has of it (masked or shortened): Send Again can't send it.
    var partial: Bool
    var id: String { "pending-\(commandID)" }
    var isQueued: Bool { if case .queued = delivery { true } else { false } }
}

/// An instruction from this device that the Mac refused or discarded after it was handed over:
/// its row stays, with why, and Send Again.
struct FailedPrompt: Equatable {
    /// Why, as the Mac said; nil when it didn't.
    var said: Said?
    var reason: String? { said?.text }
    /// How many times it was refused, Send Again included.
    var count: Int
    /// Its images, which Send Again can't send again.
    var images: Int
    /// Its text here isn't all of it.
    var partial: Bool
    var resendable: Bool { images == 0 && !partial }
}

/// What the session's running turn is doing, for the row at the end of its timeline.
enum TurnActivity: Equatable {
    case thinking
    /// The tool that started last and hasn't finished: its name, and what it is about, as
    /// shown (a path relative to the session's directory) and whole, for VoiceOver.
    case tool(name: String, about: String, whole: String)
    case approval
    /// A turn at the Mac waits for an answer there: an approval, or a question.
    case waitingAtMac
    case stopping

    var text: String {
        switch self {
        case .thinking: String(localized: "Thinking…")
        case let .tool(name, about, _): Self.running(name, about)
        case .approval: String(localized: "Waiting for your approval")
        case .waitingAtMac: String(localized: "Waiting for your answer at the Mac")
        case .stopping: String(localized: "Stopping…")
        }
    }

    /// In a few words, for the status line: the tool's name only, as its row says what it is
    /// about.
    var brief: String {
        if case let .tool(name, _, _) = self { return Self.running(name, "") }
        return text
    }

    /// What VoiceOver reads: the same, with the tool's path whole.
    var spoken: String {
        if case let .tool(name, _, whole) = self { return Self.running(name, whole) }
        return text
    }

    private static func running(_ name: String, _ about: String) -> String {
        about.isEmpty ? String(localized: "Running \(name)") : String(localized: "Running \(name): \(about)")
    }

    /// The time since the turn started, to the second: "12 s", "3 min 4 s", "1 h 5 min".
    static func elapsed(_ seconds: Int) -> String {
        let s = max(0, seconds)
        if s < 60 { return String(localized: "\(s) s") }
        if s < 3600 { return String(localized: "\(s / 60) min \(s % 60) s") }
        return String(localized: "\(s / 3600) h \(s / 60 % 60) min")
    }

    /// The same for VoiceOver, to the minute so that it doesn't change every second: empty
    /// in the first minute.
    static func spokenElapsed(_ seconds: Int) -> String {
        let minutes = max(0, seconds) / 60
        guard minutes > 0 else { return "" }
        return Duration.seconds(minutes * 60).formatted(.units(allowed: [.hours, .minutes], width: .wide))
    }
}

// How it is laid out

/// How a session's timeline is laid out on screen (docs/spec/07-ios-app.md#session): the
/// tool calls next to each other share one box, the same notice said again in a row shows
/// once with a count, the tool calls of a turn that has ended fold into one line, and so do
/// those next to each other in a turn that runs, but for the one that runs now. In a subagent's log,
/// nothing folds.
enum TimelineEntry: Identifiable {
    /// An instruction, a reply, or a notice with something to do.
    case item(TimelineItem)
    /// A notice, said `times` times in a row.
    case notice(TimelineItem, times: Int)
    /// Tool calls next to each other.
    case tools([TimelineItem])
    /// The tool calls of a turn that ended with a reply, with the text between them; or finished ones
    /// next to each other.
    case folded(Fold)

    var id: String {
        switch self {
        case .item(let item), .notice(let item, _): item.id
        case .tools(let items): "tools-" + (items.first?.id ?? "")
        case .folded(let fold): fold.id
        }
    }

    /// The first item it shows: the same however the calls after it fold.
    var first: String {
        switch self {
        case .item(let item), .notice(let item, _): item.id
        case .tools(let items): items.first?.id ?? ""
        case .folded(let fold): fold.items.first?.id ?? ""
        }
    }

    /// Whether the item `id` is among those it shows.
    func holds(_ id: String) -> Bool {
        switch self {
        case .item(let item), .notice(let item, _): item.id == id
        case .tools(let items): items.contains { $0.id == id }
        case .folded(let fold): fold.items.contains { $0.id == id }
        }
    }

    /// Tool calls, folded: what their line says.
    struct Fold {
        var id: String
        var items: [TimelineItem]
        /// What shows when it is open.
        var entries: [TimelineEntry]
        var tools: Int
        /// The files its edits changed.
        var files: Int
        var added: Int
        var removed: Int
        var failed: Int
        var denied: Int
    }
}

/// An entry as the core says it: how many of the rows it takes, one entry after the other, and
/// what they show.
struct Laid: Decodable {
    private enum What {
        case row, notice, tools
        case fold(TimelineEntry.Fold, holds: [Laid])
    }

    private let what: What
    private let rows: Int

    init(from decoder: any Decoder) throws {
        guard let o = try? CoreObject(decoder) else {
            (what, rows) = (.row, 1)
            return
        }
        if let fold = try o.object("fold") {
            let holds: [Laid] = try fold("holds")
            what = .fold(
                TimelineEntry.Fold(
                    id: try fold("id"), items: [], entries: [], tools: try fold("tools"), files: try fold("files"),
                    added: try fold("added"), removed: try fold("removed"), failed: try fold("failed"), denied: try fold("denied")),
                holds: holds)
            rows = holds.reduce(0) { $0 + $1.rows }
        } else if let times: Int = try o.some("notice") {
            (what, rows) = (.notice, times)
        } else {
            (what, rows) = (.tools, try o("tools"))
        }
    }

    /// What `laid` shows of `items`.
    static func entries(_ laid: [Laid], _ items: ArraySlice<TimelineItem>) -> [TimelineEntry] {
        var at = items.startIndex
        return laid.map { entry in
            defer { at += entry.rows }
            return entry.over(items[at..<at + entry.rows])
        }
    }

    private func over(_ items: ArraySlice<TimelineItem>) -> TimelineEntry {
        switch what {
        case .row: return .item(items[items.startIndex])
        case .notice: return .notice(items[items.startIndex], times: rows)
        case .tools: return .tools(Array(items))
        case .fold(var fold, let holds):
            fold.items = Array(items)
            fold.entries = Self.entries(holds, items)
            return .folded(fold)
        }
    }

    /// In place of `gone` entries from `at` on, `then`.
    struct Splice: Decodable {
        let at: Int
        let gone: Int
        let then: [Laid]
    }
}

// As the core says them

extension TimelineItem: Decodable {
    init(from decoder: any Decoder) throws {
        let o = try CoreObject(decoder)
        id = try o("id")
        at = Date(milliseconds: try o("at"))
        if let user = try o.object("user") {
            let origin: Origin = try user.on("device") ? .device : user.on("mac") ? .pc : ""
            kind = .user(text: try user("text"), origin: origin, attachments: try user.list("attachments"))
        } else if let reply = try o.object("assistant") {
            kind = .assistant(markdown: try reply("markdown"), final: try reply.on("final"))
            // The session is whose timeline it is in.
            files = try reply.object("files").map { ReplyFiles(session: "", seq: try $0("seq"), files: try $0.list("files")) }
        } else if let tool: Tool = try o.some("tool") {
            kind = .tool(tool)
        } else if let notice = try o.object("notice") {
            kind = .notice(try notice("text"), level: NoticeLevel(rawValue: try notice("level")))
            next = try notice.object("next").map { NextStep(title: try $0("title"), next: try $0("next"), hint: try $0.some("hint")) }
        } else {
            let output: CoreObject = try o.object("output") ?? o
            kind = .output(name: try output("name"), markdown: try output("text"), title: try output.some("title"), format: try output.some("format"))
        }
        commandID = try o.some("command_id")
        command = try o.some("command")
        fared(try Fate(o))
    }

    /// What became of a device's instruction.
    struct Fate: Decodable {
        fileprivate let delivery: Delivery?
        fileprivate let failure: FailedPrompt?

        init(from decoder: any Decoder) throws { try self.init(CoreObject(decoder)) }

        fileprivate init(_ o: CoreObject) throws {
            delivery = try o.some("delivery")
            failure = try o.some("failure")
        }
    }

    /// The instruction got that far.
    mutating func fared(_ fate: Fate) { (delivery, failure) = (fate.delivery, fate.failure) }

    /// How its tool call went, or that it runs.
    mutating func ended(_ end: Tool.End) {
        guard case .tool(var tool) = kind else { return }
        tool.end(end)
        kind = .tool(tool)
    }
}

extension TimelineItem.Tool: Decodable {
    init(from decoder: any Decoder) throws {
        let o = try CoreObject(decoder)
        id = try o.some("id")
        named = try o("name")
        summary = try o("summary")
        given = try o.some("input").map(Input.text) ?? .value(.null)
        diff = try o.some("diff")
        diffDetail = try o.some("diff_detail")
        end(try End(o))
    }

    struct End: Decodable {
        fileprivate let ok: Bool?
        fileprivate let untold: Bool
        fileprivate let denied: Bool
        fileprivate let excerpt: String?
        fileprivate let image: Attachment?

        init(from decoder: any Decoder) throws { try self.init(CoreObject(decoder)) }

        fileprivate init(_ o: CoreObject) throws {
            ok = try o.some("ok")
            untold = try o.on("untold")
            denied = try o.on("denied")
            excerpt = try o.some("excerpt")
            image = try o.some("image")
        }
    }

    fileprivate mutating func end(_ end: End) {
        (ok, untold, denied, excerpt, image) = (end.ok, end.untold, end.denied, end.excerpt, end.image)
    }
}

extension JSONValue {
    /// JSON as it was sent.
    init?(text: String) {
        guard let value = try? JSONDecoder().decode(JSONValue.self, from: Data(text.utf8)) else { return nil }
        self = value
    }
}

extension PromptCommand: @retroactive Decodable, CoreJSON {
    public init(from decoder: any Decoder) throws {
        let o = try CoreObject(decoder)
        self.init(name: try o("name"), args: try o.some("args") ?? "")
    }

    var inJSON: JSONValue { .object(["name": .string(name), "args": .string(args)]) }
}

extension Delivery: Decodable {
    init(from decoder: any Decoder) throws {
        guard let name = try? decoder.singleValueContainer().decode(String.self) else {
            self = .queued(position: try CoreObject(decoder).some("queued"))
            return
        }
        self = switch name {
        case "sending": .sending
        case "sent": .sent
        case "delivered": .delivered
        case "unconfirmed": .unconfirmed
        default: .notDelivered
        }
    }
}

extension PendingPrompt: Decodable {
    private enum CodingKeys: String, CodingKey {
        case commandID = "command_id", text, images, delivery, command, failures, partial
    }
}

extension FailedPrompt: Decodable {
    private enum CodingKeys: String, CodingKey { case said = "reason", count, images, partial }
}

extension TurnActivity: Decodable {
    init(from decoder: any Decoder) throws {
        guard let name = try? decoder.singleValueContainer().decode(String.self) else {
            let running = try CoreObject(decoder).object("running")
            self = .tool(name: try running?("name") ?? "", about: try running?("about") ?? "", whole: try running?("whole") ?? "")
            return
        }
        self = switch name {
        case "approval": .approval
        case "waiting_at_mac": .waitingAtMac
        case "stopping": .stopping
        default: .thinking
        }
    }
}

/// One change of the rows: they are the core's, at the same places.
enum RowChange: Decodable {
    case add(TimelineItem)
    case set(Int, TimelineItem)
    case tool(Int, TimelineItem.Tool.End)
    case fate(Int, TimelineItem.Fate)
    case remove(Int)
    case drop(Int)

    init(from decoder: any Decoder) throws {
        let o = try CoreObject(decoder)
        func at<Value: Decodable>(_ name: CoreObject.Name) throws -> (Int, Value) {
            let pair: Pair<Value> = try o(name)
            return (pair.at, pair.value)
        }
        switch o.names.first?.stringValue {
        case "add": self = .add(try o("add"))
        case "set": self = try { let (i, row): (Int, TimelineItem) = try at("set"); return .set(i, row) }()
        case "tool": self = try { let (i, end): (Int, TimelineItem.Tool.End) = try at("tool"); return .tool(i, end) }()
        case "fate": self = try { let (i, fate): (Int, TimelineItem.Fate) = try at("fate"); return .fate(i, fate) }()
        case "remove": self = .remove(try o("remove"))
        default: self = .drop(try o("drop"))
        }
    }
}

/// Two values in a list.
struct Pair<Value: Decodable>: Decodable {
    let at: Int
    let value: Value

    init(from decoder: any Decoder) throws {
        var list = try decoder.unkeyedContainer()
        at = try list.decode(Int.self)
        value = try list.decode(Value.self)
    }
}
