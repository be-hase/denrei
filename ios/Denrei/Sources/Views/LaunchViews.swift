import DenreiKit
import SwiftUI

extension Agent {
    var displayName: String {
        switch self {
        case .claude: "Claude Code"
        case .codex: "Codex"
        default: rawValue
        }
    }
}

/// Starts an agent on the Mac in one of its recent directories (docs/spec/07-ios-app.md#new-session).
struct NewSessionView: View {
    let host: HostConnection
    /// With the id of the launch once the Mac took it.
    let launched: (String) -> Void
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var form: NewSessionForm
    @State private var voice = VoiceInput()
    @Environment(\.scenePhase) private var scenePhase
    @Environment(AppLock.self) private var lock
    @Environment(\.dynamicTypeSize) private var typeSize
    /// What the alert shows: the kept refusal or a send error, one at a time.
    @State private var shownAlert: NewSessionForm.Alert?

    init(host: HostConnection, launched: @escaping (String) -> Void) {
        self.host = host
        self.launched = launched
        _form = State(initialValue: NewSessionForm(host: host))
    }

    private var agent: Agent { form.agent }
    private var conversation: ConversationChoice { form.conversation }
    private var locked: Bool { form.locked }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Picker("Agent", selection: Binding { agent } set: { form.pick(agent: $0) }) {
                        Text(Agent.claude.displayName).tag(Agent.claude)
                        Text(Agent.codex.displayName).tag(Agent.codex)
                    }
                    .pickerStyle(.segmented)
                }
                .disabled(locked)
                directories.disabled(locked)
                if form.showsHistory {
                    Section {
                        NavigationLink {
                            ConversationPicker(choice: conversation, open: { conversation in
                                let session = "\(agent.rawValue):\(conversation)"
                                // It is in the list already: there, in place of this form.
                                guard host.sessions[session].map({ $0.summary.section != .ended }) == true else { return nil }
                                return {
                                    dismiss()
                                    model.open(host: host.id, session: session)
                                }
                            }) { more, shows in
                                Task { await form.loadHistory(more: more, shows: shows) }
                            }
                        } label: {
                            LabeledContent("Conversation") {
                                Text(conversation.picked?.name ?? String(localized: "New Conversation"))
                                    .lineLimit(typeSize.isAccessibilitySize ? 3 : 1)
                            }
                        }
                        // In the form itself, not under it: nothing is sent to the agent.
                        if let mac = conversation.picked?.mac, mac.opens {
                            ReadNote(mac: mac, written: form.written)
                        }
                    } footer: {
                        if let mac = conversation.picked?.mac, mac.hold != nil, !mac.opens {
                            Text(mac.state == .idle
                                 ? "It's open at the Mac. Launch closes it in the terminal there. Anything typed there but not sent is lost."
                                 : "It's working at the Mac. Launch asks whether to wait for that.")
                        }
                    }
                    .disabled(locked)
                }
                if form.selected?.git == true, conversation.picked == nil {
                    Section {
                        Toggle("Worktree", isOn: $form.worktree)
                    } footer: {
                        Text("Work in a new Git worktree instead of the directory itself.")
                    }
                    .disabled(locked)
                }
                Section {
                    DisclosureGroup {
                        LaunchSettingsFields(draft: $form.draft)
                    } label: {
                        // Not "Settings": that is the app's own.
                        if form.draft.modes.isEmpty {
                            LabeledContent("Model and Effort", value: form.draft.summary)
                        } else {
                            LabeledContent("Model and Permissions", value: form.draft.summary)
                        }
                    }
                }
                .disabled(locked)
                Section("First prompt") {
                    TextField("What should it do?", text: $form.prompt, axis: .vertical)
                        .lineLimit(3...10)
                    ImageChipsView(draft: form.images, locked: locked)
                    VoiceDraftView(voice: voice)
                    HStack(spacing: 12) {
                        ImageSourceButtons(draft: form.images)
                        // Dictation goes into the prompt, to look at before Launch.
                        MicButton(voice: voice) { form.prompt = form.prompt.appending(dictation: $0) }
                    }
                    .buttonStyle(.borderless)
                    .font(.title3)
                }
                .disabled(locked)
                if let unanswered = host.unansweredLaunch {
                    Section {
                        let r = unanswered.request
                        Text(r.worktree
                             ? "\(r.agent.displayName) in \(r.candidate.name), in a new worktree"
                             : "\(r.agent.displayName) in \(r.candidate.name)")
                        if r.resume != nil {
                            Text(r.copy ? "Continues a past conversation in a copy" : "Resumes a past conversation").font(.footnote).foregroundStyle(.secondary)
                        }
                        if !r.settings.isDefault {
                            Text(SettingsDraft.summary(r.settings, agent: r.agent, catalog: host.models[r.agent] ?? []))
                                .font(.footnote).foregroundStyle(.secondary)
                        }
                        if !r.prompt.isEmpty {
                            Text(r.prompt).font(.footnote).foregroundStyle(.secondary).lineLimit(3)
                        }
                        if form.editing {
                            Button("Send It as It Was") { form.sendAsItWas() }
                        } else {
                            Button("Change the Request") { form.change() }
                        }
                    } header: {
                        Text("Not answered yet")
                    } footer: {
                        Text(form.editing
                             ? "Launch sends the request as changed below; sent unchanged, it still won't start twice."
                             : "The Mac didn't answer this launch. Launch sends it again, so it won't start twice.")
                    }
                    .disabled(form.launching)
                }
                if host.state != .online {
                    Section {
                        Text("Launches are sent only while connected to the Mac.").foregroundStyle(.secondary)
                    }
                }
            }
            .searchable(text: Binding { form.query } set: { form.search($0) }, placement: .navigationBarDrawer(displayMode: .always), prompt: "Search directories")
            .autocorrectionDisabled()
            .textInputAutocapitalization(.never)
            .navigationTitle("New Session")
            .navigationBarTitleDisplayMode(.inline)
            // Once sent, the launch is the Mac's: the sheet stays until its answer.
            .interactiveDismissDisabled(form.launching)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }.disabled(form.launching)
                }
                ToolbarItem(placement: .confirmationAction) {
                    if form.launching {
                        ProgressView()
                    } else if !form.ready || voice.active {
                        // While dictating, its words would miss the request. Plain: a disabled
                        // prominent glass button looks the same as an enabled one.
                        Button(launchTitle) {}
                            .disabled(true)
                    } else {
                        Button(launchTitle) { form.launch() }
                            .buttonStyle(.glassProminent)
                            .takeOverQuestion($form.asking) { form.launch(taking: $0) }
                    }
                }
            }
        }
        // On the stack, not the form: the form goes away, and comes back, as a conversation is
        // picked on a screen of its own.
        .task(id: form.generation) {
            // Typing: wait for a pause before asking the Mac.
            if !form.query.isEmpty { try? await Task.sleep(for: .milliseconds(300)) }
            guard !Task.isCancelled else { return }
            await form.load(more: false)
        }
        .onChange(of: host.state) { _, state in
            if state == .online { form.connected() }
        }
        .onChange(of: SettledShown(settled: host.settledLaunch, openable: form.settledOpenable), initial: true) { _, _ in
            // The form as the lock left it first, whichever comes first.
            begin()
            form.showSettled()
        }
        .task(id: VocabularyFor(path: form.selected?.path, online: host.state == .online)) {
            // Words of the chosen directory, for dictation: none of another one meanwhile,
            // and asked again once connected.
            voice.vocabulary = []
            guard let path = form.selected?.path, host.state == .online,
                  let vocabulary = try? await host.vocabulary(.path(path)),
                  !Task.isCancelled, form.selected?.path == path
            else { return }
            voice.vocabulary = vocabulary.terms
        }
        .task(id: ModelsFor(agent: agent, online: host.state == .online)) {
            // The agent's models, from its catalog on the Mac: asked again once connected.
            await host.loadModels(agent)
        }
        // What it runs with when nothing is chosen, wherever and in the directory picked.
        .task(id: ModelsFor(agent: agent, online: host.state == .online)) { await host.loadDefaults(agent) }
        .task(id: VocabularyFor(path: form.directory?.path, online: host.state == .online)) {
            guard let path = form.directory?.path else { return }
            await host.loadDefaults(agent, path: path)
        }
        .onChange(of: host.models) { _, catalogs in form.use(catalogs) }
        .onChange(of: voice.leftover) { _, _ in
            // Cut short: what was heard, to look at.
            if let heard = voice.takeLeftover() { form.prompt = form.prompt.appending(dictation: heard) }
        }
        .onAppear { begin() }
        .onDisappear {
            quiet()
            form.closed(locked: lock.locked)
        }
        .onChange(of: scenePhase) { _, phase in
            // Nothing is heard once the app isn't in front.
            if phase == .background { quiet() }
        }
        .onChange(of: lock.locked) { _, locked in
            if locked { quiet() }
        }
        .task(id: HistoryFor(agent: agent, path: form.directory?.path,
                             online: host.state == .online, resumes: host.resumeAgents.contains(agent))) {
            await form.loadHistory(more: false)
        }
        // A refusal is kept on the host until acknowledged here, so a sheet closed by the
        // lock (or the app ended) shows it again when opened.
        .alert("Couldn't launch", isPresented: Binding(
            get: { shownAlert != nil },
            set: { if !$0 { acknowledge() } }
        ), presenting: shownAlert) { _ in
            Button("OK") {}
        } message: { shown in
            Text(shown.text)
        }
        .onChange(of: form.alerted, initial: true) { _, next in
            if shownAlert == nil { shownAlert = next }
        }
    }

    private func begin() {
        form.opens = { [dismiss, launched] id in
            dismiss()
            launched(id)
        }
        form.takeDraft()
    }

    @ViewBuilder
    private var directories: some View {
        Section {
            ForEach(form.candidates) { c in
                Button {
                    form.pick(c)
                } label: {
                    CandidateRow(candidate: c, selected: form.selected?.path == c.path)
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(form.selected?.path == c.path ? .isSelected : [])
            }
            if form.loading {
                HStack {
                    Spacer()
                    ProgressView()
                    Spacer()
                }
            } else if let loadError = form.loadError {
                VStack(alignment: .leading, spacing: 6) {
                    Text(loadError).foregroundStyle(.secondary)
                    Button("Try Again") { form.reload() }
                }
            } else if form.cursor != nil {
                Button("Load More") { Task { await form.load(more: true) } }
            } else if form.candidates.isEmpty {
                Text(form.query.isEmpty
                     ? "\(agent.displayName) hasn't been used in any directory on this Mac yet."
                     : "No recent directory matches.")
                    .foregroundStyle(.secondary)
            }
        } header: {
            Text("Directory")
        } footer: {
            VStack(alignment: .leading, spacing: 4) {
                if let reloaded = form.reloaded { Text(reloaded) }
                Text("Directories \(agent.displayName) was used in, newest first.")
            }
        }
    }

    private struct HistoryFor: Equatable {
        var agent: Agent
        var path: String?
        var online: Bool
        var resumes: Bool
    }

    /// Open, for a conversation another Codex has: it is only read here.
    private var launchTitle: LocalizedStringKey { form.reads ? "Open" : "Launch" }

    private struct SettledShown: Equatable {
        var settled: SettledLaunch?
        var openable: Bool
    }

    /// The alert shown was acknowledged: what it showed is done with, and anything else to
    /// tell comes next.
    private func acknowledge() {
        guard let shown = shownAlert else { return }
        form.acknowledge(shown)
        shownAlert = nil
        if let next = form.alerted { Task { shownAlert = next } }
    }

    private struct ModelsFor: Equatable {
        var agent: Agent
        var online: Bool
    }

    private struct VocabularyFor: Equatable {
        var path: String?
        var online: Bool
    }

    /// Listening ends; what was heard so far stays in the prompt, to look at.
    private func quiet() {
        let heard = voice.draft.trimmingCharacters(in: .whitespacesAndNewlines)
        if voice.active, !heard.isEmpty { form.prompt = form.prompt.appending(dictation: heard) }
        voice.cancel()
    }
}

private struct CandidateRow: View {
    let candidate: LaunchCandidate
    let selected: Bool
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        let large = typeSize.isAccessibilitySize
        // At the largest text sizes, the text gets the whole width.
        let row = large ? AnyLayout(VStackLayout(alignment: .leading, spacing: 4)) : AnyLayout(HStackLayout(spacing: 10))
        let line = large ? AnyLayout(VStackLayout(alignment: .leading)) : AnyLayout(HStackLayout())
        row {
            Image(systemName: selected ? "checkmark.circle.fill" : "folder")
                .foregroundStyle(selected ? AnyShapeStyle(.tint) : AnyShapeStyle(.secondary))
                .frame(minWidth: 22)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                line {
                    Text(candidate.name).font(.body.weight(.medium)).lineLimit(large ? 3 : 1)
                    if candidate.git {
                        Text("Git")
                            .font(.caption2.weight(.semibold))
                            .padding(.horizontal, 5).padding(.vertical, 1)
                            .background(.tint.opacity(0.15), in: Capsule())
                    }
                    if !large { Spacer() }
                    if candidate.lastUsed > 0 {
                        ElapsedText(since: Date(timeIntervalSince1970: Double(candidate.lastUsed) / 1000))
                            .font(.caption2).foregroundStyle(.secondary)
                    }
                }
                Text(candidate.path).font(.caption).foregroundStyle(.secondary)
                    .lineLimit(large ? 3 : 1).truncationMode(.head)
            }
        }
        .contentShape(Rectangle())
    }
}

/// A launch from this device: "Starting…" until it is bound, then its session; or how it ended.
struct LaunchView: View {
    let host: HostConnection
    let launchID: String
    @Environment(AppLock.self) private var lock
    @Environment(\.scenePhase) private var scenePhase
    @State private var ending = false
    @State private var confirming = false
    @State private var error: String?

    var body: some View {
        let launch = host.launches[launchID]
        Group {
            if launch == nil, let session = host.sessions.values.first(where: { $0.summary.launchID == launchID }) {
                // Known only from its session (bound and ended while the app wasn't
                // running): the session.
                SessionView(host: host, session: session)
            } else if let launch, launch.state != .failed, launch.state != .cancelled,
               let sid = launch.session, let session = host.sessions[sid] {
                // Also once it has ended, which its screen says.
                SessionView(host: host, session: session)
            } else if let launch {
                status(launch)
            } else {
                ContentUnavailableView("Unknown launch", systemImage: "questionmark.circle")
            }
        }
        .onChange(of: lock.locked) { _, locked in
            if locked { confirming = false }
        }
        .onChange(of: FailureShown(state: launch?.state, locked: lock.locked, active: scenePhase == .active,
                                   covered: error != nil || confirming),
                  initial: true) { _, shown in
            // Seen only once it shows: not behind the lock screen, a system overlay or an alert.
            if shown.state == .failed, !shown.locked, shown.active, !shown.covered { host.sawFailure(launchID) }
        }
        // Here, so it stays if the launch binds while it is shown: End by launch id then ends
        // its session.
        .confirmationDialog(LaunchView.endTitle, isPresented: $confirming, titleVisibility: .visible) {
            Button("End", role: .destructive) { Task { await end() } }
        } message: {
            Text(LaunchView.endMessage(host.launches[launchID]?.agent, in: host))
        }
        .alert("Couldn't do that", isPresented: Binding(get: { error != nil }, set: { if !$0 { error = nil } })) {
            Button("OK") {}
        } message: {
            Text(error ?? "")
        }
    }

    @ViewBuilder
    private func status(_ launch: Launch) -> some View {
        let place = URL(fileURLWithPath: launch.path).lastPathComponent
        switch launch.state {
        case .failed, .cancelled, .ended:
            ContentUnavailableView {
                Label(launch.state == .failed ? "Launch failed" : "Launch ended",
                      systemImage: launch.state == .failed ? "exclamationmark.triangle" : "stop.circle")
            } description: {
                VStack(spacing: 8) {
                    Text("\(launch.agent.displayName) in \(place)")
                    if let reason = launch.reason { Text(reason.userText) }
                    if let advice = LaunchRefusal.advice(agent: launch.agent, reason: launch.reason) {
                        Text(advice).font(.footnote)
                    }
                }
            } actions: {
                if host.failedRequest(launch.id) != nil {
                    Button("Change the Request") { host.change(failed: launch.id) }
                }
                // The Mac said it couldn't stop what this launch started: End tries again,
                // until the Mac says a stop worked.
                if host.stopFailures.contains(launch.id) {
                    Text("Denrei couldn't stop what this launch started on the Mac.").font(.footnote)
                    Button("End Again", role: .destructive) { confirming = true }
                        .disabled(ending || host.state != .online)
                }
            }
            .navigationTitle(place)
        default:
            // Starting, or bound until the session is listed.
            VStack(spacing: 16) {
                ProgressView()
                Text("Starting…").font(.headline)
                Text("\(launch.agent.displayName) in \(place)").foregroundStyle(.secondary)
                Text(launch.path).font(.caption).foregroundStyle(.secondary)
                if launch.worktree { Text("In a new worktree").font(.caption).foregroundStyle(.secondary) }
                if launch.state == .starting {
                    Button("End", role: .destructive) { confirming = true }
                        .buttonStyle(.bordered)
                        .disabled(ending || host.state != .online)
                }
            }
            .padding()
            .navigationTitle(place)
            .navigationBarTitleDisplayMode(.inline)
        }
    }

    static let endTitle = String(localized: "End this launch?")
    static func endMessage(_ agent: Agent?, in host: HostConnection) -> String {
        String(localized: "It stops on the Mac. If its session has started meanwhile, that ends too.") + "\n"
            + SessionModel.conversationStays(resumable: agent.map { !host.cannotResume($0) } ?? true)
    }

    private func end() async {
        ending = true
        defer { ending = false }
        do {
            try await host.end(launch: launchID)
        } catch {
            self.error = LaunchRefusal.text(error, for: .end)
        }
    }
}

private struct FailureShown: Equatable {
    var state: LaunchState?
    var locked: Bool
    var active: Bool
    /// An alert or dialog of the view is over it.
    var covered: Bool
}

/// The sessions whose agents still run, and launches still starting: to end several at once.
struct EndSessionsView: View {
    let host: HostConnection
    @Environment(\.dismiss) private var dismiss
    @Environment(AppLock.self) private var lock
    @Environment(\.scenePhase) private var scenePhase
    @State private var selection = Set<String>()
    @State private var confirming = false
    @State private var errors: [String] = []
    /// The Ends confirmed, while they are sent: one at a time, by this view only.
    @State private var batch: Batch?
    /// Those of `batch` not sent yet.
    @State private var pendingEnds = Set<String>()

    private struct Batch: Equatable {
        let id = UUID()
        var items: [Item]
        /// `AppLock.departures` when confirmed.
        var departures: Int
    }

    private var ending: Bool { batch != nil }

    /// What can be ended: by its launch, or by session for one whose launch this device
    /// doesn't know. By its launch, so an End that arrives after another device ended and
    /// resumed the conversation ends nothing of the new launch.
    struct Item: Identifiable, Hashable {
        enum Target: Hashable {
            case launch(String)
            case session(String)
        }
        var target: Target
        var title: String
        var agent: Agent
        var path: String
        /// Its conversation goes on at the Mac (`SessionModel.staysAtMac`).
        var staysAtMac = false
        /// Instructions wait in it, and something is scheduled in it that ending it stops.
        var queued = false
        var scheduled = false
        /// Something is lost by ending it (`SessionModel.endAsks`), or it is still starting.
        var asks = true
        /// The agent, the directory, and what else is to know.
        var detail = ""
        var id: Target { target }
    }

    static func items(_ host: HostConnection) -> [Item] {
        var items: [(item: Item, note: Note?)] = []
        for launch in host.launches.values where launch.active {
            let session = launch.session.flatMap { host.sessions[$0] }
            // Its session is another launch's now, or has ended: there is nothing of it to end.
            if let session, session.summary.launchID.map({ $0 != launch.id }) == true || !session.endable(in: host) { continue }
            let path = session?.summary.cwd ?? launch.path
            items.append((
                Item(target: .launch(launch.id), title: session?.title ?? URL(fileURLWithPath: path).lastPathComponent,
                     agent: launch.agent, path: path, staysAtMac: session?.staysAtMac(in: host) ?? false,
                     queued: (session?.summary.queue ?? 0) > 0, scheduled: session?.endsSchedule ?? false,
                     asks: session?.endAsks(in: host) ?? true),
                launch.state == .starting ? .starting : session?.openAtMac == true ? .openAtMac : nil))
        }
        // Sessions End is still offered for (a launch this device doesn't know, or one whose
        // stop failed).
        let covered = Set(items.map(\.item.target))
        for s in host.sessions.values where s.endable(in: host) {
            guard case .sessionEnd(let end) = host.endCommand(session: s.id) else { continue }
            let target: Item.Target = switch end {
            case .launch(let id): .launch(id)
            case .session(let id): .session(id)
            }
            if covered.contains(target) { continue }
            items.append((
                Item(target: target, title: s.title, agent: s.summary.agent, path: s.summary.cwd, staysAtMac: s.staysAtMac(in: host),
                     queued: s.summary.queue > 0, scheduled: s.endsSchedule,
                     asks: s.endAsks(in: host)),
                s.stopFailed(in: host) ? .stopFailed : s.openAtMac ? .openAtMac : nil))
        }
        let whats = whats(items.map(\.item))
        return items.map { item, note in
            var item = item
            let what = whats[item.target] ?? item.path
            item.detail = switch note {
            case nil: what
            case .starting: String(localized: "\(what) · starting")
            case .stopFailed: String(localized: "\(what) · couldn't be stopped")
            case .openAtMac: what + " · " + String(localized: "Open at the Mac")
            }
            return item
        }
        .sorted {
            let order = $0.title.localizedStandardCompare($1.title)
            return order == .orderedSame ? $0.detail < $1.detail : order == .orderedAscending
        }
    }

    private enum Note { case starting, stopFailed, openAtMac }

    /// The agent and the directory of each. Sessions of one name in worktrees of one repository are
    /// told apart by the worktrees' own names.
    static func whats(_ items: [Item]) -> [Item.Target: String] {
        let places = places(items.map { SessionModel.home(of: $0.path).path })
        return items.reduce(into: [:]) { whats, item in
            let home = SessionModel.home(of: item.path)
            var parts = [item.agent.displayName, places[home.path] ?? home.path]
            if home.worktree { parts.append(String(localized: "Worktree")) }
            let twin = items.contains {
                $0.target != item.target && $0.title == item.title && $0.agent == item.agent
                    && $0.path != item.path && SessionModel.home(of: $0.path).path == home.path
            }
            if twin, let name = SessionModel.worktreeName(of: item.path) { parts.append(name) }
            whats[item.target] = parts.joined(separator: " · ")
        }
    }

    /// How each of `paths` is named in the list: its directory's name, with as many of the
    /// directories above it as tell it from the others.
    static func places(_ paths: [String]) -> [String: String] {
        let parts = Dictionary(Set(paths).map { ($0, $0.split(separator: "/")) }, uniquingKeysWith: { a, _ in a })
        return parts.reduce(into: [:]) { names, entry in
            let (path, mine) = entry
            var count = 1
            while count < mine.count, parts.contains(where: { $0.key != path && $0.value.suffix(count) == mine.suffix(count) }) {
                count += 1
            }
            names[path] = count >= mine.count ? SessionHeader.short(path) : mine.suffix(count).joined(separator: "/")
        }
    }

    var body: some View {
        NavigationStack {
            let items = Self.items(host)
            List(selection: $selection) {
                ForEach(items) { item in
                    VStack(alignment: .leading, spacing: 2) {
                        Text(item.title)
                        Text(item.detail).font(.caption).foregroundStyle(.secondary)
                    }
                    .accessibilityElement(children: .combine)
                    .tag(Self.key(item.target))
                }
                if items.isEmpty {
                    Text("There is no session to end.").foregroundStyle(.secondary)
                }
                if !errors.isEmpty {
                    Section("Couldn't end") {
                        ForEach(errors, id: \.self) { Text($0).foregroundStyle(.secondary) }
                    }
                }
            }
            .environment(\.editMode, .constant(.active))
            .onChange(of: items.map(\.target)) { _, targets in
                // A row gone (ended elsewhere) leaves the selection.
                selection.formIntersection(targets.map(Self.key))
                if selection.isEmpty { confirming = false }
            }
            .navigationTitle("End Sessions")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(role: .close) { dismiss() }
                }
                ToolbarItem(placement: .bottomBar) {
                    if ending {
                        ProgressView()
                    } else {
                        let chosen = items.filter { selection.contains(Self.key($0.target)) }
                        Button("End Selected (\(chosen.count))", role: .destructive) {
                            // Asked only when something is lost by it.
                            if chosen.contains(where: \.asks) { confirming = true } else { end(chosen) }
                        }
                            .disabled(chosen.isEmpty || host.state != .online)
                    }
                }
            }
            .confirmationDialog(
                "End \(items.filter { selection.contains(Self.key($0.target)) }.count) sessions?",
                isPresented: $confirming, titleVisibility: .visible
            ) {
                Button("End", role: .destructive) {
                    // What is still listed: one ended meanwhile is gone from the list.
                    let chosen = items.filter { selection.contains(Self.key($0.target)) }
                    end(chosen)
                }
            } message: {
                Text(Self.endMessage(items.filter { selection.contains(Self.key($0.target)) }, in: host))
            }
            // Sent while the list is shown: closed, the rest aren't.
            .task(id: batch?.id) {
                guard let batch else { return }
                await end(batch)
                if self.batch?.id == batch.id { self.batch = nil }
            }
            .onChange(of: scenePhase) { _, phase in
                // Not on screen (Control Center, the app switcher): the rest aren't sent.
                if phase != .active, let batch {
                    self.batch = nil
                    note(unsent: batch.items.filter { pendingEnds.contains(Self.key($0.target)) })
                }
            }
        }
    }

    private func end(_ chosen: [Item]) {
        if !chosen.isEmpty, !ending { batch = Batch(items: chosen, departures: lock.departures) }
    }

    /// What ending `items` does. Those open at the Mac go on there.
    static func endMessage(_ items: [Item], in host: HostConnection) -> String {
        var lines: [String]
        if !items.isEmpty, items.allSatisfy(\.staysAtMac) {
            lines = [String(localized: "These sessions end here, and their conversations stay open at the Mac.")]
        } else {
            lines = [
                String(localized: "Their agents stop on the Mac, and work under way is interrupted."),
                items.contains { host.cannotResume($0.agent) }
                    ? String(localized: "The conversations stay, and you can continue them at the Mac.")
                    : String(localized: "The conversations stay, and you can resume them at any time."),
            ]
            if items.contains(where: \.staysAtMac) {
                lines.append(String(localized: "The ones open at the Mac stay open there."))
            }
        }
        if items.contains(where: \.scheduled) {
            lines.append(String(localized: "What is scheduled in them won't run while they're ended."))
        }
        if items.contains(where: \.queued) {
            lines.append(String(localized: "Instructions still waiting are discarded."))
        }
        return lines.joined(separator: "\n")
    }

    static func key(_ target: Item.Target) -> String {
        switch target {
        case .launch(let id): "l:" + id
        case .session(let id): "s:" + id
        }
    }

    private func note(unsent items: [Item]) {
        errors += items.map {
            String(localized: "\($0.title): not sent, as the app left the screen. End it again if still needed.")
        }
        pendingEnds = []
    }

    private func end(_ batch: Batch) async {
        errors = []
        pendingEnds = Set(batch.items.map { Self.key($0.target) })
        for (n, item) in batch.items.enumerated() {
            // Only as confirmed: not once the list closed, the app left the screen or locked.
            guard !Task.isCancelled, self.batch?.id == batch.id, scenePhase == .active, !lock.locked,
                  lock.departures == batch.departures
            else {
                if !pendingEnds.isEmpty { note(unsent: Array(batch.items[n...])) }
                return
            }
            pendingEnds.remove(Self.key(item.target))
            do {
                switch item.target {
                case .launch(let id): try await host.end(launch: id)
                case .session(let id): try await host.end(session: id)
                }
                selection.remove(Self.key(item.target))
            } catch {
                errors.append(String(
                    localized: "\(item.title): \(LaunchRefusal.text(error, for: .end))",
                    comment: "A session's name, then why it couldn't be ended"))
            }
        }
    }
}

/// The model, effort and (for Claude Code) permission mode pickers: in New session, and in
/// a launched session's Settings.
struct LaunchSettingsFields: View {
    @Binding var draft: SettingsDraft
    /// Without the permission mode, where it has a button of its own (a session's composer).
    var modeless = false

    var body: some View {
        // Picked through `pick`, which fits the effort to the model.
        Picker("AI Model", selection: Binding(get: { draft.shownModel }, set: { draft.pick($0) })) {
            if draft.modelDefaultListed {
                Text(verbatim: draft.defaultName).tag(SettingsDraft.Model.standard)
            }
            ForEach(draft.models(older: false), id: \.self) { model in
                Text(verbatim: draft.modelName(model)).tag(SettingsDraft.Model.named(model))
            }
            let older = draft.models(older: true)
            if !older.isEmpty {
                Section("Earlier Models") {
                    ForEach(older, id: \.self) { model in
                        Text(verbatim: draft.modelName(model)).tag(SettingsDraft.Model.named(model))
                    }
                }
            }
            Text("Other…", comment: "A model name to type in").tag(SettingsDraft.Model.other)
        }
        if draft.model == .other {
            VStack(alignment: .leading, spacing: 4) {
                TextField("Model name", text: $draft.otherModel)
                    .autocorrectionDisabled()
                    .textInputAutocapitalization(.never)
                    .font(.body.monospaced())
                if let problem = draft.modelProblem {
                    Text(problem).font(.caption).foregroundStyle(Color.badText)
                }
            }
        }
        Picker("Effort", selection: Binding(get: { draft.shownEffort }, set: { draft.effort = $0 })) {
            if draft.effortDefaultListed {
                Text(verbatim: draft.defaultName).tag(String?.none)
            }
            ForEach(draft.efforts, id: \.self) { effort in
                Text(verbatim: draft.effortLabel(effort)).tag(String?.some(effort))
            }
        }
        if !modeless, !draft.modes.isEmpty {
            NavigationLink {
                ModeList(agent: draft.agent, modes: draft.modes, defaultListed: draft.modeDefaultListed,
                         selection: Binding(get: { draft.shownMode }, set: { draft.mode = $0 }))
            } label: {
                LabeledContent("Permission Mode") {
                    Text(draft.shownMode.map { PermissionModes.name($0, agent: draft.agent) } ?? draft.defaultName)
                }
            }
            if let about = PermissionModes.about(draft.shownMode, agent: draft.agent) {
                Text(about).font(.footnote).foregroundStyle(.secondary)
            }
        }
        if draft.defaults == nil, !draft.modelDefaultOffered || !draft.effortDefaultOffered {
            Text("Codex can't take a running session back to its default model or effort.")
                .font(.footnote).foregroundStyle(.secondary)
        }
    }
}

/// A launched session's settings, to look at and change while it is idle
/// (docs/spec/07-ios-app.md#session).
struct LaunchSettingsSheet: View {
    let host: HostConnection
    let session: SessionModel
    @State private var draft: SettingsDraft
    @State private var sending = false
    @State private var error: String?
    @Environment(\.dismiss) private var dismiss

    init(host: HostConnection, session: SessionModel) {
        self.host = host
        self.session = session
        let current = session.summary.launchSettings
        let catalog = host.models[session.summary.agent] ?? []
        var draft = SettingsDraft(agent: session.summary.agent, settings: current, current: current,
                                  catalog: catalog, modes: host.permissionModes[session.summary.agent])
        draft.use(defaultsOf: host, path: session.summary.cwd)
        draft.runs = session.summary.launchRuns
        _draft = State(initialValue: draft)
    }

    var body: some View {
        let blocked = session.settingsBlocked(in: host)
        NavigationStack {
            Form {
                Section {
                    LaunchSettingsFields(draft: $draft, modeless: true)
                } footer: {
                    VStack(alignment: .leading, spacing: 4) {
                        if let blocked { Text(blocked) }
                        if session.summary.agent == .codex {
                            Text("New settings apply from Codex's next turn.")
                        } else if session.openAtMac {
                            Text("New settings apply once the conversation goes on here.")
                        } else if session.takesSettingsAnytime {
                            Text("Claude Code takes new settings at once; the conversation goes on.")
                        } else {
                            Text("Claude Code restarts to take new settings; the conversation goes on.")
                        }
                    }
                }
                .disabled(sending)
            }
            .navigationTitle("Model and Effort")
            .navigationBarTitleDisplayMode(.inline)
            .interactiveDismissDisabled(sending)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }.disabled(sending)
                }
                ToolbarItem(placement: .confirmationAction) {
                    if sending {
                        ProgressView()
                    } else {
                        Button("Apply") { apply() }
                            .disabled(blocked != nil || !draft.changed)
                    }
                }
            }
            .onChange(of: session.summary.launchSettings) { before, now in
                draft.follow(now, from: before)
            }
            // The agent's models, from its catalog on the Mac.
            .task(id: host.state == .online) { await host.loadModels(session.summary.agent) }
            // What it runs with when nothing is chosen.
            .task(id: host.state == .online) { await host.loadDefaults(session.summary.agent, path: session.summary.cwd) }
            .onChange(of: host.launchDefaults, initial: true) { _, _ in draft.use(defaultsOf: host, path: session.summary.cwd) }
            .onChange(of: session.summary.launchRuns) { _, runs in draft.runs = runs }
            .onChange(of: host.models[session.summary.agent] ?? [], initial: true) { _, catalog in
                draft.use(catalog)
                draft.listedModes = host.permissionModes[session.summary.agent] ?? draft.listedModes
            }
            .alert("Couldn't change the settings", isPresented: Binding(get: { error != nil }, set: { if !$0 { error = nil } })) {
                Button("OK") {}
            } message: {
                Text(error ?? "")
            }
        }
    }

    private func apply() {
        guard let settings = draft.settings, !sending else { return }
        sending = true
        Task {
            defer { sending = false }
            do {
                // What happens next ("restarting", say); how it went comes as a notice.
                let message = try await host.change(settings: settings, keep: draft.kept, of: session.id)
                session.settingsAnswered(message)
                dismiss()
            } catch {
                self.error = LaunchRefusal.text(error, for: .settings)
            }
        }
    }
}
