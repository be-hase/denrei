import DenreiKit
import SwiftUI

/// The sessions of one Mac, by section.
struct SessionsView: View {
    let host: HostConnection
    @Environment(AppModel.self) private var model
    @Environment(AppLock.self) private var lock
    @State private var renaming: SessionModel?
    @State private var newLabel = ""
    /// Ended opened or folded by the user; until then it is folded while there is anything
    /// above it.
    @State private var endedShown: Bool?
    @State private var error: String?
    /// What the Mac said about a command that went through (a stop with nothing to stop).
    @State private var info: String?
    @State private var opened: SessionModel?
    /// A launch from this device, shown until its session is (`LaunchView`).
    @State private var watching: String?
    @State private var newSession = false
    @State private var endingSeveral = false
    /// End for a session, while it is confirmed.
    @State private var ending: EndRequest?
    @State private var endingLaunch: Launch?
    @State private var disconnecting: SessionModel?
    /// The session whose conversation the Resume sheet starts again.
    @State private var resuming: SessionModel?
    /// For what `OutboxSection` offers, which changes with time.
    @State private var now = Date.now

    /// Opens the session the widget named, once it is listed.
    private func openTarget() {
        guard let target = model.openSession, target.host == host.id, let s = host.sessions[target.session] else { return }
        model.openSession = nil
        opened = s
    }

    /// Opens launch `id`, which a session's screen asked for, in place of that session.
    private func show(launch id: String?) {
        guard let id, host.openLaunch == id else { return }
        host.openLaunch = nil
        opened = nil
        watching = id
    }

    var body: some View {
        withDialogs(list)
    }

    private var list: some View {
        List {
            if host.state != .online {
                Section {
                    ConnectionCard(host: host)
                }
            }
            OutboxSection(host: host, now: now)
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
                        if section != .ended || showsEnded {
                            ForEach(rows) { s in
                                Button {
                                    opened = s
                                } label: {
                                    HStack {
                                        SessionRow(session: s)
                                        Image(systemName: "chevron.right")
                                            .font(.footnote.bold())
                                            .foregroundStyle(.tertiary)
                                            .accessibilityHidden(true)
                                    }
                                    .contentShape(Rectangle())
                                }
                                .buttonStyle(.plain)
                                .swipeActions(allowsFullSwipe: false) { swipe(for: s) }
                                .contextMenu { menu(for: s) }
                                .modifier(confirmations(of: s))
                            }
                        }
                    } header: {
                        if section == .ended {
                            let shown = showsEnded
                            Button {
                                withAnimation { endedShown = !shown }
                            } label: {
                                Label("\(section.title) (\(rows.count))",
                                      systemImage: shown ? "chevron.down" : "chevron.right")
                            }
                            .accessibilityValue(shown ? Text("Expanded") : Text("Collapsed"))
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
                    description: Text("Tap + to start a new session, or to resume one of this Mac's conversations.")
                )
            }
        }
        .navigationTitle(host.hostName)
        .navigationSubtitle(ConnectionSubtitle.text(host))
        // The app connects to the Mac whose screens are open (until the host list shows).
        .onAppear { model.shownHost = host.id }
        .task {
            // The commands waiting: read off the main thread, every few seconds while shown.
            while !Task.isCancelled {
                await model.refreshOutbox()
                now = .now
                try? await Task.sleep(for: .seconds(5))
            }
        }
        .navigationDestination(item: $opened) { s in
            SessionView(host: host, session: s)
                .onChange(of: host.openLaunch) { _, id in show(launch: id) }
        }
        .navigationDestination(item: $watching) { id in
            LaunchView(host: host, launchID: id)
                .onChange(of: host.openLaunch) { _, id in show(launch: id) }
        }
        // The screen shown hears of it at once: this one may only once it shows again.
        .onChange(of: host.openLaunch) { _, id in show(launch: id) }
        .onChange(of: host.changeRequest) { _, asked in
            guard asked else { return }
            host.changeRequest = false
            newSession = true
        }
        .toolbar {
            ToolbarItemGroup(placement: .topBarTrailing) {
                // The rest, behind one button: ending several sessions, and the connection.
                Menu("More", systemImage: "ellipsis") {
                    if !EndSessionsView.items(host).isEmpty {
                        Button("End Sessions…", systemImage: "xmark.circle") { endingSeveral = true }
                    }
                    Section(ConnectionText.full(host, closed: model.closed.contains(host.id))) {
                        ConnectionButton(host: host)
                        HubLinkToggle(host: host)
                    }
                }
                .accessibilityValue(ConnectionText.full(host, closed: model.closed.contains(host.id)))
                // Offline too when a launch is kept unanswered or its refusal unread.
                Button("New Session", systemImage: "plus") { newSession = true }
                    .disabled(host.state != .online && host.unansweredLaunch == nil && host.settledLaunch?.refusal == nil)
            }
        }
        .sheet(isPresented: $newSession) {
            NewSessionView(host: host) { id in watching = id }
        }
        .sheet(isPresented: $endingSeveral) {
            EndSessionsView(host: host)
        }
        .sheet(item: $resuming) { s in
            ResumeSheet(host: host, session: s)
        }
        .task(id: ResumeAsked(online: host.state == .online, agents: agentsToAsk)) {
            // Whether the Mac resumes conversations, for the agents of the sessions here.
            guard host.state == .online else { return }
            for agent in agentsToAsk.sorted(by: { $0.rawValue < $1.rawValue }) where host.asksAgain(agent) {
                await host.loadModels(agent)
            }
        }
        .onChange(of: lock.locked) { _, locked in
            // Nothing stays above the lock screen.
            guard locked else { return }
            newSession = false
            endingSeveral = false
            resuming = nil
            ending = nil
            endingLaunch = nil
            disconnecting = nil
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

    /// The confirmations of End and Disconnect for `s`, on its row, which they point at.
    private func confirmations(of s: SessionModel) -> RowConfirmations {
        RowConfirmations(
            session: s, host: host,
            ending: Binding(get: { ending?.session == s ? ending : nil }, set: { if $0 == nil, ending?.session == s { ending = nil } }),
            disconnecting: Binding(get: { disconnecting == s }, set: { if !$0, disconnecting == s { disconnecting = nil } }),
            end: { run($0.command, quiet: true) },
            disconnect: { run(.sessionRcOff(session: s.id), quiet: true) })
    }

    /// The confirmation of End for a launch still starting, and what opens a session by itself.
    private func withDialogs(_ content: some View) -> some View {
        content
        .confirmationDialog(
            LaunchView.endTitle,
            isPresented: Binding(get: { endingLaunch != nil }, set: { if !$0 { endingLaunch = nil } }),
            titleVisibility: .visible, presenting: endingLaunch
        ) { launch in
            Button("End", role: .destructive) {
                // Taken: its page shows how it ends, and offers End again if the stop fails.
                run(.sessionEnd(.launch(launch.id))) { watching = launch.id }
            }
        } message: { launch in
            Text(LaunchView.endMessage(launch.agent, in: host))
        }
        .onChange(of: model.openSession, initial: true) { _, _ in openTarget() }
        .onChange(of: host.sessions.count) { _, _ in
            openTarget()
            #if DEBUG
            // For trying the app in the simulator: open the first session.
            if opened == nil, ProcessInfo.processInfo.environment["DENREI_OPEN_SESSION"] != nil {
                opened = host.sessions.values.first
            }
            #endif
        }
    }

    /// Whether Ended is open.
    private var showsEnded: Bool {
        endedShown ?? SessionSection.allCases.allSatisfy { $0 == .ended || host.sessions(in: $0).isEmpty }
    }

    /// The swipe buttons, from the edge: what applies of Resume, End and Disconnect, then
    /// Rename. None runs on a full swipe. Stop is in the session's own screen.
    @ViewBuilder
    private func swipe(for s: SessionModel) -> some View {
        ForEach(s.actions(in: host), id: \.self) { action in
            switch action {
            case .resume: Button("Resume") { resuming = s }.tint(.accentColor)
            // Not of the destructive role: the list would take the row away as if deleted, and
            // the confirmation on it with it.
            case .end:
                if s.leaves(in: host) {
                    Button("Remove from List") { end(s) }.tint(.gray)
                } else {
                    Button("End") { end(s) }.tint(.red)
                }
            case .disconnect: Button("Disconnect") { disconnecting = s }.tint(.orange)
            case .rename: Button("Rename") { rename(s) }
            }
        }
    }

    /// The same, held down: with their symbols, what ends it last.
    @ViewBuilder
    private func menu(for s: SessionModel) -> some View {
        let actions = s.actions(in: host)
        if actions.contains(.resume) {
            Button("Resume", systemImage: "arrow.clockwise") { resuming = s }
        }
        Button("Rename", systemImage: "pencil") { rename(s) }
        if actions.contains(.disconnect) {
            Button("Disconnect", systemImage: "bolt.horizontal.circle") { disconnecting = s }
        }
        if actions.contains(.end) {
            if s.leaves(in: host) {
                Button("Remove from List", systemImage: "minus.circle") { end(s) }
            } else {
                Button("End", systemImage: "xmark.circle", role: .destructive) { end(s) }
            }
        }
    }

    /// Ends `s`: at once, or after a confirmation when something is lost by it.
    private func end(_ s: SessionModel) {
        let request = host.endRequest(s)
        if s.endAsks(in: host) { ending = request } else { run(request.command, quiet: true) }
    }

    private func rename(_ s: SessionModel) {
        newLabel = s.title
        renaming = s
    }

    private struct ResumeAsked: Equatable {
        var online: Bool
        var agents: Set<Agent>
    }

    /// The agents of the sessions here: whether the Mac resumes them says what Ended offers,
    /// and what End and Disconnect say.
    private var agentsToAsk: Set<Agent> {
        Set(host.sessions.values.filter { $0.conversationID != nil }.map(\.summary.agent))
    }

    /// `quiet`: what the Mac answers isn't shown.
    private func run(_ op: Command.Op, quiet: Bool = false, then: @escaping () -> Void = {}) {
        Task {
            do {
                // A stop with nothing to stop, or one already under way, says so.
                let result = try await host.send(op)
                if !quiet, let message = result.message { info = message.userText }
                then()
            } catch {
                self.error = LaunchRefusal.Kind(op).map { LaunchRefusal.text(error, for: $0) } ?? error.userText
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
                                    .accessibilityHidden(true)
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
                                .accessibilityHidden(true)
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .swipeActions(allowsFullSwipe: false) {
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

private struct RowConfirmations: ViewModifier {
    let session: SessionModel
    let host: HostConnection
    @Binding var ending: EndRequest?
    @Binding var disconnecting: Bool
    let end: (EndRequest) -> Void
    let disconnect: () -> Void

    func body(content: Content) -> some View {
        content
            .confirmationDialog(session.leaves(in: host) ? "Remove this session from the list?" : "End this session?",
                                isPresented: Binding(get: { ending != nil }, set: { if !$0 { ending = nil } }),
                                titleVisibility: .visible, presenting: ending) { request in
                Button(session.leaves(in: host) ? "Remove from List" : "End", role: .destructive) { end(request) }
            } message: { _ in
                Text(session.endMessage(in: host))
            }
            // Only a session attached at the Mac, whose agent keeps running there.
            .confirmationDialog("Disconnect this session?", isPresented: $disconnecting, titleVisibility: .visible) {
                Button("Disconnect", action: disconnect)
                Button("Cancel", role: .cancel) {}
            } message: {
                Text(session.disconnectMessage(in: host))
            }
    }
}

private struct SessionRow: View {
    let session: SessionModel
    @Environment(\.dynamicTypeSize) private var typeSize
    /// As wide as the widest agent's icon, so that the rows line up.
    @ScaledMetric private var iconWidth = 26.0

    var body: some View {
        let s = session.summary
        let large = typeSize.isAccessibilitySize
        // At the largest text sizes, the text gets the whole width.
        let row = large ? AnyLayout(VStackLayout(alignment: .leading, spacing: 4))
            : AnyLayout(HStackLayout(alignment: .top, spacing: 10))
        row {
            Image(systemName: s.agent == .codex ? "chevron.left.forwardslash.chevron.right" : "sparkle")
                .foregroundStyle(.tint)
                .frame(width: large ? nil : iconWidth)
                .accessibilityLabel(s.agent.displayName)
            VStack(alignment: .leading, spacing: 2) {
                let layout = large ? AnyLayout(VStackLayout(alignment: .leading)) : AnyLayout(HStackLayout())
                layout {
                    Text(session.title).font(.headline).lineLimit(large ? 3 : 1)
                        .fixedSize(horizontal: false, vertical: large)
                    if !large { Spacer() }
                    if session.lastActivity > .distantPast {
                        ElapsedText(since: session.lastActivity)
                            .font(.caption2).foregroundStyle(.secondary)
                    }
                }
                Text(Self.describe(session)).font(.caption).foregroundStyle(.secondary)
                if let line = session.lastLine {
                    Text(line).font(.footnote).foregroundStyle(.secondary).lineLimit(large ? 3 : 1)
                }
            }
        }
        .padding(.vertical, 2)
    }

    /// The agent, the directory when the name is another, and where it runs when that isn't
    /// the app's own: its state is the section's.
    static func describe(_ session: SessionModel) -> String {
        let s = session.summary
        var parts = [s.agent.displayName]
        if session.title != session.directory { parts.append(session.directory) }
        if let place = s.place { parts.append(place) }
        if s.turn == .stopping {
            // Running and stopping share a section: only the stop is said.
            parts.append(String(localized: "Stopping…"))
        } else if session.openAtMac {
            // Instructions wait for the Mac.
            parts.append(AtMac.label(session.atMac))
        } else if let mac = session.elsewhere {
            parts.append(AtMac.label(mac))
        } else if s.turn != .idle, s.turnAtMac {
            // Codex: a turn started in a terminal there, which can be used here too.
            parts.append(String(localized: "Working at the Mac"))
        } else if session.archived {
            parts.append(String(localized: "Archived"))
        }
        return parts.joined(separator: " · ")
    }
}

/// Instructions shared from other apps that the Mac hasn't confirmed
/// (docs/spec/04-transport.md#connection-lifecycle-device): sent and waiting for its result,
/// waiting to be sent, or too old to send without asking.
private struct OutboxSection: View {
    let host: HostConnection
    let now: Date
    @Environment(AppModel.self) private var model

    var body: some View {
        let entries = model.waiting(host: host.id)
        if !entries.isEmpty {
            Section("Shared from other apps") {
                ForEach(entries) { entry in
                    let stale = entry.stale(nowMS: now.unixMilliseconds)
                    VStack(alignment: .leading, spacing: 2) {
                        Text(entry.userText)
                        Text(entry.pushed != nil ? "Sent, not confirmed yet" : stale ? "Not sent" : "Waiting to be sent")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    .swipeActions {
                        Button("Discard", role: .destructive) { Task { await model.discard(entry) } }
                        if stale, entry.renewable(nowMS: now.unixMilliseconds) {
                            Button("Send Again") { Task { await model.sendAgain(entry) } }
                        }
                    }
                }
            }
        }
    }
}

extension SessionSummary {
    /// Where the session runs, in a few words; nil for one started from the app, as they all
    /// are but those attached at a Mac with denrei 0.1.4 or older.
    var place: String? {
        switch surface {
        case .launched: nil
        case .terminal: String(localized: "Mac Terminal")
        case .desktop: String(localized: "Mac desktop app")
        default: surface.rawValue
        }
    }
}
