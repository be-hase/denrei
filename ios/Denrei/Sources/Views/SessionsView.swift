import DenreiKit
import SwiftUI

/// The sessions of every Mac, or of the one picked above them, by section.
struct SessionsView: View {
    let pair: () -> Void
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
    @State private var watching: LaunchOf?
    /// End for a session, while it is confirmed.
    @State private var ending: EndRequest?
    @State private var endingLaunch: (launch: Launch, host: HostConnection)?
    @State private var disconnecting: SessionModel?
    /// The session whose conversation the Resume sheet starts again.
    @State private var resuming: ResumeForm?
    @State private var byProject = Settings.shared.sessionsByProject
    /// For what `OutboxSection` offers, which changes with time.
    @State private var now = Date.now

    /// The Macs whose sessions are listed.
    private var hosts: [HostConnection] { model.listed }
    /// Each row says which Mac it is of.
    private var several: Bool { hosts.count > 1 }

    /// Opens the session the widget or a notification named, once it is listed.
    private func openTarget() {
        guard let target = model.takeOpenSession() else { return }
        watching = nil
        opened = target.session
    }

    /// The Mac with a launch to open, which New Session or a session's screen asked for.
    private var launchAsked: LaunchOf? {
        for host in model.hosts { if let id = host.openLaunch { return LaunchOf(host: host, id: id) } }
        return nil
    }

    /// Opens it, in place of that session.
    private func showLaunch() {
        guard let asked = launchAsked else { return }
        asked.host.openLaunch = nil
        opened = nil
        watching = asked
    }

    /// Most recent first within each section, then by id, so that sessions with the same time keep
    /// their places.
    private func sessions(in section: SessionSection) -> [SessionModel] {
        hosts.count == 1 ? hosts[0].sessions(in: section) : hosts.flatMap { $0.sessions(in: section) }
            .sorted { ($0.placedAt, $1.id, $1.host.id) > ($1.placedAt, $0.id, $0.host.id) }
    }

    private var projects: [(project: SessionProject, sessions: [SessionModel])] {
        SessionProject.grouped(hosts.flatMap(\.sessions.values).filter { $0.section != .ended })
    }

    var body: some View {
        NavigationStack {
            withDialogs(list)
        }
    }

    private var list: some View {
        rows
            .navigationTitle("Sessions")
            .navigationSubtitle(ConnectionSubtitle.text(hosts))
            .navigationBarTitleDisplayMode(.inline)
            .task {
                // The commands waiting: read off the main thread, every few seconds while shown.
                while !Task.isCancelled {
                    await model.refreshOutbox()
                    now = .now
                    try? await Task.sleep(for: .seconds(5))
                }
            }
            .navigationDestination(item: $opened) { s in
                SessionView(host: s.host, session: s)
                    .onChange(of: launchAsked) { _, _ in showLaunch() }
                    .toolbarVisibility(.hidden, for: .tabBar)
            }
            .navigationDestination(item: $watching) { of in
                LaunchView(host: of.host, launchID: of.id)
                    .onChange(of: launchAsked) { _, _ in showLaunch() }
                    .toolbarVisibility(.hidden, for: .tabBar)
            }
            // The screen shown hears of it at once: this one may only once it shows again.
            .onChange(of: launchAsked, initial: true) { _, _ in showLaunch() }
            .onChange(of: model.hosts.map(\.id)) { _, ids in
                closeForgotten(ids)
            }
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Menu("Group By", systemImage: "line.3.horizontal.decrease") {
                        Picker("Group By", selection: $byProject) {
                            Text("Status").tag(false)
                            Text("Project").tag(true)
                        }
                    }
                    .onChange(of: byProject) { _, now in Settings.shared.sessionsByProject = now }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    // Offline too when a launch is kept unanswered or its refusal unread.
                    Button("New Session", systemImage: "plus") {
                        if let host = model.hostForNewSession { model.startSession(on: host) }
                    }
                    .disabled(model.hostForNewSession == nil)
                }
            }
            .sheet(item: $resuming) { form in
                ResumeSheet(form: form)
            }
            .task(id: agentsToAsk) {
                // Whether each Mac resumes conversations, for the agents of the sessions here.
                for asked in agentsToAsk {
                    guard let host = model.host(asked.host) else { continue }
                    for agent in asked.agents where host.asksAgain(agent) { await host.loadModels(agent) }
                }
            }
            .onChange(of: lock.locked) { _, locked in
                // Nothing stays above the lock screen.
                guard locked else { return }
                resuming = nil
                ending = nil
                endingLaunch = nil
                disconnecting = nil
                renaming?.keep(name: newLabel)
                renaming = nil
            }
            .alert("Rename", isPresented: Binding(get: { renaming != nil }, set: { if !$0 { renaming = nil } })) {
                TextField("Label", text: $newLabel)
                Button("Cancel", role: .cancel) {}
                Button("Rename") {
                    if let s = renaming { run(.sessionRename(session: s.id, label: newLabel), on: s.host) }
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

    private var rows: some View {
        List {
            if model.hosts.count > 1 {
                // To the screen's edges, past the sides the list keeps free.
                Section { MacFilter() }.listSectionMargins(.horizontal, 0)
            }
            NoticeSection()
            if model.hosts.isEmpty { NoMacs(pair: pair) }
            connections
            ForEach(hosts) { OutboxSection(host: $0, now: now) }
            FailedSharesSection(host: model.onlyHost)
            ForEach(hosts) { notices(of: $0) }
            ForEach(hosts) { host in
                StartingSection(host: host, named: several, watching: $watching) { endingLaunch = ($0, host) }
            }
            if byProject {
                ForEach(projects, id: \.project.key) { project, sessions in
                    Section {
                        ForEach(sessions, id: \.self) { row(for: $0, in: project) }
                    } header: {
                        Text(verbatim: project.name)
                    }
                }
            }
            ForEach(byProject ? [.ended] : SessionSection.allCases) { section in
                let rows = sessions(in: section)
                if !rows.isEmpty {
                    Section {
                        if section != .ended || showsEnded {
                            // Two Macs may have a session of the same id.
                            ForEach(rows, id: \.self) { row(for: $0) }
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
            if hosts.allSatisfy({ $0.sessions.isEmpty && !$0.launches.values.contains { $0.state == .starting } }) { noSessions }
        }
        .listSectionSpacing(.compact)
        .contentMargins(.top, 4, for: .scrollContent)
    }

    /// A Mac was forgotten, here or there: nothing of it stays open. `ids`: those left.
    private func closeForgotten(_ ids: [String]) {
        func gone(_ host: HostConnection?) -> Bool { host.map { !ids.contains($0.id) } ?? false }
        if gone(opened?.host) { opened = nil }
        if gone(watching?.host) { watching = nil }
        if gone(resuming?.host) { resuming = nil }
        if gone(ending?.session.host) { ending = nil }
        if gone(disconnecting?.host) { disconnecting = nil }
        if gone(renaming?.host) { renaming = nil }
        if gone(endingLaunch?.host) { endingLaunch = nil }
    }

    /// Why there is no Mac to use, once none is being connected to. Until then the title and the
    /// dots above the list say that it is under way, and the list stays where it is.
    @ViewBuilder private var connections: some View {
        if hosts.contains(where: \.failed), hosts.allSatisfy(\.away) {
            if let only = hosts.first, !several {
                Section { ConnectionCard(host: only, named: model.hosts.count > 1, showsSessions: !only.sessions.isEmpty) }
            } else {
                Section { ForEach(hosts) { UnconnectedRow(host: $0) } }
            }
        }
    }

    /// In place of the sessions, when there are none to list.
    @ViewBuilder private var noSessions: some View {
        if hosts.contains(where: { $0.shown == .connecting }) {
            VStack(spacing: 12) {
                ProgressView().controlSize(.large)
                Text("Connecting…").foregroundStyle(.secondary)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 56)
            .listRowBackground(Color.clear)
            .accessibilityElement(children: .combine)
        } else if hosts.contains(where: { $0.state == .online }) {
            ContentUnavailableView(
                "No sessions",
                systemImage: "terminal",
                description: Text("Tap + to start a new session, or to resume a past conversation.")
            )
        }
    }

    @ViewBuilder private func notices(of host: HostConnection) -> some View {
        if !host.hostNotices.isEmpty {
            Section {
                ForEach(host.hostNotices) { notice in
                    let label = Label { Text(notice.text) } icon: {
                        if notice.level == .warn {
                            Image(systemName: "exclamationmark.triangle").foregroundStyle(Color.attentionMark)
                        } else {
                            Image(systemName: "info.circle")
                        }
                    }
                    Group {
                        // About a launch: its page, to End it again.
                        if let launch = notice.launch, host.launches[launch] != nil {
                            Button { watching = LaunchOf(host: host, id: launch) } label: { label }
                                .buttonStyle(.plain)
                        } else {
                            label
                        }
                    }
                    .swipeActions {
                        Button("Dismiss") { host.launching.dismiss(notice: notice.id) }
                    }
                }
            } header: {
                if several { Text(verbatim: host.hostName) } else { Text("From the Mac") }
            }
        }
    }

    /// `project`: the one it is listed under, if it is.
    private func row(for s: SessionModel, in project: SessionProject? = nil) -> some View {
        Button {
            opened = s
        } label: {
            SessionRow(session: s, named: several, project: project)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .listRowInsets(.vertical, 11)
        .swipeActions(allowsFullSwipe: false) { swipe(for: s) }
        .contextMenu { menu(for: s) }
        .modifier(confirmations(of: s))
    }

    /// The confirmations of End and Disconnect for `s`, on its row, which they point at.
    private func confirmations(of s: SessionModel) -> RowConfirmations {
        RowConfirmations(
            session: s,
            ending: Binding(get: { ending?.session == s ? ending : nil }, set: { if $0 == nil, ending?.session == s { ending = nil } }),
            disconnecting: Binding(get: { disconnecting == s }, set: { if !$0, disconnecting == s { disconnecting = nil } }),
            end: { run($0.command, on: s.host, quiet: true) },
            disconnect: { run(.sessionRcOff(session: s.id), on: s.host, quiet: true) })
    }

    /// The confirmation of End for a launch still starting, and what opens a session by itself.
    private func withDialogs(_ content: some View) -> some View {
        content
        .confirmationDialog(
            LaunchView.endTitle,
            isPresented: Binding(get: { endingLaunch != nil }, set: { if !$0 { endingLaunch = nil } }),
            titleVisibility: .visible, presenting: endingLaunch
        ) { launch, host in
            Button("End", role: .destructive) {
                // Taken: its page shows how it ends, and offers End again if the stop fails.
                run(.sessionEnd(.launch(launch.id)), on: host) { watching = LaunchOf(host: host, id: launch.id) }
            }
        } message: { launch, host in
            Text(LaunchView.endMessage(launch.agent, in: host))
        }
        .onChange(of: model.openSession, initial: true) { _, _ in openTarget() }
        .onChange(of: model.hosts.reduce(0) { $0 + $1.sessions.count }) { _, _ in
            openTarget()
            #if DEBUG
            // For trying the app in the simulator: open the first session.
            if opened == nil, ProcessInfo.processInfo.environment["DENREI_OPEN_SESSION"] != nil {
                opened = model.hosts.lazy.flatMap(\.sessions.values).first
            }
            #endif
        }
    }

    /// Whether Ended is open.
    private var showsEnded: Bool {
        endedShown ?? SessionSection.allCases.allSatisfy { $0 == .ended || sessions(in: $0).isEmpty }
    }

    /// The swipe buttons, from the edge: what applies of Resume, End and Disconnect, then
    /// Rename. None runs on a full swipe. Stop is in the session's own screen.
    @ViewBuilder
    private func swipe(for s: SessionModel) -> some View {
        ForEach(s.actions, id: \.self) { action in
            switch action {
            case .resume: Button("Resume") { resuming = s.host.resuming(s) }.tint(.accentColor)
            // Not of the destructive role: the list would take the row away as if deleted, and
            // the confirmation on it with it.
            case .end:
                Button("End") { end(s) }.tint(.red)
            case .disconnect: Button("Disconnect") { disconnecting = s }.tint(.gray)
            case .rename: Button("Rename") { rename(s) }
            }
        }
    }

    /// The same, held down: with their symbols, what ends it last.
    @ViewBuilder
    private func menu(for s: SessionModel) -> some View {
        let actions = s.actions
        if actions.contains(.resume) {
            Button("Resume", systemImage: "arrow.clockwise") { resuming = s.host.resuming(s) }
        }
        Button("Rename", systemImage: "pencil") { rename(s) }
        if actions.contains(.disconnect) {
            Button("Disconnect", systemImage: "bolt.horizontal.circle") { disconnecting = s }
        }
        if actions.contains(.end) {
            Button("End", systemImage: "xmark.circle", role: .destructive) { end(s) }
        }
    }

    /// Ends `s`: at once, or after a confirmation when something is lost by it.
    private func end(_ s: SessionModel) {
        let request = EndRequest(session: s, command: s.endCommand)
        if s.may.endAsks { ending = request } else { run(request.command, on: s.host, quiet: true) }
    }

    private func rename(_ s: SessionModel) {
        newLabel = s.nameToEdit()
        renaming = s
    }

    private struct ResumeAsked: Equatable {
        var host: String
        var agents: [Agent]
    }

    /// The agents of the sessions of each connected Mac: whether it resumes them says what Ended
    /// offers, and what End and Disconnect say.
    private var agentsToAsk: [ResumeAsked] {
        hosts.filter { $0.state == .online }.map { host in
            let agents = Set(host.sessions.values.filter { $0.may.conversation != nil }.map(\.summary.agent))
            return ResumeAsked(host: host.id, agents: agents.sorted { $0.rawValue < $1.rawValue })
        }
    }

    /// `quiet`: what the Mac answers isn't shown.
    private func run(_ op: Command.Op, on host: HostConnection, quiet: Bool = false, then: @escaping () -> Void = {}) {
        Task {
            do {
                // A stop with nothing to stop, or one already under way, says so.
                let result = try await host.send(op)
                if !quiet, let message = result.message { info = message.userText }
                then()
            } catch {
                self.error = error.words(for: Asked(op)).text
            }
        }
    }
}

/// A launch of a Mac, to show its page.
private struct LaunchOf: Hashable, Identifiable {
    let host: HostConnection
    let id: String

    static func == (a: Self, b: Self) -> Bool { a.host === b.host && a.id == b.id }
    func hash(into hasher: inout Hasher) { hasher.combine(id) }
}

/// Above the list: every Mac's sessions, or those of one.
private struct MacFilter: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        ScrollViewReader { scroll in
            ScrollView(.horizontal) {
                HStack(spacing: 8) {
                    chip(nil)
                    ForEach(model.hosts) { chip($0) }
                }
                .padding(.horizontal, 16)
            }
            .scrollIndicators(.hidden)
            // One picked elsewhere may be out of sight.
            .onChange(of: model.onlyHost, initial: true) { _, id in scroll.scrollTo(id ?? "", anchor: .center) }
        }
        .listRowInsets(EdgeInsets())
        .listRowBackground(Color.clear)
        .listRowSeparator(.hidden)
    }

    private func chip(_ host: HostConnection?) -> some View {
        let picked = model.onlyHost == host?.id
        return Button { model.onlyHost = host?.id } label: {
            HStack(spacing: 6) {
                if let host {
                    StateDot(host: host)
                    Text(verbatim: host.hostName)
                } else {
                    Text("All")
                }
            }
            .font(.subheadline.weight(.medium))
            .foregroundStyle(picked ? Color.white : .primary)
            .padding(.horizontal, 14)
            .padding(.vertical, 8)
            .background(picked ? Color.accentColor : Color(.secondarySystemGroupedBackground), in: .capsule)
        }
        .buttonStyle(.plain)
        .id(host?.id ?? "")
        .accessibilityAddTraits(picked ? .isSelected : [])
        .accessibilityValue(host.map { ConnectionText.title($0) } ?? "")
    }
}

/// A Mac that isn't connected, in a list of several with none to use.
private struct UnconnectedRow: View {
    let host: HostConnection
    @Environment(AppModel.self) private var model

    var body: some View {
        HStack(spacing: 12) {
            HostIcon(host: host)
            VStack(alignment: .leading, spacing: 2) {
                Text(verbatim: host.hostName).font(.headline)
                Text(ConnectionText.detail(host) ?? ConnectionText.title(host)).font(.caption).foregroundStyle(.secondary)
            }
            Spacer()
            if host.failed {
                Button("Try Again") { model.connect(host.id) }
                    .buttonStyle(.bordered)
                    .buttonBorderShape(.capsule)
                    .controlSize(.small)
            }
        }
    }
}

/// Launches still starting, from any device: each opens its `LaunchView`.
private struct StartingSection: View {
    let host: HostConnection
    /// Says which Mac it is.
    let named: Bool
    @Binding var watching: LaunchOf?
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
                        watching = LaunchOf(host: host, id: launch.id)
                    } label: {
                        HStack {
                            if launch.state == .failed {
                                Image(systemName: "exclamationmark.triangle").foregroundStyle(.red)
                                    .accessibilityHidden(true)
                            } else {
                                ProgressView()
                            }
                            VStack(alignment: .leading, spacing: 2) {
                                Text(URL(fileURLWithPath: launch.path).lastPathComponent).font(.headline)
                                Text(verbatim: [launch.state == .failed
                                    ? String(localized: "\(launch.agent.displayName) · failed")
                                    : "\(launch.agent.displayName) · \(launch.device)", named ? host.hostName : nil]
                                    .compactMap(\.self).joined(separator: " · "))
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
                            Button("Dismiss") { host.launching.sawFailure(launch.id) }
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
    @Binding var ending: EndRequest?
    @Binding var disconnecting: Bool
    let end: (EndRequest) -> Void
    let disconnect: () -> Void

    func body(content: Content) -> some View {
        content
            .confirmationDialog("End this session?",
                                isPresented: Binding(get: { ending != nil }, set: { if !$0 { ending = nil } }),
                                titleVisibility: .visible, presenting: ending) { request in
                Button("End", role: .destructive) { end(request) }
            } message: { _ in
                Text(session.may.endSays)
            }
            // Only a session attached at the Mac, whose agent keeps running there.
            .confirmationDialog("Disconnect this session?", isPresented: $disconnecting, titleVisibility: .visible) {
                Button("Disconnect", action: disconnect)
                Button("Cancel", role: .cancel) {}
            } message: {
                Text(session.may.disconnectSays)
            }
    }
}

private struct SessionRow: View {
    let session: SessionModel
    /// Says which Mac it is on.
    let named: Bool
    /// Listed under it: its name isn't said again.
    let project: SessionProject?
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        let large = typeSize.isAccessibilitySize
        // At the largest text sizes, the text gets the whole width.
        let row = large ? AnyLayout(VStackLayout(alignment: .leading, spacing: 4))
            : AnyLayout(HStackLayout(alignment: .top, spacing: 12))
        row {
            let mark = StateMark(section: session.section, away: session.host.away)
            if large {
                mark
            } else {
                // As high as the name, which it stands beside.
                Text(verbatim: " ").font(.callout).hidden().overlay { mark }.frame(width: 20)
            }
            VStack(alignment: .leading, spacing: 3) {
                let layout = large ? AnyLayout(VStackLayout(alignment: .leading)) : AnyLayout(HStackLayout())
                layout {
                    Text(session.title).font(.callout.weight(.medium)).lineLimit(large ? 3 : 1)
                        .foregroundStyle(session.host.away ? .secondary : .primary)
                        .fixedSize(horizontal: false, vertical: large)
                    if !large { Spacer() }
                    if session.lastActivity > .distantPast {
                        ElapsedText(since: session.lastActivity)
                            .font(.caption2).foregroundStyle(.secondary)
                    }
                }
                if let line = session.lastLine {
                    Text(line).font(.footnote).lineLimit(large ? 3 : 1)
                        .foregroundStyle(session.host.away ? AnyShapeStyle(.secondary) : AnyShapeStyle(.primary.opacity(0.75)))
                }
                Text(about).font(.caption).foregroundStyle(.secondary).lineLimit(large ? 4 : 1)
            }
            .alignmentGuide(.listRowSeparatorLeading) { $0[.leading] }
        }
    }

    /// What is out of the ordinary first, as the end may be cut off. Then the directory when neither the
    /// name nor the project says it, the agent, with `named` its Mac, and where it runs when that isn't
    /// the app's own.
    private var about: String {
        let s = session.summary
        var parts: [String] = []
        if session.host.away { parts.append(String(localized: "Not Connected")) }
        if s.turn == .stopping {
            // Running and stopping share a section: only the stop is said.
            parts.append(String(localized: "Stopping…"))
        } else if session.may.openAtMac {
            // Instructions wait for the Mac.
            parts.append(AtMac.label(session.atMac))
        } else if let mac = session.elsewhere {
            parts.append(AtMac.label(mac))
        } else if s.turn != .idle, s.turnAtMac {
            // Codex: a turn started in a terminal there, which can be used here too.
            parts.append(String(localized: "Working at the Mac"))
        } else if session.may.archived {
            parts.append(String(localized: "Archived"))
        }
        if project == nil, session.title != session.directory { parts.append(session.directory) }
        parts.append(s.agent.displayName)
        if named { parts.append(session.host.hostName) }
        if SessionModel.home(of: s.cwd).worktree { parts.append(String(localized: "Worktree")) }
        if let place = s.place { parts.append(place) }
        return parts.joined(separator: " · ")
    }
}

/// How a session is: grey while its Mac isn't connected, as this is how it was last seen.
private struct StateMark: View {
    let section: SessionSection
    let away: Bool
    @ScaledMetric(relativeTo: .callout) private var size = 16.0

    var body: some View {
        mark.frame(width: size, height: size)
            .accessibilityElement()
            .accessibilityLabel(section.title)
    }

    @ViewBuilder private var mark: some View {
        switch section {
        case .needsYou:
            Image(systemName: "exclamationmark.circle.fill").resizable()
                .foregroundStyle(away ? Color.secondary : .attentionMark)
        case .running: RunningRing(still: away)
        case .idle: Circle().strokeBorder(.tertiary, lineWidth: 1.75)
        case .ended: Image(systemName: "stop.circle").resizable().foregroundStyle(.tertiary)
        }
    }
}

private struct RunningRing: View {
    /// Grey, and doesn't turn.
    let still: Bool
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    private static let turn = 1.2

    var body: some View {
        let color = still ? Color.secondary : .accentColor
        let stands = still || reduceMotion
        ZStack {
            Circle().inset(by: 1).stroke(color.opacity(0.3), lineWidth: 2)
            // By the clock. An animation that repeats forever takes in what else changes as it starts,
            // and stays below the next one: after the Mac was away, the ring changed its colour and
            // speed as it turned.
            TimelineView(.animation(paused: stands)) { context in
                let turned = (context.date.timeIntervalSinceReferenceDate / Self.turn).truncatingRemainder(dividingBy: 1)
                Circle().inset(by: 1).trim(from: 0, to: 0.3)
                    .stroke(color, style: StrokeStyle(lineWidth: 2, lineCap: .round))
                    .rotationEffect(.degrees(stands ? 0 : 360 * turned))
            }
        }
    }
}

/// Instructions shared from other apps that won't be sent (of one Mac, or all), each with
/// why, until the user discards it.
struct FailedSharesSection: View {
    let host: String?
    @Environment(AppModel.self) private var model

    var body: some View {
        let failed = model.failedShares.filter { host == nil || $0.host == host }
        if !failed.isEmpty {
            Section("Shared, not sent") {
                ForEach(failed) { share in
                    VStack(alignment: .leading, spacing: 2) {
                        Text(share.text.isEmpty ? String(localized: "Images only") : share.text).lineLimit(2)
                        Text(share.failure ?? "").font(.caption).foregroundStyle(.secondary)
                    }
                    .swipeActions {
                        Button("Discard", role: .destructive) { model.discardShare(share.id) }
                    }
                }
            }
        }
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
