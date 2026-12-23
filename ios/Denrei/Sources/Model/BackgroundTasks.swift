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
    func stop(_ task: SessionTask) async -> String? {
        await end([task], .taskStop(session: session.id, task: task.id, mac: task.by != nil)).problem
    }

    /// Stops all that runs and is the session's.
    func stopAll() async -> String? {
        await end(stoppable, .taskStop(session: session.id)).problem
    }

    /// Cancels schedule `task`: what the Mac says of it, or what went wrong.
    func cancel(_ task: SessionTask) async -> (said: MacText?, problem: String?) {
        await end([task], .scheduleCancel(session: session.id, task: task.id))
    }

    private func end(_ tasks: [SessionTask], _ op: Command.Op) async -> (said: MacText?, problem: String?) {
        let ids = Set(tasks.map(\.id))
        ending.formUnion(ids)
        defer { ending.subtract(ids) }
        do {
            let result = try await host.send(op)
            await load()
            return (result.message, nil)
        } catch {
            await load()
            return (nil, error.userText)
        }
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
