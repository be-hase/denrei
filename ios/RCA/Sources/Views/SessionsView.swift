import RCAKit
import SwiftUI

/// The sessions of one Mac, by section.
struct SessionsView: View {
    let host: HostConnection
    @Environment(AppModel.self) private var model
    @Environment(AppLock.self) private var lock
    @State private var renaming: SessionModel?
    @State private var newLabel = ""
    @State private var showClosed = false
    @State private var error: String?
    /// What the Mac said about a command that went through (a stop with nothing to stop).
    @State private var info: String?
    @State private var opened: SessionModel?
    /// A launch from this device, shown until its session is (`LaunchView`).
    @State private var watching: String?
    @State private var newSession = false
    @State private var launchedList = false
    @State private var ending: SessionModel?
    @State private var endingLaunch: Launch?

    /// Opens the session a notification named, once it is listed.
    private func openTarget() {
        guard let target = model.openSession, target.host == host.id, let s = host.sessions[target.session] else { return }
        model.openSession = nil
        opened = s
    }

    var body: some View {
        withDialogs(list)
    }

    private var list: some View {
        List {
            if host.state != .online {
                Section {
                    StateLabel(host: host).foregroundStyle(.secondary)
                }
            }
            if let target = model.openSession, target.host == host.id, let record = target.record {
                // Opened from a notification: what it showed, until the Mac lists the session.
                Section("From the notification") {
                    AlertPreview(record: record)
                }
            }
            OutboxSection(host: host)
            FailedSharesSection(host: host.id)
            if !host.hostNotices.isEmpty {
                Section("From the Mac") {
                    ForEach(host.hostNotices) { notice in
                        let label = Label(
                            notice.text, systemImage: notice.level == .warn ? "exclamationmark.triangle" : "info.circle")
                        Group {
                            // About a launch: its page, to End it again.
                            if let launch = notice.launch, host.launches[launch] != nil {
                                Button { watching = launch } label: { label }
                                    .buttonStyle(.plain)
                            } else {
                                label
                            }
                        }
                        .swipeActions {
                            Button("Dismiss") { host.dismissNotice(notice.id) }
                        }
                    }
                }
            }
            StartingSection(host: host, watching: $watching) { endingLaunch = $0 }
            ForEach(SessionSection.allCases) { section in
                let rows = host.sessions(in: section)
                if !rows.isEmpty {
                    Section {
                        if section != .closed || showClosed {
                            ForEach(rows) { s in
                                Button {
                                    opened = s
                                } label: {
                                    HStack {
                                        SessionRow(session: s)
                                        Image(systemName: "chevron.right")
                                            .font(.footnote.bold())
                                            .foregroundStyle(.tertiary)
                                    }
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)
                                .swipeActions { actions(for: s) }
                            }
                        }
                    } header: {
                        if section == .closed {
                            Button {
                                withAnimation { showClosed.toggle() }
                            } label: {
                                Label("\(section.title) (\(rows.count))",
                                      systemImage: showClosed ? "chevron.down" : "chevron.right")
                            }
                        } else {
                            Text(section.title)
                        }
                    }
                }
            }
            if host.state == .online, host.sessions.isEmpty, !host.launches.values.contains(where: { $0.state == .starting }) {
                ContentUnavailableView(
                    "No sessions",
                    systemImage: "terminal",
                    description: Text("On the Mac, run /rca:on in a Claude Code session or $rca:on in a Codex session.")
                )
            }
        }
        .navigationTitle(host.hostName)
        .navigationDestination(item: $opened) { s in
            SessionView(host: host, session: s)
        }
        .navigationDestination(item: $watching) { id in
            LaunchView(host: host, launchID: id)
        }
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                if !LaunchedListView.items(host).isEmpty {
                    Button("Launched", systemImage: "square.stack.3d.up") { launchedList = true }
                }
                // Offline too when a launch is kept unanswered or its refusal unread.
                Button("New Session", systemImage: "plus") { newSession = true }
                    .disabled(host.state != .online && host.unansweredLaunch == nil && host.settledLaunch?.refusal == nil)
            }
        }
        .sheet(isPresented: $newSession) {
            NewSessionView(host: host) { id in watching = id }
        }
        .sheet(isPresented: $launchedList) {
            LaunchedListView(host: host)
        }
        .onChange(of: lock.locked) { _, locked in
            // Nothing stays above the lock screen.
            guard locked else { return }
            newSession = false
            launchedList = false
            ending = nil
            endingLaunch = nil
            renaming = nil
        }
        .alert("Rename", isPresented: Binding(get: { renaming != nil }, set: { if !$0 { renaming = nil } })) {
            TextField("Label", text: $newLabel)
            Button("Cancel", role: .cancel) {}
            Button("Rename") {
                if let s = renaming { run(.sessionRename(session: s.id, label: newLabel)) }
            }
        }
        .alert("Couldn't do that", isPresented: Binding(get: { error != nil }, set: { if !$0 { error = nil } })) {
            Button("OK") {}
        } message: {
            Text(error ?? "")
        }
        .alert(info ?? "", isPresented: Binding(get: { info != nil }, set: { if !$0 { info = nil } })) {
            Button("OK") {}
        }
    }

    /// The confirmations of End.
    private func withDialogs(_ content: some View) -> some View {
        content
        .confirmationDialog(
            "End this session?",
            isPresented: Binding(get: { ending != nil }, set: { if !$0 { ending = nil } }),
            titleVisibility: .visible, presenting: ending
        ) { s in
            Button("End", role: .destructive) { run(host.endCommand(session: s.id)) }
        } message: { _ in
            Text("This stops its current turn and its agent on the Mac.")
        }
        .confirmationDialog(
            LaunchView.endTitle,
            isPresented: Binding(get: { endingLaunch != nil }, set: { if !$0 { endingLaunch = nil } }),
            titleVisibility: .visible, presenting: endingLaunch
        ) { launch in
            Button("End", role: .destructive) {
                // Taken: its page shows how it ends, and offers End again if the stop fails.
                run(.sessionEnd(.launch(launch.id))) { watching = launch.id }
            }
        } message: { _ in
            Text(LaunchView.endMessage)
        }
        .onChange(of: model.openSession, initial: true) { _, _ in openTarget() }
        .onChange(of: host.sessions.count) { _, _ in
            openTarget()
            #if DEBUG
            // For trying the app in the simulator: open the first session.
            if opened == nil, ProcessInfo.processInfo.environment["RCA_OPEN_SESSION"] != nil {
                opened = host.sessions.values.first
            }
            #endif
        }
    }

    @ViewBuilder
    private func actions(for s: SessionModel) -> some View {
        if s.summary.rc, s.summary.turn == .running || s.summary.turn == .awaitingApproval {
            Button("Stop") { run(.turnStop(session: s.id)) }.tint(.red)
        }
        if s.summary.rc {
            Button("Disconnect") { run(.sessionRcOff(session: s.id)) }.tint(.orange)
        }
        if s.endable(in: host) {
            Button("End", role: .destructive) { ending = s }
        }
        Button("Rename") {
            newLabel = s.title
            renaming = s
        }
    }

    private func run(_ op: Command.Op, then: @escaping () -> Void = {}) {
        Task {
            do {
                // A stop with nothing to stop, or one already under way, says so.
                let result = try await host.send(op)
                if let message = result.message { info = message }
                then()
            } catch {
                self.error = LaunchRefusal.Kind(op).map { LaunchRefusal.text(error, for: $0) } ?? String(describing: error)
            }
        }
    }
}

/// Launches still starting, from any device: each opens its `LaunchView`.
private struct StartingSection: View {
    let host: HostConnection
    @Binding var watching: String?
    let end: (Launch) -> Void

    var body: some View {
        // Starting, and those started here that failed before their reason was seen.
        let starting = host.launches.values
            .filter { $0.state == .starting || ($0.state == .failed && host.unseenFailures.contains($0.id)) }
            .sorted { $0.id < $1.id }
        if !starting.isEmpty {
            Section(starting.contains { $0.state == .failed } ? "Launches" : "Starting") {
                ForEach(starting) { launch in
                    Button {
                        watching = launch.id
                    } label: {
                        HStack {
                            if launch.state == .failed {
                                Image(systemName: "exclamationmark.triangle").foregroundStyle(.orange)
                            } else {
                                ProgressView()
                            }
                            VStack(alignment: .leading, spacing: 2) {
                                Text(URL(fileURLWithPath: launch.path).lastPathComponent).font(.headline)
                                Text(launch.state == .failed
                                     ? String(localized: "\(launch.agent.displayName) · failed")
                                     : "\(launch.agent.displayName) · \(launch.device)")
                                    .font(.caption).foregroundStyle(.secondary)
                            }
                            Spacer()
                            Image(systemName: "chevron.right")
                                .font(.footnote.bold())
                                .foregroundStyle(.tertiary)
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .swipeActions {
                        if launch.state == .failed {
                            Button("Dismiss") { host.sawFailure(launch.id) }
                        } else {
                            Button("End", role: .destructive) { end(launch) }
                        }
                    }
                }
            }
        }
    }
}

private struct SessionRow: View {
    let session: SessionModel

    var body: some View {
        let s = session.summary
        HStack(alignment: .top, spacing: 10) {
            Image(systemName: s.agent == .codex ? "chevron.left.forwardslash.chevron.right" : "sparkle")
                .foregroundStyle(.tint)
                .frame(width: 22)
            VStack(alignment: .leading, spacing: 2) {
                HStack {
                    Text(session.title).font(.headline).lineLimit(1)
                    Spacer()
                    if session.lastActivity > .distantPast {
                        Text(session.lastActivity, style: .relative)
                            .font(.caption2).foregroundStyle(.secondary)
                    }
                }
                Text(Self.describe(s)).font(.caption).foregroundStyle(.secondary)
                if let line = session.lastLine {
                    Text(line).font(.footnote).foregroundStyle(.secondary).lineLimit(1)
                }
            }
        }
        .padding(.vertical, 2)
    }

    static func describe(_ s: SessionSummary) -> String {
        let place: String = switch s.surface {
        case .terminal: String(localized: "Terminal")
        case .desktop: String(localized: "Desktop app")
        case .launched: String(localized: "Launched")
        default: s.surface.rawValue
        }
        let turn: String = switch s.turn {
        case .running: String(localized: "running")
        case .awaitingApproval: String(localized: "needs approval")
        case .stopping: String(localized: "stopping")
        default: String(localized: "idle")
        }
        return "\(place) · \(turn)"
    }
}

/// Commands from notifications the Mac hasn't confirmed (docs/spec/04-transport.md#connection-lifecycle-device):
/// sent and waiting for its result, waiting to be sent, or too old to send without asking.
private struct OutboxSection: View {
    let host: HostConnection
    @Environment(AppModel.self) private var model

    var body: some View {
        TimelineView(.periodic(from: .now, by: 5)) { context in
            let entries = model.notifier.waiting(host: host.id)
            if !entries.isEmpty {
                Section("From notifications and shares") {
                    ForEach(entries) { entry in
                        let stale = entry.stale(nowMS: context.date.unixMilliseconds)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(entry.summary)
                            Text(entry.pushed != nil ? "Sent, not confirmed yet" : stale ? "Not sent" : "Waiting to be sent")
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        .swipeActions {
                            Button("Discard", role: .destructive) { Task { await model.notifier.discard(entry) } }
                            if stale, entry.renewable(nowMS: context.date.unixMilliseconds) {
                                Button("Send Again") { Task { await model.notifier.sendAgain(entry, via: host) } }
                            }
                        }
                    }
                }
            }
        }
        .task {
            // Read off the main thread, every few seconds while shown.
            while !Task.isCancelled {
                await model.notifier.refreshOutbox()
                try? await Task.sleep(for: .seconds(5))
            }
        }
    }
}

/// What an alert showed, from its verified record: read only.
private struct AlertPreview: View {
    let record: AlertRecord

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(record.title).font(.headline)
            Text(record.body)
            if let approval = record.approval {
                if let command = approval.command {
                    Text(command).font(.system(.footnote, design: .monospaced)).textSelection(.enabled)
                } else {
                    Text(approval.summary).font(.footnote)
                }
            }
            Text("The session opens once the Mac has sent its current state; answer it there.")
                .font(.caption).foregroundStyle(.secondary)
        }
    }
}
