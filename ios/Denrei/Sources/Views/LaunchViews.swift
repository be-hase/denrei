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
    let form: NewSessionForm
    /// Another Mac was picked.
    let pick: (HostConnection) -> Void
    /// With the id of the launch once the Mac took it.
    let launched: (String) -> Void
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var voice = VoiceInput()
    @Environment(\.scenePhase) private var scenePhase
    @Environment(AppLock.self) private var lock
    @Environment(\.dynamicTypeSize) private var typeSize
    /// What the alert shows: the kept refusal or a send error, one at a time.
    @State private var shownAlert: String?

    private var host: HostConnection { form.host }
    private var agent: Agent { form.agent }
    private var locked: Bool { form.locked }

    var body: some View {
        @Bindable var form = form
        NavigationStack {
            Form {
                if model.hosts.count > 1 { macs.disabled(form.launching) }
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
                            ConversationPicker(form: form, open: { conversation in
                                let session = "\(agent.rawValue):\(conversation)"
                                // It is in the list already: there, in place of this form.
                                guard let listed = host.sessions[session], listed.section != .ended else { return nil }
                                return {
                                    form.give(to: listed)
                                    dismiss()
                                    model.open(host: host.id, session: session)
                                }
                            }) { more, shows in
                                Task { await form.loadHistory(more: more, shows: shows) }
                            }
                        } label: {
                            LabeledContent("Conversation") {
                                Text(form.picked?.name ?? String(localized: "New Conversation"))
                                    .lineLimit(typeSize.isAccessibilitySize ? 3 : 1)
                            }
                        }
                        // In the form itself, not under it: nothing is sent to the agent.
                        if let mac = form.picked?.mac, mac.opens {
                            ReadNote(mac: mac, written: form.hasWritten)
                        }
                    } footer: {
                        if let mac = form.picked?.mac, mac.hold != nil, !mac.opens {
                            Text(mac.state == .idle
                                 ? "It's open at the Mac. Launch closes it in the terminal there. Anything typed there but not sent is lost."
                                 : "It's working at the Mac. Launch asks whether to wait for that.")
                        }
                    }
                    .disabled(locked)
                }
                if form.selected?.git == true, form.picked == nil {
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
                        if form.draft.shown.hasModes {
                            LabeledContent("Model and Permissions", value: form.draft.shown.summary)
                        } else {
                            LabeledContent("Model and Effort", value: form.draft.shown.summary)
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
                        ImageSourceButtons(draft: form.images, videoBytes: host.videoBytes)
                        // Dictation goes into the prompt, to look at before Launch.
                        MicButton(voice: voice) { form.prompt = form.prompt.appending(dictation: $0) }
                    }
                    .buttonStyle(.borderless)
                    .font(.title3)
                }
                .disabled(locked)
                if form.tellsUnanswered, let unanswered = host.unansweredLaunch {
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
                        // Sent again, it is waited for: there is nothing to tap.
                        if !form.launching {
                            Text(form.editing
                                 ? "Launch sends the request as changed below; sent unchanged, it still won't start twice."
                                 : "The Mac didn't answer this launch. Launch sends it again, so it won't start twice.")
                        }
                    }
                    .disabled(form.launching)
                }
                if host.state != .online {
                    Section {
                        Text("Launches are sent only while connected to the Mac.").foregroundStyle(.secondary)
                    }
                }
            }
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
        .task(id: VocabularyFor(path: form.selected?.path, online: host.state == .online)) {
            guard let path = form.selected?.path else { return }
            await host.loadDefaults(agent, path: path)
        }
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
        .task(id: HistoryFor(agent: agent, path: form.selected?.path,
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
            Text(shown)
        }
        .onChange(of: form.error, initial: true) { _, next in
            if shownAlert == nil { shownAlert = next }
        }
    }

    private func begin() {
        form.opens = { [dismiss, launched] id in
            dismiss()
            launched(id)
        }
    }

    private var macs: some View {
        Section("Which Mac") {
            ForEach(model.hosts) { mac in
                let picked = mac === host
                Button { if !picked { pick(mac) } } label: {
                    HStack {
                        Text(mac.hostName).foregroundStyle(mac.takesNewSession ? .primary : .secondary)
                        Spacer()
                        if mac.state != .online {
                            Text(mac.away ? "Not Connected" : "Connecting…").font(.footnote).foregroundStyle(.secondary)
                        }
                        if picked {
                            Image(systemName: "checkmark").foregroundStyle(.tint).fontWeight(.semibold)
                                .accessibilityHidden(true)
                        }
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .disabled(!mac.takesNewSession)
                .accessibilityAddTraits(picked ? .isSelected : [])
            }
        }
    }

    /// The latest few, and the one picked: all of them are in a list of their own.
    private var directories: some View {
        Section("Directory") {
            ForEach(form.few) { c in
                CandidateButton(candidate: c, form: form)
            }
            if form.further {
                NavigationLink { DirectoryPicker(form: form) } label: { Text("All Directories").foregroundStyle(.tint) }
            }
            if !form.known {
                DirectoriesNotListed(form: form)
            } else if form.few.isEmpty {
                NoDirectories(agent: agent)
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
        if form.error == shown { form.acknowledge() }
        shownAlert = nil
        if let next = form.error { Task { shownAlert = next } }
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

/// Every directory the agent was used in, and a search among them.
private struct DirectoryPicker: View {
    let form: NewSessionForm
    @Environment(\.dismiss) private var dismiss
    @Environment(AppLock.self) private var lock

    var body: some View {
        List {
            Section {
                ForEach(form.directories) { c in
                    CandidateButton(candidate: c, form: form) { dismiss() }
                }
                if form.loading || form.loadError != nil {
                    DirectoriesNotListed(form: form)
                } else if form.more {
                    Button("Load More") { Task { await form.load(more: true) } }
                } else if form.candidates.isEmpty {
                    if form.query.isEmpty {
                        NoDirectories(agent: form.agent)
                    } else {
                        Text("No recent directory matches.").foregroundStyle(.secondary)
                    }
                }
            } footer: {
                VStack(alignment: .leading, spacing: 4) {
                    if let reloaded = form.reloaded { Text(reloaded) }
                    Text("Directories \(form.agent.displayName) was used in, newest first.")
                }
            }
        }
        .disabled(form.locked)
        .searchable(text: Binding { form.query } set: { form.search($0) }, placement: .navigationBarDrawer(displayMode: .always), prompt: "Search directories")
        .autocorrectionDisabled()
        .textInputAutocapitalization(.never)
        .navigationTitle("Directory")
        .navigationBarTitleDisplayMode(.inline)
        .onDisappear {
            // The lock closes the form, which stays for its next opening.
            if !lock.locked { form.search("") }
        }
    }
}

/// The directories are being listed, or couldn't be.
private struct DirectoriesNotListed: View {
    let form: NewSessionForm

    var body: some View {
        if let error = form.loadError {
            VStack(alignment: .leading, spacing: 6) {
                Text(error).foregroundStyle(.secondary)
                Button("Try Again") { form.reload() }
            }
        } else {
            HStack {
                Spacer()
                ProgressView()
                Spacer()
            }
        }
    }
}

private struct NoDirectories: View {
    let agent: Agent

    var body: some View {
        Text("\(agent.displayName) hasn't been used in any directory on this Mac yet.").foregroundStyle(.secondary)
    }
}

private struct CandidateButton: View {
    let candidate: LaunchCandidate
    let form: NewSessionForm
    var picked: () -> Void = {}

    var body: some View {
        let selected = form.selected?.path == candidate.path
        Button {
            form.pick(candidate)
            picked()
        } label: {
            CandidateRow(candidate: candidate, selected: selected)
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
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
            if shown.state == .failed, !shown.locked, shown.active, !shown.covered { host.launching.sawFailure(launchID) }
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
                Label {
                    Text(launch.state == .failed ? "Launch failed" : "Launch ended")
                } icon: {
                    if launch.state == .failed {
                        Image(systemName: "exclamationmark.triangle").foregroundStyle(.red)
                    } else {
                        Image(systemName: "stop.circle")
                    }
                }
            } description: {
                VStack(spacing: 8) {
                    Text("\(launch.agent.displayName) in \(place)")
                    if let reason = launch.reason { Text(reason.userText) }
                    if let advice = advice(agent: launch.agent, reason: launch.reason) {
                        Text(advice.text).font(.footnote)
                    }
                }
            } actions: {
                if host.launching.changeable.contains(launch.id) {
                    Button("Change the Request") { host.launching.change(failed: launch.id) }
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
            try await host.send(.sessionEnd(.launch(launchID)))
        } catch {
            self.error = error.words(for: .end).text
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

    private struct Batch {
        let id = UUID()
        var items: [EndItem]
        /// `AppLock.departures` when confirmed.
        var departures: Int
    }

    private var ending: Bool { batch != nil }

    var body: some View {
        NavigationStack {
            let items = host.ends
            List(selection: $selection) {
                ForEach(items) { item in
                    VStack(alignment: .leading, spacing: 2) {
                        Text(item.title)
                        Text(item.detail).font(.caption).foregroundStyle(.secondary)
                    }
                    .accessibilityElement(children: .combine)
                    .tag(item.id)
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
            .onChange(of: items.map(\.id)) { _, ids in
                // A row gone (ended elsewhere) leaves the selection.
                selection.formIntersection(ids)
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
                        let chosen = items.filter { selection.contains($0.id) }
                        Button("End Selected (\(chosen.count))", role: .destructive) {
                            // Asked only when something is lost by it.
                            if chosen.contains(where: \.asks) { confirming = true } else { end(chosen) }
                        }
                            .disabled(chosen.isEmpty || host.state != .online)
                    }
                }
            }
            .confirmationDialog(
                "End \(items.filter { selection.contains($0.id) }.count) sessions?",
                isPresented: $confirming, titleVisibility: .visible
            ) {
                Button("End", role: .destructive) {
                    // What is still listed: one ended meanwhile is gone from the list.
                    let chosen = items.filter { selection.contains($0.id) }
                    end(chosen)
                }
            } message: {
                Text(EndItem.message(items.filter { selection.contains($0.id) }))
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
                    note(unsent: batch.items.filter { pendingEnds.contains($0.id) })
                }
            }
        }
    }

    private func end(_ chosen: [EndItem]) {
        if !chosen.isEmpty, !ending { batch = Batch(items: chosen, departures: lock.departures) }
    }

    private func note(unsent items: [EndItem]) {
        errors += items.map {
            String(localized: "\($0.title): not sent, as the app left the screen. End it again if still needed.")
        }
        pendingEnds = []
    }

    private func end(_ batch: Batch) async {
        errors = []
        pendingEnds = Set(batch.items.map { $0.id })
        for (n, item) in batch.items.enumerated() {
            // Only as confirmed: not once the list closed, the app left the screen or locked.
            guard !Task.isCancelled, self.batch?.id == batch.id, scenePhase == .active, !lock.locked,
                  lock.departures == batch.departures
            else {
                if !pendingEnds.isEmpty { note(unsent: Array(batch.items[n...])) }
                return
            }
            pendingEnds.remove(item.id)
            do {
                try await host.send(item.command)
                selection.remove(item.id)
            } catch {
                errors.append(String(
                    localized: "\(item.title): \(error.words(for: .end).text)",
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
        let shown = draft.shown
        // Picked through `pick`, which fits the effort to the model.
        Picker("AI Model", selection: Binding(get: { shown.model }, set: { draft.pick($0) })) {
            ForEach(shown.models) { row($0) }
            if !shown.older.isEmpty {
                Section("Earlier Models") {
                    ForEach(shown.older) { row($0) }
                }
            }
            Text("Other…", comment: "A model name to type in").tag(SettingsDraft.Model.other)
        }
        if draft.model == .other {
            VStack(alignment: .leading, spacing: 4) {
                TextField("Model name", text: Binding(get: { draft.typed }, set: { draft.type($0) }))
                    .autocorrectionDisabled()
                    .textInputAutocapitalization(.never)
                    .font(.body.monospaced())
                if let problem = shown.problem {
                    Text(problem).font(.caption).foregroundStyle(Color.badText)
                }
            }
        }
        Picker("Effort", selection: Binding(get: { shown.effort }, set: { draft.effort = $0 })) {
            ForEach(shown.efforts) { effort in
                Text(verbatim: effort.name).tag(effort.id)
            }
        }
        if !modeless, shown.hasModes {
            NavigationLink {
                ModeList(agent: draft.agent, modes: shown.modes,
                         selection: Binding(get: { draft.shown.mode }, set: { draft.mode = $0 }))
            } label: {
                LabeledContent("Permission Mode") {
                    Text(mode(of: shown).name)
                }
            }
            if let about = mode(of: shown).about {
                Text(about).font(.footnote).foregroundStyle(.secondary)
            }
        }
        if shown.noWayBack {
            Text("Codex can't take a running session back to its default model or effort.")
                .font(.footnote).foregroundStyle(.secondary)
        }
    }

    private func row(_ model: Pick) -> some View {
        Text(verbatim: model.name).tag(model.id.map(SettingsDraft.Model.named) ?? .standard)
    }

    private func mode(of shown: SettingsDraft.Shown) -> Pick {
        shown.modes.first { $0.id == shown.mode } ?? PermissionModes.pick(shown.mode, agent: draft.agent)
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
        draft.runs = session.runs
        _draft = State(initialValue: draft)
    }

    var body: some View {
        let blocked = session.may.settingsBlocked
        NavigationStack {
            Form {
                Section {
                    LaunchSettingsFields(draft: $draft, modeless: true)
                } footer: {
                    VStack(alignment: .leading, spacing: 4) {
                        if let blocked { Text(blocked) }
                        if session.summary.agent == .codex {
                            Text("New settings apply from Codex's next turn.")
                        } else if session.may.openAtMac {
                            Text("New settings apply once the conversation goes on here.")
                        } else if session.may.settingsAnytime {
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
                            .disabled(blocked != nil || !draft.shown.changed)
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
            .onChange(of: session.runs) { _, runs in draft.runs = runs }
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
        let shown = draft.shown
        guard let settings = shown.settings, !sending else { return }
        sending = true
        Task {
            defer { sending = false }
            do {
                // What happens next ("restarting", say); how it went comes as a notice.
                let message = try await host.change(settings: settings, keep: shown.kept, of: session.id)
                session.settingsAnswered(message)
                dismiss()
            } catch {
                self.error = error.words(for: .settings).text
            }
        }
    }
}
