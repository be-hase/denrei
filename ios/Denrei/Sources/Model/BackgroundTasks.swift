import DenreiKit
import Foundation

/// What runs in the background of a session, what is scheduled in it, and what ended last, for
/// the Background Tasks screen (docs/spec/07-ios-app.md#background-tasks), as the core in Rust says
/// (`daemon/crates/denrei-app/src/tasks.rs`). The Mac is asked only while the screen is open; until
/// it has answered, and on a Mac too old to, there is what the session's summary says.
@MainActor
@Observable
final class BackgroundTasks: Identifiable {
    let host: HostConnection
    let session: SessionModel
    /// Which opening of the screen it is to the core.
    @ObservationIgnored private var n: Int64 = 0
    private var sheet = Sheet()
    /// What each subagent was told, did and said, as far as it was read.
    private(set) var logs: [String: SubagentLog] = [:]

    init(host: HostConnection, session: SessionModel) {
        self.host = host
        self.session = session
        n = session.did(CoreCall("tasks_opened")) ?? 0
    }

    /// The screen is closed.
    func close() { did("closed") }

    var tasks: [SessionTask] { sheet.listed ?? session.tasks }

    var running: [SessionTask] { tasks.filter { $0.state == .running } }
    var scheduled: [SessionTask] { tasks.filter { $0.state == .scheduled } }
    var finished: [SessionTask] { tasks.filter { $0.state != .running && $0.state != .scheduled } }

    /// What Stop All ends: what runs, but for what the Mac may have started.
    var stoppable: [SessionTask] { tasks.filter(\.stopAll) }
    /// The Mac only names what runs: it shows no output, and stops nothing by itself.
    var unsupported: Bool { sheet.unsupported }
    /// Being stopped, or cancelled, until the Mac says how that went.
    var ending: Set<String> { sheet.ending }
    /// The Mac is too old to send logs: a subagent's page shows its output, as a command's does.
    var logsUnsupported: Bool { sheet.logsUnsupported }

    /// Asks the Mac for the list.
    func load() async {
        guard host.state == .online else { return }
        do {
            let result = try await host.send(.tasksList(session: session.id))
            did("listed", ["data": resultData(result.data)])
        } catch {
            did("not_listed", ["code": Self.code(error)])
        }
    }

    enum Read: Equatable {
        case output(TaskOutput)
        /// The log was taken into `logs`; the subagent's state as it was read.
        case logged(SessionTask.State)
        /// The Mac has none.
        case notKept
        /// Not now: asked again.
        case failed
    }

    enum LogPart: String {
        /// What came since.
        case new
        /// All of the latest page, whatever there is.
        case latest
        /// What comes before what there is.
        case earlier
    }

    /// Its page is closed.
    func forgetLog(_ id: String) {
        did("log_closed", ["task": id])
        logs[id] = nil
    }

    /// Reads `part` of the log of subagent `task`.
    func readLog(_ task: SessionTask, _ part: LogPart = .new) async -> Read {
        guard let asked = did("ask_log", ["task": task.id, "part": part.rawValue])?.asked else { return .failed }
        let said: Answer?
        do {
            let result = try await host.send(.taskLog(
                session: session.id, task: task.id, page: asked.before.map { .before($0) } ?? .latest(after: asked.after)))
            let data = result.data.flatMap { try? JSONEncoder().encode($0) }
            said = did("log", ["asked": asked, "data": data.map { String(decoding: $0, as: UTF8.self) }])
        } catch {
            said = did("no_log", ["code": Self.code(error)])
        }
        if let change = said?.log { logs[task.id, default: SubagentLog()].take(change) }
        return said?.read ?? .failed
    }

    func read(_ task: SessionTask) async -> Read {
        do {
            let result = try await host.send(.taskOutput(session: session.id, task: task.id))
            return did("output", ["data": resultData(result.data)])?.read ?? .failed
        } catch {
            return did("no_output", ["code": Self.code(error)])?.read ?? .failed
        }
    }

    /// Stops `task`; what went wrong, if something did.
    func stop(_ task: SessionTask) async -> String? { await stop([task]) }

    /// Stops `tasks`, those the user was asked about, each by its id: one begun since goes on. What
    /// went wrong, if something did.
    func stop(_ tasks: [SessionTask]) async -> String? {
        await ending(tasks) {
            // Side by side: the Mac answers each once it is over.
            let stops = tasks.map { task in
                Task { () -> String? in
                    do {
                        try await host.send(.taskStop(session: session.id, task: task.id, mac: task.by != nil))
                        return nil
                    } catch {
                        return error.words().text
                    }
                }
            }
            var problem: String?
            for stop in stops {
                let said = await stop.value
                problem = problem ?? said
            }
            return problem
        }
    }

    /// Cancels schedule `task`: what the Mac says of it, or what went wrong.
    func cancel(_ task: SessionTask) async -> (said: MacText?, problem: String?) {
        await ending([task]) {
            do {
                return (try await host.send(.scheduleCancel(session: session.id, task: task.id)).message, nil)
            } catch {
                return (nil, error.words().text)
            }
        }
    }

    private func ending<Outcome>(_ tasks: [SessionTask], _ end: () async -> Outcome) async -> Outcome {
        let ids = tasks.map(\.id)
        did("ending", ["ids": ids])
        defer { did("ended", ["ids": ids]) }
        let outcome = await end()
        await load()
        return outcome
    }

    private static func code(_ error: any Error) -> String? { (error as? HostConnection.CommandFailed)?.code }

    // MARK: What the core says

    /// Has the core do `what`, and shows what changed. What it says of it.
    @discardableResult
    private func did(_ what: String, _ fields: KeyValuePairs<String, (any CoreJSON)?> = [:]) -> Answer? {
        let said: Answer? = session.did(CoreCall("tasks", ["n": n, "what": CoreCall(what, fields)]))
        if let now = said?.sheet { sheet = now }
        return said
    }

    private struct Answer: Decodable {
        /// What the screen shows, when that is another now.
        let sheet: Sheet?
        let asked: Asked?
        let read: Read?
        let log: SubagentLog.Change?
    }

    private struct Sheet: Decodable {
        /// As the Mac last listed them.
        var listed: [SessionTask]?
        var unsupported = false
        var ending: Set<String> = []
        var logsUnsupported = false

        init() {}

        private enum CodingKeys: String, CodingKey { case listed, unsupported, ending, logsUnsupported = "logs_unsupported" }
    }

    /// The part of a log the Mac is asked for: what comes after an item (or the latest), or right
    /// before one. The core gets it back with the answer.
    private struct Asked: Decodable, CoreJSON {
        let task: String
        let n: Int64
        let earlier: Bool
        let after: String?
        let before: String?

        var inJSON: JSONValue { CoreFields(["task": task, "n": n, "earlier": earlier, "after": after, "before": before]).inJSON }
    }
}

extension BackgroundTasks.Read: Decodable {
    init(from decoder: any Decoder) throws {
        if let name = try? decoder.singleValueContainer().decode(String.self) {
            self = name == "none" ? .notKept : .failed
            return
        }
        let o = try CoreObject(decoder)
        self = if let output: TaskOutput = try o.some("output") { .output(output) } else { .logged(try o("logged")) }
    }
}

/// The end of what a task wrote: plain text, masked by the Mac.
struct TaskOutput: Equatable, Decodable {
    let text: String
    /// There was more before it.
    let truncated: Bool
    /// It isn't text.
    let binary: Bool
    /// The task's state as it was read.
    let state: SessionTask.State
}

/// What a subagent was told, did and said, as far as this device has it. What it was told is a
/// user's row.
struct SubagentLog {
    private(set) var items: [TimelineItem] = []
    private(set) var entries: [TimelineEntry] = []
    /// There is more before the first item, and room for it.
    private(set) var earlier = false

    /// Other rows in place of `gone` of them from `at` on, and how all of them are laid out.
    fileprivate struct Change: Decodable {
        let at: Int
        let gone: Int
        let then: [TimelineItem]
        let layout: [Laid]
        let earlier: Bool
    }

    fileprivate mutating func take(_ change: Change) {
        items.replaceSubrange(change.at..<change.at + change.gone, with: change.then)
        entries = Laid.entries(change.layout, items[...])
        earlier = change.earlier
    }
}

/// A command or subagent the agent runs beside its turn, one that did, or a prompt it scheduled.
struct SessionTask: Identifiable, Equatable {
    enum Kind: String, Decodable { case command, subagent, schedule, other }

    enum State: String, Decodable {
        case running, scheduled, done, failed, stopped
        /// How it ended isn't known.
        case ended
    }

    enum Starter: String, Decodable {
        case mac
        /// It may have been the Mac.
        case unsure
    }

    enum Cancel: String, Decodable {
        /// With every other schedule that says so.
        case together
        /// The agent is asked to, in a turn.
        case ask
    }

    let id: String
    let kind: Kind
    private(set) var state: State
    private let named: Said
    private let what: Said
    private var goes: Said
    private let startedBy: Said?
    private var work: Said?
    /// The command line, when it is more than its name says.
    let command: String?
    let agentType: String?
    let startedAt: Date?
    let endedAt: Date?
    /// A schedule: when it comes next, and whether it comes again and again.
    let nextAt: Date?
    let recurring: Bool
    private(set) var canStop: Bool
    /// Who started it, when it isn't the session.
    let by: Starter?
    let cancel: Cancel?
    /// The other schedules that go with it when it is cancelled.
    let together: Int
    /// Stop All ends it.
    let stopAll: Bool
    private let does: Said?
    /// It is asked about before it is stopped or cancelled.
    let asks: Bool
    private let asked: Said?

    /// Its title, or what it is.
    var name: String { named.text }
    /// What it is, in a word or two: "Command", "Subagent (Explore)".
    var kindText: String { what.text }
    /// How it goes, or how it ended.
    var stateText: String { goes.text }
    var byText: String? { startedBy?.text }
    /// A subagent that runs: "12 tools", and "Running Grep".
    var workText: String? { work?.text }
    /// What stopping or cancelling it does besides.
    var effect: String? { does?.text }
    /// What is asked before that.
    var question: String { asked?.text ?? "" }

    /// It left the list while it ran: how it ended isn't known.
    mutating func gone() {
        (state, goes, work, canStop) = (.ended, .known("Ended", []), nil, false)
    }

    var symbol: String {
        switch kind {
        case .command: "terminal"
        case .subagent: "person.2"
        case .schedule: "clock"
        case .other: "square.stack.3d.up"
        }
    }

    /// How long it has run by `now`, or ran.
    func elapsed(at now: Date) -> String? {
        guard let startedAt, let end = state == .running ? now : endedAt else { return nil }
        return TurnActivity.elapsed(Int(end.timeIntervalSince(startedAt).rounded()))
    }

    /// "Today at 4:17", or only the time.
    static func when(_ date: Date, dated: Bool) -> String {
        let f = DateFormatter()
        f.doesRelativeDateFormatting = true
        f.dateStyle = dated ? .medium : .none
        f.timeStyle = .short
        return f.string(from: date)
    }

    /// A schedule: when it comes next, and whether it comes again.
    var scheduleText: String {
        [nextAt.map { Self.when($0, dated: true) }, recurring ? String(localized: "Repeats") : nil]
            .compactMap { $0 }.joined(separator: " · ")
    }
}

extension SessionTask: Decodable {
    init(from decoder: any Decoder) throws {
        let o = try CoreObject(decoder)
        id = try o("id")
        kind = try o("kind")
        state = try o("state")
        named = try o("name")
        what = try o("what")
        goes = try o("goes")
        startedBy = try o.some("started_by")
        work = try o.some("work")
        command = try o.some("command")
        agentType = try o.some("agent_type")
        startedAt = try o.time("started_at")
        endedAt = try o.time("ended_at")
        nextAt = try o.time("next_at")
        recurring = try o.on("recurring")
        canStop = try o.on("can_stop")
        by = try o.some("by")
        cancel = try o.some("cancel")
        together = try o.some("together") ?? 0
        stopAll = try o.on("stop_all")
        does = try o.some("effect")
        asks = try o.on("asks")
        asked = try o.some("question")
    }
}
