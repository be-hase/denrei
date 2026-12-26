import DenreiKit
import Foundation

/// What runs in the background of a session, what is scheduled in it, and what ended last, for
/// the Background Tasks screen (docs/spec/07-ios-app.md#background-tasks). The Mac is asked
/// only while the screen is open; until it has answered, and on a Mac too old to, there is what
/// the session's summary says.
@MainActor
@Observable
final class BackgroundTasks {
    let host: HostConnection
    let session: SessionModel
    /// As the Mac last listed them.
    private var listed: [SessionTask]?
    /// The Mac only names what runs: it shows no output, and stops nothing by itself.
    private(set) var unsupported = false
    /// Being stopped, or cancelled, until the Mac says how that went.
    private(set) var ending: Set<String> = []

    init(host: HostConnection, session: SessionModel) {
        self.host = host
        self.session = session
    }

    var tasks: [SessionTask] { listed ?? Self.named(in: session.summary) }

    var running: [SessionTask] { tasks.filter { $0.state == .running } }
    var scheduled: [SessionTask] { tasks.filter { $0.state == .scheduled } }
    var finished: [SessionTask] { tasks.filter { $0.state != .running && $0.state != .scheduled } }

    /// What Stop All ends: what runs, but for what the Mac may have started.
    var stoppable: [SessionTask] { running.filter { $0.canStop && $0.by == nil } }

    /// The other schedules that go with `task` when it is cancelled.
    func together(with task: SessionTask) -> Int {
        task.cancel == .together ? scheduled.count { $0.cancel == .together && $0.id != task.id } : 0
    }

    /// What a session's summary names: its background tasks and schedules, and the subagents
    /// its running turn waits for.
    static func named(in summary: SessionSummary) -> [SessionTask] {
        guard summary.section != .ended else { return [] }
        let tasks = summary.background.map { task in
            let kind: SessionTask.Kind = switch task.kind {
            case "schedule": .schedule
            case "subagent": .subagent
            default: .command
            }
            return SessionTask(id: task.id, kind: kind, state: kind == .schedule ? .scheduled : .running,
                               title: task.description, agentType: task.agentType)
        }
        let subagents = summary.subagents.filter { a in !summary.background.contains { $0.id == a.id } }
            .map { SessionTask(id: $0.id, kind: .subagent, state: .running, agentType: $0.agentType) }
        return tasks + subagents
    }

    /// Asks the Mac for the list.
    func load() async {
        guard host.state == .online else { return }
        do {
            let result = try await host.send(.tasksList(session: session.id))
            listed = SessionTask.list(data: result.data)
            unsupported = false
        } catch let failed as HostConnection.CommandFailed where failed.code == "unsupported" {
            unsupported = true
            listed = nil
        } catch {
            // What is shown stays; the connection says what is wrong with it.
        }
    }

    enum Read: Equatable {
        case output(SessionTaskOutput)
        /// The Mac has none.
        case notKept
        /// Not now: asked again.
        case failed
    }

    /// What each subagent was told, did and said, as far as it was read.
    private(set) var logs: [String: SubagentLog] = [:]
    /// The Mac is too old to send it: a subagent's page shows its output, as a command's does.
    private(set) var logsUnsupported = false

    enum LogRead: Equatable {
        /// Taken into `logs`; the subagent's state as it was read.
        case read(SessionTask.State)
        /// The Mac has none, or can't read it.
        case none
        /// Not now: asked again.
        case failed
    }

    /// Reads of a log's latest so far, and the last of them taken in, by subagent: one that
    /// comes after a later one is past.
    private var asks = 0
    private var taken: [String: Int] = [:]

    enum LogPart {
        /// What came since.
        case new
        /// All of the latest page, whatever there is.
        case latest
        /// What comes before what there is.
        case earlier
    }

    /// Its page is closed.
    func forgetLog(_ id: String) { logs[id] = nil }

    /// Reads `part` of the log of subagent `task`.
    func readLog(_ task: SessionTask, _ part: LogPart = .new) async -> LogRead {
        let log = logs[task.id] ?? SubagentLog()
        let asked: SubagentLog.Asked = switch part {
        case .new: log.next
        case .latest: .latest(after: nil)
        case .earlier: log.items.first.map { .before($0.id) } ?? .latest(after: nil)
        }
        asks += 1
        let ask = asks
        do {
            let result = try await host.send(.taskLog(session: session.id, task: task.id, page: asked))
            guard let page = SubagentLog.Page(data: result.data) else { return .failed }
            if part != .earlier {
                guard ask > taken[task.id, default: 0] else { return .failed }
                taken[task.id] = ask
            }
            logs[task.id, default: SubagentLog()].take(page, asked: asked)
            return .read(page.state)
        } catch let failed as HostConnection.CommandFailed {
            if failed.code == "unsupported" { logsUnsupported = true }
            return ["unsupported", "unavailable", "not_found"].contains(failed.code) ? .none : .failed
        } catch {
            return .failed
        }
    }

    func read(_ task: SessionTask) async -> Read {
        do {
            let result = try await host.send(.taskOutput(session: session.id, task: task.id))
            return SessionTaskOutput(data: result.data).map(Read.output) ?? .failed
        } catch let failed as HostConnection.CommandFailed where failed.code == "no_output" || failed.code == "not_found" {
            return .notKept
        } catch {
            return .failed
        }
    }

    /// Stops `task`; what went wrong, if something did.
    func stop(_ task: SessionTask) async -> String? { await stop([task]) }

    /// Stops `tasks`, those the user was asked about, each by its id: one begun since goes on. What
    /// went wrong, if something did.
    func stop(_ tasks: [SessionTask]) async -> String? {
        let ids = Set(tasks.map(\.id))
        ending.formUnion(ids)
        defer { ending.subtract(ids) }
        // Side by side: the Mac answers each once it is over.
        let stops = tasks.map { task in
            Task { () -> String? in
                do {
                    try await host.send(.taskStop(session: session.id, task: task.id, mac: task.by != nil))
                    return nil
                } catch {
                    return error.userText
                }
            }
        }
        var problem: String?
        for stop in stops {
            let said = await stop.value
            problem = problem ?? said
        }
        await load()
        return problem
    }

    /// Cancels schedule `task`: what the Mac says of it, or what went wrong.
    func cancel(_ task: SessionTask) async -> (said: MacText?, problem: String?) {
        ending.insert(task.id)
        defer { ending.remove(task.id) }
        do {
            let result = try await host.send(.scheduleCancel(session: session.id, task: task.id))
            await load()
            return (result.message, nil)
        } catch {
            await load()
            return (nil, error.userText)
        }
    }
}

extension SubagentLog {
    /// As rows of a timeline, but for what it was told. The last thing it said is its final
    /// reply.
    static func rows(_ items: ArraySlice<Item>, last: String?) -> [TimelineItem] {
        items.compactMap { item in
            let kind: TimelineItem.Kind
            switch item.content {
            case .prompt: return nil
            case .text(let text): kind = .assistant(markdown: text, final: item.id == last)
            case .tool(let tool):
                kind = .tool(TimelineItem.Tool(
                    id: item.id, name: tool.name, summary: tool.summary, input: tool.input, diff: tool.diff,
                    diffDetail: tool.diffDetail, ok: tool.ok, excerpt: tool.excerpt, untold: tool.ok == nil && !tool.open))
            }
            return TimelineItem(id: item.id, at: item.at ?? .distantPast, kind: kind)
        }
    }

    /// What is shown, in order: what it was told each by itself, and between them what it did
    /// and said.
    enum Part: Identifiable {
        case prompt(id: String, text: String)
        case entry(TimelineEntry)

        var id: String {
            switch self {
            case .prompt(let id, _): id
            case .entry(let entry): entry.id
            }
        }

        /// The first item it shows.
        var first: String {
            switch self {
            case .prompt(let id, _): id
            case .entry(let entry): entry.first
            }
        }

        func holds(_ id: String) -> Bool {
            switch self {
            case .prompt(let prompt, _): prompt == id
            case .entry(let entry): entry.holds(id)
            }
        }
    }

    var parts: [Part] {
        var parts: [Part] = []
        var start = items.startIndex
        func add(upTo end: Int) {
            parts += TimelineEntry.group(Self.rows(items[start..<end], last: items.last?.id)[...]).map(Part.entry)
        }
        for (index, item) in items.enumerated() {
            guard case .prompt(let text) = item.content else { continue }
            add(upTo: index)
            parts.append(.prompt(id: item.id, text: text))
            start = index + 1
        }
        add(upTo: items.endIndex)
        return parts
    }
}

extension SessionTask {
    var symbol: String {
        switch kind {
        case .command: "terminal"
        case .subagent: "person.2"
        case .schedule: "clock"
        case .other: "square.stack.3d.up"
        }
    }

    /// What it is, in a word or two: "Command", "Subagent (Explore)".
    var kindText: String {
        switch kind {
        case .command: String(localized: "Command", comment: "A command line that runs in the background")
        case .subagent: agentType.map { String(localized: "Subagent (\($0))") } ?? String(localized: "Subagent")
        case .schedule: String(localized: "Scheduled")
        case .other: String(localized: "Background task")
        }
    }

    /// Its title, or what it is.
    var name: String { title.isEmpty ? kindText : title }

    /// How it goes, or how it ended.
    var stateText: String {
        switch state {
        case .running: String(localized: "Running")
        case .scheduled: String(localized: "Scheduled")
        case .done: String(localized: "Done")
        case .failed: exit.map { String(localized: "Failed (exit code \($0))") } ?? String(localized: "Failed")
        case .stopped: String(localized: "Stopped")
        case .ended: String(localized: "Ended", comment: "A background task, when how it ended isn't known")
        }
    }

    var byText: String? {
        switch by {
        case nil: nil
        case .mac: String(localized: "Started at the Mac")
        case .unsure: String(localized: "May have been started at the Mac")
        }
    }

    /// How long it has run by `now`, or ran.
    func elapsed(at now: Date) -> String? {
        guard let startedAt, let end = state == .running ? now : endedAt else { return nil }
        return TurnActivity.elapsed(Int(end.timeIntervalSince(startedAt).rounded()))
    }

    /// A subagent that runs: "12 tools", and "Running Grep".
    var workText: String? {
        guard state == .running, let calls, calls > 0 else { return nil }
        return [String(localized: "\(calls) tools"),
                tool.map { String(localized: "Running \($0)", comment: "A tool that a subagent runs right now") }]
            .compactMap { $0 }.joined(separator: " · ")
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
