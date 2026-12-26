import DenreiKit
import SwiftUI

/// What runs in the background of a session now, what is scheduled in it, and what has ended,
/// each with a page of its own (docs/spec/07-ios-app.md#background-tasks).
struct BackgroundTasksSheet: View {
    let session: SessionModel
    @State private var tasks: BackgroundTasks
    /// Stop All, while it is confirmed, and what it stops: what there was as it was tapped.
    @State private var stoppingAll = false
    @State private var asked: [SessionTask] = []
    @State private var problem: String?
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase

    init(host: HostConnection, session: SessionModel) {
        self.session = session
        _tasks = State(initialValue: BackgroundTasks(host: host, session: session))
    }

    /// How often the Mac is asked for the list while a subagent runs.
    private static let every = Duration.seconds(3)

    /// The Mac is asked again as any of this changes, and otherwise only while a subagent runs.
    private struct Asked: Equatable {
        var online: Bool
        var active: Bool
        var background: [DenreiKit.BackgroundTask]
        var subagents: [Subagent]
    }

    var body: some View {
        NavigationStack {
            List {
                if !tasks.running.isEmpty { running }
                if !tasks.scheduled.isEmpty {
                    Section("Scheduled") { rows(tasks.scheduled) }
                }
                if !tasks.finished.isEmpty {
                    Section("Finished") { rows(tasks.finished) }
                }
            }
            .overlay {
                if tasks.tasks.isEmpty {
                    ContentUnavailableView {
                        Label("Nothing in the Background", systemImage: "square.stack.3d.up")
                    } description: {
                        Text("Commands and subagents that go on beside a turn show here.")
                    }
                }
            }
            .navigationTitle("Background Tasks")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) { Button(role: .close) { dismiss() } }
            }
            .navigationDestination(for: String.self) { id in
                TaskPage(tasks: tasks, id: id, close: { dismiss() })
            }
        }
        .presentationDetents([.medium, .large])
        .task(id: Asked(online: tasks.host.state == .online, active: scenePhase == .active,
                        background: session.summary.background, subagents: session.summary.subagents)) {
            guard scenePhase == .active else { return }
            await tasks.load()
            // How far the subagents are, which no summary says.
            while !tasks.unsupported, tasks.running.contains(where: { $0.kind == .subagent }) {
                try? await Task.sleep(for: Self.every)
                if Task.isCancelled { return }
                await tasks.load()
            }
        }
        .alert("Couldn't do that", isPresented: Binding(get: { problem != nil }, set: { if !$0 { problem = nil } })) {
            Button("OK") {}
        } message: {
            Text(problem ?? "")
        }
    }

    /// What runs, by what it is, and Stop All, which is for both.
    @ViewBuilder private var running: some View {
        let subagents = tasks.running.filter { $0.kind == .subagent }
        let commands = tasks.running.filter { $0.kind != .subagent }
        if !subagents.isEmpty {
            Section("Subagents") { rows(subagents) }
        }
        if !commands.isEmpty {
            Section("Commands") { rows(commands) }
        }
        if tasks.stoppable.count > 1 {
            Section { stopAll }
        }
    }

    private var stopAll: some View {
        Button("Stop All", role: .destructive) {
            asked = tasks.stoppable
            stoppingAll = true
        }
        .disabled(tasks.host.state != .online || !tasks.ending.isEmpty)
        .confirmationDialog("Stop \(asked.count) tasks?", isPresented: $stoppingAll, titleVisibility: .visible) {
            Button("Stop All", role: .destructive) {
                Task { problem = await tasks.stop(asked) }
            }
        } message: {
            Text("The work under way in them is lost. The session goes on.")
        }
    }

    private func rows(_ list: [SessionTask]) -> some View {
        ForEach(list) { task in
            if tasks.unsupported {
                // The Mac tells no more of it than this.
                TaskRow(task: task, ending: false)
            } else {
                NavigationLink(value: task.id) { TaskRow(task: task, ending: tasks.ending.contains(task.id)) }
                    .swipeActions(allowsFullSwipe: false) {
                        if task.canStop, task.by == nil, tasks.host.state == .online {
                            Button("Stop", role: .destructive) {
                                Task { problem = await tasks.stop(task) }
                            }
                        }
                    }
            }
        }
    }
}

/// One task: what it does, and under it how far it is, or how it ended.
private struct TaskRow: View {
    let task: SessionTask
    let ending: Bool

    var body: some View {
        Label {
            VStack(alignment: .leading, spacing: 2) {
                Text(task.name).lineLimit(2)
                Group {
                    if task.state == .running {
                        TimelineView(.periodic(from: task.startedAt ?? .now, by: 1)) { context in
                            Text(detail(at: context.date)).monospacedDigit()
                        }
                    } else {
                        Text(detail(at: .now))
                    }
                }
                .font(.footnote)
                .foregroundStyle(.secondary)
            }
        } icon: {
            Image(systemName: icon).foregroundStyle(task.state == .failed ? AnyShapeStyle(Color.badText) : AnyShapeStyle(.secondary))
        }
        .accessibilityElement(children: .combine)
    }

    private var icon: String {
        switch task.state {
        case .done: "checkmark.circle"
        case .failed: "xmark.circle"
        case .stopped: "stop.circle"
        case .running, .scheduled, .ended: task.symbol
        }
    }

    private func detail(at now: Date) -> String {
        let parts: [String?] = switch task.state {
        case .running:
            // What it is, its section says.
            [ending ? String(localized: "Stopping…") : task.agentType, task.elapsed(at: now),
             ending ? nil : task.workText, task.byText]
        case .scheduled:
            [task.scheduleText]
        default:
            [task.stateText, task.elapsed(at: now),
             task.endedAt.map { SessionTask.when($0, dated: !Calendar.current.isDateInToday($0)) }]
        }
        let known = parts.compactMap { $0 }.filter { !$0.isEmpty }
        return known.isEmpty ? task.stateText : known.joined(separator: " · ")
    }
}

/// One task by itself: what it does, what it wrote, and Stop; or a schedule, and what
/// cancelling it does.
private struct TaskPage: View {
    let tasks: BackgroundTasks
    let id: String
    /// Closes the sheet.
    let close: () -> Void
    /// As it was last listed: it may leave the list while its page is open.
    @State private var last: SessionTask?
    @State private var read: BackgroundTasks.Read?
    /// A subagent whose log the Mac doesn't have: its page shows its output, as a command's.
    @State private var noLog = false
    @State private var readingEarlier = false
    /// Which rows of a subagent's log there are.
    @State private var laidOut = LaidOutEnd()
    /// The tool calls in it whose details show.
    @State private var openTools = OpenTools()
    @State private var problem: String?
    @State private var asking = false
    /// What the Mac said of a cancel still to come.
    @State private var said: String?
    @Environment(\.dismiss) private var dismiss
    @Environment(\.scenePhase) private var scenePhase

    /// How often the output is read again while the task runs.
    private static let every = Duration.seconds(2)

    private var task: SessionTask? { tasks.tasks.first { $0.id == id } ?? last }

    private struct Reading: Equatable {
        var running: Bool
        var active: Bool
        var known: Bool
    }

    var body: some View {
        ScrollViewReader { proxy in page(proxy) }
    }

    private func page(_ proxy: ScrollViewProxy) -> some View {
        let parts = tasks.logs[id]?.parts ?? []
        let start = laidOut.start(of: parts.map(\.first)) { id in parts.lastIndex { $0.holds(id) } }
        return ScrollView {
            if let task, showsLog(task) {
                log(task, parts[start...], all: start == 0, proxy)
                    .background(ScrollViewFinder(laidOut: laidOut))
            } else if let task {
                VStack(alignment: .leading, spacing: 16) {
                    if task.kind != .schedule {
                        if let command = task.command {
                            block("Command", command)
                        }
                        output(task)
                    }
                }
                .padding([.horizontal, .bottom])
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        }
        // The end of the output, as it grows; a short page starts at its top.
        .defaultScrollAnchor(.bottom)
        .defaultScrollAnchor(.top, for: .alignment)
        .modifier(LaysOutEarlier(laidOut: laidOut))
        .navigationTitle(task?.kindText ?? "")
        .navigationBarTitleDisplayMode(.inline)
        // What it is and how it goes stays in sight over a long output.
        .safeAreaInset(edge: .top, spacing: 0) {
            if let task { head(task).padding().background(.background) }
        }
        .safeAreaInset(edge: .bottom) {
            if let task { actions(task) }
        }
        .onChange(of: tasks.tasks.first { $0.id == id }, initial: true) { _, now in
            // A schedule that was cancelled: nothing is left to show.
            if now == nil, last?.kind == .schedule { dismiss() }
            // One the turn waited for leaves no trace as it ends.
            if now == nil, last?.state == .running {
                last?.state = .ended
                last?.canStop = false
            }
            if let now { last = now }
        }
        .task(id: Reading(running: task?.state == .running,
                          active: scenePhase == .active && tasks.host.state == .online, known: task != nil)) {
            await follow()
        }
        .onDisappear { tasks.forgetLog(id) }
        .alert("Couldn't do that", isPresented: Binding(get: { problem != nil }, set: { if !$0 { problem = nil } })) {
            Button("OK") {}
        } message: {
            Text(problem ?? "")
        }
    }

    private func showsLog(_ task: SessionTask) -> Bool {
        task.kind == .subagent && !tasks.logsUnsupported && (!noLog || tasks.logs[task.id] != nil)
    }

    /// Reads what the subagent did since while it runs and the page is in front, and the last of
    /// it once it has ended. While the Mac has no log of it, its output is read, and the log is
    /// asked for again.
    private func followLog(_ task: SessionTask) async {
        let running = task.state == .running
        var reads = 0
        while !Task.isCancelled {
            // All of the latest page first, now and then, and at the end: what Codex lists late may
            // belong before what is known.
            let now = await tasks.readLog(task, running && reads % 10 != 0 ? .new : .latest)
            if Task.isCancelled { return }
            switch now {
            case .read(let state):
                noLog = false
                reads += 1
                if !running { return }
                // Over by now, which the summary may not have said.
                if state != .running { await tasks.load() }
            case .none:
                noLog = true
                if !running || tasks.logsUnsupported { return }
                if case .output(let output) = await tasks.read(task) { read = .output(output) }
            case .failed:
                break
            }
            try? await Task.sleep(for: Self.every)
        }
    }

    /// Reads the output while the task runs and the page is in front. Once it has ended, the
    /// Mac may still be reading the last of it: it is asked a few times.
    private func follow() async {
        guard let task, task.kind != .schedule, scenePhase == .active, tasks.host.state == .online else { return }
        if task.kind == .subagent, !tasks.logsUnsupported {
            await followLog(task)
            if Task.isCancelled || showsLog(task) { return }
        }
        let running = task.state == .running
        var tries = 4
        while running || tries > 0 {
            let now = await tasks.read(task)
            if Task.isCancelled { return }
            if case .output = now {
                read = now
                if !running { return }
                // Over by now, which the summary may not have said (it names the first 16).
                if case .output(let output) = now, output.state != .running { await tasks.load() }
            } else if read == nil {
                // What was read before stays.
                read = now
            }
            tries -= 1
            try? await Task.sleep(for: Self.every)
            if Task.isCancelled { return }
        }
    }

    private func head(_ task: SessionTask) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(task.name)
                .font(task.command == nil && task.kind == .command
                    ? .system(.subheadline, design: .monospaced) : .headline)
                .lineLimit(task.kind == .schedule ? nil : 4)
                .textSelection(.enabled)
            TimelineView(.periodic(from: task.startedAt ?? .now, by: 1)) { context in
                let parts = task.kind == .schedule
                    ? [task.scheduleText] : [task.stateText, task.elapsed(at: context.date), task.workText, task.byText]
                Text(parts.compactMap { $0 }.joined(separator: " · "))
                    .monospacedDigit()
            }
            .font(.footnote)
            .foregroundStyle(task.state == .failed ? AnyShapeStyle(Color.badText) : AnyShapeStyle(.secondary))
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .accessibilityElement(children: .combine)
    }

    /// What a subagent was told, did and said, as a conversation shows it. `all`: `parts` are all that
    /// was read.
    @ViewBuilder
    private func log(_ task: SessionTask, _ parts: ArraySlice<SubagentLog.Part>, all: Bool, _ proxy: ScrollViewProxy) -> some View {
        VStack(alignment: .leading, spacing: 12) {
            if let log = tasks.logs[task.id] {
                if log.earlier, all {
                    Button {
                        readEarlier(task, proxy)
                    } label: {
                        if readingEarlier { ProgressView() } else { Text("Show Earlier") }
                    }
                    .font(.footnote)
                    .frame(maxWidth: .infinity)
                    .disabled(readingEarlier || tasks.host.state != .online)
                }
                if log.items.isEmpty {
                    note(task.state == .running ? "It hasn't written anything yet." : "It wrote nothing.")
                }
                ForEach(parts) { row($0) }
            } else if tasks.host.state == .online {
                ProgressView().frame(maxWidth: .infinity)
            }
        }
        .padding([.horizontal, .bottom])
        .frame(maxWidth: .infinity, alignment: .leading)
        .opensTools(openTools)
    }

    @ViewBuilder
    private func row(_ part: SubagentLog.Part) -> some View {
        switch part {
        case .prompt(_, let text): ToldCard(text: text)
        case .entry(.tools(let items)): ToolGroup(items: items, cwd: tasks.session.summary.cwd)
        case .entry(.item(let item)): TimelineRow(item: item)
        case .entry: EmptyView()
        }
    }

    /// What was at the top stays there, under what comes before it.
    private func readEarlier(_ task: SessionTask, _ proxy: ScrollViewProxy) {
        let top = tasks.logs[task.id]?.parts.first?.id
        readingEarlier = true
        Task {
            _ = await tasks.readLog(task, .earlier)
            readingEarlier = false
            if let top { proxy.scrollTo(top, anchor: .top) }
            laidOut.extendInPlace()
        }
    }

    @ViewBuilder
    private func output(_ task: SessionTask) -> some View {
        switch read {
        case nil:
            if tasks.host.state == .online { ProgressView().frame(maxWidth: .infinity) }
        case .output(let output) where output.binary:
            note("What it wrote isn't text.")
        case .output(let output) where output.text.isEmpty:
            note(task.state == .running ? "It hasn't written anything yet." : "It wrote nothing.")
        case .output(let output):
            VStack(alignment: .leading, spacing: 6) {
                if output.truncated { note("Only the end is shown.") }
                block("Output", output.text)
            }
        case .notKept:
            note("What it wrote wasn't kept.")
        case .failed:
            note("Its output can't be read now.")
        }
    }

    private func note(_ text: LocalizedStringKey) -> some View {
        Text(text).font(.footnote).foregroundStyle(.secondary)
    }

    /// Text as it was written, wrapped.
    private func block(_ title: LocalizedStringKey, _ text: String) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(title).font(.caption2).foregroundStyle(.secondary)
            Text(verbatim: text)
                .font(.system(.footnote, design: .monospaced))
                .textSelection(.enabled)
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.fill.tertiary, in: RoundedRectangle(cornerRadius: 8))
    }

    /// Stop, or Cancel Schedule, under what it does.
    @ViewBuilder
    private func actions(_ task: SessionTask) -> some View {
        if task.canStop || task.cancel != nil {
            let ending = tasks.ending.contains(task.id)
            VStack(spacing: 8) {
                if let effect = said ?? effect(of: task) {
                    Text(effect)
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.center)
                }
                Button(role: .destructive) {
                    if task.by != nil || tasks.together(with: task) > 0 { asking = true } else { end(task) }
                } label: {
                    Group {
                        if ending { ProgressView() } else { Text(task.cancel == nil ? "Stop" : "Cancel Schedule") }
                    }
                    .frame(maxWidth: .infinity)
                }
                .buttonStyle(.bordered)
                .controlSize(.large)
                .disabled(ending || said != nil || tasks.host.state != .online)
                .confirmationDialog(question(task), isPresented: $asking, titleVisibility: .visible) {
                    Button(task.cancel == nil ? "Stop" : "Cancel All", role: .destructive) { end(task) }
                }
            }
            .padding()
            .background(.bar)
        }
    }

    /// What the button does besides what it says.
    private func effect(of task: SessionTask) -> String? {
        switch task.cancel {
        case .together:
            let others = tasks.together(with: task)
            return others > 0
                ? String(localized: "Claude Code cancels the ones it set itself all together: this one and \(others) more.") : nil
        case .ask:
            return String(localized: "Claude is asked to cancel it, as an instruction in the session.")
        case nil:
            if task.by != nil { return String(localized: "Stopping it here stops it at the Mac too.") }
            // A subagent's or command's end goes to Claude, which may go on with it.
            return tasks.session.summary.agent == .claude
                ? String(localized: "Claude is told, and may answer.") : nil
        }
    }

    private func question(_ task: SessionTask) -> LocalizedStringKey {
        if task.cancel != nil { return "Cancel \(tasks.together(with: task) + 1) schedules?" }
        return task.by == .mac ? "Stop what was started at the Mac?" : "Stop what may have been started at the Mac?"
    }

    private func end(_ task: SessionTask) {
        Task {
            guard task.kind == .schedule else {
                problem = await tasks.stop(task)
                return
            }
            let r = await tasks.cancel(task)
            problem = r.problem
            guard r.problem == nil else { return }
            if task.cancel == .ask {
                // It goes on in the session.
                close()
            } else {
                // The page goes as the schedule does.
                said = r.said?.userText
                // Still there after a while: it can be tried again.
                try? await Task.sleep(for: .seconds(10))
                if r.said?.code != "schedule_after_turn" { said = nil }
            }
        }
    }
}

/// What a subagent was told: its first lines, and all of it once tapped.
private struct ToldCard: View {
    let text: String
    @State private var open = false

    var body: some View {
        Button {
            withAnimation { open.toggle() }
        } label: {
            VStack(alignment: .leading, spacing: 6) {
                Text("Instruction").font(.caption2).foregroundStyle(.secondary)
                Text(verbatim: text)
                    .font(.footnote)
                    .lineLimit(open ? nil : 5)
                    .multilineTextAlignment(.leading)
            }
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(.fill.tertiary, in: RoundedRectangle(cornerRadius: 12))
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityHint(open ? "Hides the details" : "Shows the details")
    }
}
