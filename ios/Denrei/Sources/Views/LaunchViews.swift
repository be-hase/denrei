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
    @State private var agent = LastAgent.read()
    @State private var query = ""
    /// The directories listed, for `listed`.
    @State private var candidates: [LaunchCandidate] = []
    @State private var cursor: String?
    @State private var listed = ListKey(agent: .claude, query: "")
    /// Counts the lists asked for: a page that comes back for an older one is dropped.
    @State private var generation = 0
    @State private var loading = false
    @State private var loadError: String?
    /// The Mac's list changed under the cursor, so it was loaded again from the start.
    @State private var reloaded: String?
    /// A directory of `selectedAgent`'s list.
    @State private var selected: LaunchCandidate?
    @State private var selectedAgent: Agent = .claude
    @State private var worktree = false
    @State private var prompt = ""
    @State private var launching = false
    @State private var error: String?
    /// The images of the first prompt.
    @State private var images = ImageDraft()
    /// Sent and taken: nothing of the form is kept.
    @State private var taken = false
    /// What was taken is what the form has (`HostConnection.isForm`).
    @State private var ownTaken = false
    @State private var voice = VoiceInput()
    @Environment(\.scenePhase) private var scenePhase
    @Environment(AppLock.self) private var lock
    @Environment(\.dynamicTypeSize) private var typeSize
    /// What the alert shows: the kept refusal or a send error, one at a time.
    @State private var shownAlert: ShownAlert?

    private struct ShownAlert: Equatable {
        var text: String
        /// The command of the kept refusal it shows; nil for an error.
        var refusal: String?
    }
    /// Changing the unanswered launch in the form. It stays kept on the host until another
    /// request is sent: one sent unchanged keeps its command id, so the Mac doesn't start it
    /// twice.
    @State private var editing = false
    /// Worktree as chosen for each agent and directory (or as a request put back had it),
    /// brought back when that directory is picked again for that agent.
    @State private var worktrees: [String: Bool] = [:]
    /// The settings as set for each agent, by its raw value: from those last launched with.
    @State private var settings: [String: SettingsDraft] = [:]
    /// What the past conversation picked does at the Mac, while what becomes of that is asked.
    @State private var asking: AtMac?
    /// The past conversations of the directory picked (`launch.history`), and the one picked to
    /// go on with.
    @State private var conversation = ConversationChoice()

    private struct ListKey: Equatable {
        var agent: Agent
        var query: String
    }

    /// What the alert tells: the kept refusal first, then an error.
    private var alerted: ShownAlert? {
        if let settled = host.settledLaunch, let refusal = settled.refusal {
            return ShownAlert(text: refusal, refusal: settled.commandID)
        }
        return error.map { ShownAlert(text: $0) }
    }

    /// The choices can't change while a launch is under way or unanswered: Launch sends the
    /// unanswered one again.
    private var locked: Bool { launching || (host.unansweredLaunch != nil && !editing) }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Picker("Agent", selection: Binding { agent } set: {
                        agent = $0
                        LastAgent.picked($0)
                    }) {
                        Text(Agent.claude.displayName).tag(Agent.claude)
                        Text(Agent.codex.displayName).tag(Agent.codex)
                    }
                    .pickerStyle(.segmented)
                }
                .disabled(locked)
                directories.disabled(locked)
                if showsHistory {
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
                                Task { await loadHistory(more: more, shows: shows) }
                            }
                        } label: {
                            LabeledContent("Conversation") {
                                Text(conversation.picked?.name ?? String(localized: "New Conversation"))
                                    .lineLimit(typeSize.isAccessibilitySize ? 3 : 1)
                            }
                        }
                        // In the form itself, not under it: nothing is sent to the agent.
                        if let mac = conversation.picked?.mac, mac.opens {
                            ReadNote(mac: mac, written: !images.isEmpty || !prompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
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
                if let selected, selected.git, conversation.picked == nil {
                    Section {
                        Toggle("Worktree", isOn: $worktree)
                    } footer: {
                        Text("Work in a new Git worktree instead of the directory itself.")
                    }
                    .disabled(locked)
                }
                Section {
                    DisclosureGroup {
                        LaunchSettingsFields(draft: settingsDraft)
                    } label: {
                        // Not "Settings": that is the app's own.
                        if settingsDraft.wrappedValue.modes.isEmpty {
                            LabeledContent("Model and Effort", value: settingsDraft.wrappedValue.summary)
                        } else {
                            LabeledContent("Model and Permissions", value: settingsDraft.wrappedValue.summary)
                        }
                    }
                }
                .disabled(locked)
                Section("First prompt") {
                    TextField("What should it do?", text: $prompt, axis: .vertical)
                        .lineLimit(3...10)
                    ImageChipsView(draft: images, locked: locked)
                    VoiceDraftView(voice: voice)
                    HStack(spacing: 12) {
                        ImageSourceButtons(draft: images)
                        // Dictation goes into the prompt, to look at before Launch.
                        MicButton(voice: voice) { prompt = prompt.appending(dictation: $0) }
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
                        if editing {
                            Button("Send It as It Was") { editing = false }
                        } else {
                            Button("Change the Request") {
                                restore(unanswered)
                                editing = true
                            }
                        }
                    } header: {
                        Text("Not answered yet")
                    } footer: {
                        Text(editing
                             ? "Launch sends the request as changed below; sent unchanged, it still won't start twice."
                             : "The Mac didn't answer this launch. Launch sends it again, so it won't start twice.")
                    }
                    .disabled(launching)
                }
                if host.state != .online {
                    Section {
                        Text("Launches are sent only while connected to the Mac.").foregroundStyle(.secondary)
                    }
                }
            }
            .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .always), prompt: "Search directories")
            .autocorrectionDisabled()
            .textInputAutocapitalization(.never)
            .navigationTitle("New Session")
            .navigationBarTitleDisplayMode(.inline)
            // Once sent, the launch is the Mac's: the sheet stays until its answer.
            .interactiveDismissDisabled(launching)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }.disabled(launching)
                }
                ToolbarItem(placement: .confirmationAction) {
                    if launching {
                        ProgressView()
                    } else if (selected == nil && (host.unansweredLaunch == nil || editing)) || host.state != .online
                                // Its words would miss the request.
                                || !images.sendable || voice.active
                                || (settingsDraft.wrappedValue.settings == nil && (host.unansweredLaunch == nil || editing)) {
                        // Plain: a disabled prominent glass button looks the same as an enabled one.
                        Button(launchTitle) {}
                            .disabled(true)
                    } else {
                        Button(launchTitle) { launch() }
                            .buttonStyle(.glassProminent)
                            .takeOverQuestion($asking) { launch(taking: $0) }
                    }
                }
            }
        }
        // On the stack, not the form: the form goes away, and comes back, as a conversation is
        // picked on a screen of its own.
        .onChange(of: ListKey(agent: agent, query: query), initial: true) { _, key in
            // What was listed for another agent or query can't be picked any more.
            generation += 1
            listed = key
            reloaded = nil
            candidates = []
            cursor = nil
            loadError = nil
            loading = false
            // Only what is listed can be picked.
            selected = nil
            conversation.move(to: nil, of: agent)
        }
        .task(id: generation) {
            // Typing: wait for a pause before asking the Mac.
            if !query.isEmpty { try? await Task.sleep(for: .milliseconds(300)) }
            guard !Task.isCancelled else { return }
            await load(more: false)
        }
        .onChange(of: host.state) { _, state in
            // Reconnected after a failed load: try again.
            if state == .online, loadError != nil { generation += 1 }
            // Uploads cut off by the connection go on.
            if state == .online { images.resume(to: host) }
        }
        .onChange(of: SettledShown(settled: host.settledLaunch, openable: settledOpenable), initial: true) { _, now in
            // The form as the lock left it first, whichever comes first.
            takeDraft()
            // The answer to a launch whose wait was given up (also while this was closed):
            // a send under way takes it when it ends. A launch not known here yet (the
            // app restarted, the Mac not reached) waits until it can be opened.
            guard let settled = now.settled, !launching, settled.launch == nil || now.openable else { return }
            show(settled)
        }
        .task(id: VocabularyFor(path: selected?.path, online: host.state == .online)) {
            // Words of the chosen directory, for dictation: none of another one meanwhile,
            // and asked again once connected.
            voice.vocabulary = []
            guard let path = selected?.path, host.state == .online,
                  let vocabulary = try? await host.vocabulary(.path(path)),
                  !Task.isCancelled, selected?.path == path
            else { return }
            voice.vocabulary = vocabulary.terms
        }
        .task(id: ModelsFor(agent: agent, online: host.state == .online)) {
            // The agent's models, from its catalog on the Mac: asked again once connected.
            await host.loadModels(agent)
        }
        // What it runs with when nothing is chosen, wherever and in the directory picked.
        .task(id: ModelsFor(agent: agent, online: host.state == .online)) { await host.loadDefaults(agent) }
        .task(id: VocabularyFor(path: selectedAgent == agent ? selected?.path : nil, online: host.state == .online)) {
            guard selectedAgent == agent, let path = selected?.path else { return }
            await host.loadDefaults(agent, path: path)
        }
        .onChange(of: host.models) { _, catalogs in
            // Drafts made before the catalog came take it.
            for (key, draft) in settings {
                var draft = draft
                draft.use(catalogs[draft.agent] ?? draft.catalog)
                draft.listedModes = host.permissionModes[draft.agent] ?? draft.listedModes
                settings[key] = draft
            }
        }
        .onChange(of: voice.leftover) { _, _ in
            // Cut short: what was heard, to look at.
            if let heard = voice.takeLeftover() { prompt = prompt.appending(dictation: heard) }
        }
        .onAppear { takeDraft() }
        .onDisappear {
            quiet()
            // Closed by the lock (not by Cancel or a launch): kept for the next opening.
            // Whatever it holds, even emptied: the agent and Worktree chosen are part of it.
            host.launchDraft = form.kept(locked: lock.locked, taken: taken)
            // Given up (Cancel): its own uploads are discarded on the Mac, but not those of
            // the unanswered request, which may still be sent again.
            if taken || host.launchDraft == nil { host.changed(taken: ownTaken) }
            if host.launchDraft == nil, !taken {
                images.clear(keeping: Set(host.unansweredLaunch?.request.attachments ?? []))
            }
        }
        .onChange(of: scenePhase) { _, phase in
            // Nothing is heard once the app isn't in front.
            if phase == .background { quiet() }
        }
        .onChange(of: lock.locked) { _, locked in
            if locked { quiet() }
        }
        .onChange(of: selected) { _, c in
            // What was picked in another directory can't be resumed here.
            conversation.move(to: c?.path, of: agent)
            // Each directory's own choice: off until chosen for it.
            worktree = c.map { (worktrees[Self.key(agent, $0.path)] ?? false) && $0.git } ?? false
            remember()
        }
        .onChange(of: worktree) { _, _ in remember() }
        .task(id: HistoryFor(agent: agent, path: selectedAgent == agent ? selected?.path : nil,
                             online: host.state == .online, resumes: host.resumeAgents.contains(agent))) {
            await loadHistory(more: false)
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
        .onChange(of: alerted, initial: true) { _, next in
            if shownAlert == nil { shownAlert = next }
        }
    }

    @ViewBuilder
    private var directories: some View {
        Section {
            ForEach(candidates) { c in
                Button {
                    selected = c
                    selectedAgent = listed.agent
                } label: {
                    CandidateRow(candidate: c, selected: selected?.path == c.path)
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(selected?.path == c.path ? .isSelected : [])
            }
            if loading {
                HStack {
                    Spacer()
                    ProgressView()
                    Spacer()
                }
            } else if let loadError {
                VStack(alignment: .leading, spacing: 6) {
                    Text(loadError).foregroundStyle(.secondary)
                    Button("Try Again") { generation += 1 }
                }
            } else if cursor != nil {
                Button("Load More") { Task { await load(more: true) } }
            } else if candidates.isEmpty {
                Text(query.isEmpty
                     ? "\(agent.displayName) hasn't been used in any directory on this Mac yet."
                     : "No recent directory matches.")
                    .foregroundStyle(.secondary)
            }
        } header: {
            Text("Directory")
        } footer: {
            VStack(alignment: .leading, spacing: 4) {
                if let reloaded { Text(reloaded) }
                Text("Directories \(agent.displayName) was used in, newest first.")
            }
        }
    }

    /// Whether the choice of conversation shows: a directory is picked, and the Mac lists its
    /// past conversations, or one of a request put back is picked.
    private var showsHistory: Bool {
        selected != nil && selectedAgent == agent
            && (conversation.picked != nil || host.resumeAgents.contains(agent) && !conversation.unsupported)
    }

    private struct HistoryFor: Equatable {
        var agent: Agent
        var path: String?
        var online: Bool
        var resumes: Bool
    }

    /// The first page of the picked directory's past conversations (from `.task`, whenever
    /// the directory changes), or the next.
    private func loadHistory(more: Bool, shows: (PastConversation) -> Bool = { _ in true }) async {
        guard let path = selectedAgent == agent ? selected?.path : nil, host.resumeAgents.contains(agent) else {
            conversation.clear()
            return
        }
        guard more || host.state == .online else {
            conversation.notConnected()
            return
        }
        let agent = agent
        await conversation.load(more: more, shows: shows) { cursor in
            try await host.history(agent: agent, path: path, cursor: cursor)
        }
    }

    /// The first page of `listed` (from `.task`, whenever `generation` moves), or the next.
    private func load(more: Bool) async {
        let asked = generation
        let key = listed
        let from = more ? cursor : nil
        if !more {
            // Only what is listed can be picked.
            candidates = []
            cursor = nil
            selected = nil
        }
        guard host.state == .online else {
            loading = false
            loadError = String(localized: "Not connected to the Mac.")
            return
        }
        loading = true
        loadError = nil
        defer { if generation == asked { loading = false } }
        do {
            let page = try await host.candidates(agent: key.agent, query: key.query, cursor: from)
            guard generation == asked else { return }
            // A page may repeat one the list has, if the Mac's list changed in between.
            let known = Set(candidates.map(\.path))
            candidates += page.candidates.filter { !known.contains($0.path) }
            cursor = page.cursor
            pickKept()
        } catch let failed as HostConnection.CommandFailed where failed.code == "bad_request" && from != nil {
            // The Mac's list changed, and the cursor with it: the list from the start.
            guard generation == asked else { return }
            reloaded = LaunchRefusal.text(failed, for: .candidates)
            generation += 1
        } catch {
            guard generation == asked else { return }
            loadError = LaunchRefusal.text(error, for: .candidates)
        }
    }

    /// Picks the directory of the past conversation kept, and that conversation with it, once
    /// its agent's directories are listed. One not on the pages loaded is listed first: the
    /// Mac checks it as any other.
    private func pickKept() {
        guard let kept = conversation.kept, kept.agent == agent, listed == ListKey(agent: agent, query: ""), !candidates.isEmpty else { return }
        if !candidates.contains(where: { $0.path == kept.candidate.path }) { candidates.insert(kept.candidate, at: 0) }
        selected = candidates.first { $0.path == kept.candidate.path }
        selectedAgent = agent
        conversation.pickKept()
    }

    /// Open, for a conversation another Codex has: it is only read here.
    private var launchTitle: LocalizedStringKey {
        let resending = host.unansweredLaunch != nil && !editing
        return !resending && conversation.picked?.mac?.opens == true ? "Open" : "Launch"
    }

    /// Decides what Launch sends as it is tapped (a late answer coming meanwhile can't change
    /// it), then sends it.
    private func launch() {
        let resending = host.unansweredLaunch != nil && !editing
        guard !resending, let mac = conversation.picked?.mac, !mac.opens, let hold = mac.hold else { return launch(taking: nil) }
        // A terminal at the Mac has the conversation: closed there for this, or once it is done.
        if mac.state == .idle { launch(taking: TakeOver(hold: hold)) } else { asking = mac }
    }

    private func launch(taking takeOver: TakeOver?) {
        guard !launching else { return }
        // Answered just before the tap: the tap meant sending it again, so it opens instead.
        if !editing, host.unansweredLaunch == nil, let settled = host.settledLaunch, settled.launch != nil {
            show(settled)
            return
        }
        let attempt: UnansweredLaunch
        var resent = false
        if let unanswered = host.unansweredLaunch, !editing {
            attempt = unanswered
            resent = true
        } else {
            guard let selected, selectedAgent == agent, images.sendable,
                  let settings = settingsDraft.wrappedValue.settings
            else { return }
            let text = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
            // Open at the Mac: it is opened to be read, and nothing is sent to the agent, also if
            // it is free by the time the Mac opens it.
            let mac = conversation.picked?.mac
            let reads = mac?.opens == true
            let request = LaunchRequest(
                agent: agent, candidate: selected, worktree: worktree, prompt: reads ? "" : text, settings: settings,
                resume: conversation.picked?.id, takeOver: takeOver, read: mac?.read == true,
                resumeTitle: conversation.picked?.title, draft: reads ? text : nil)
            guard HostConnection.fits(request) else {
                error = LaunchRefusal.text(HostConnection.CommandFailed(code: "too_large", message: nil), for: .start)
                return
            }
            guard !images.isEmpty, !reads else {
                launch(request)
                return
            }
            // The images first: their ids are part of the request.
            launching = true
            Task {
                do {
                    var withImages = request
                    // Ids a launch was refused for, also while these upload (a late answer to
                    // the earlier request), are uploaded anew.
                    images.forgetUploads(Array(host.refusedAttachments))
                    withImages.attachments = try await images.upload(to: host).ids
                    if !host.refusedAttachments.isDisjoint(with: withImages.attachments) {
                        images.forgetUploads(Array(host.refusedAttachments))
                        withImages.attachments = try await images.upload(to: host).ids
                    }
                    launching = false
                    launch(withImages)
                } catch {
                    launching = false
                    // The chip says why.
                    if !(error is AttachmentTransfer.Failure) { self.error = error.userText }
                }
            }
            return
        }
        start(attempt, resent: resent)
    }

    /// A new request, as the form has it (its images uploaded): the unanswered one sent
    /// again if it is the same, otherwise given up for this one.
    private func launch(_ request: LaunchRequest) {
        if var unanswered = host.unansweredLaunch, unanswered.request.same(as: request) {
            // Only what stays on this device may have changed.
            unanswered.request.draft = request.draft
            start(unanswered, resent: true)
        } else {
            start(UnansweredLaunch(request: request), resent: false)
        }
    }

    private func start(_ attempt: UnansweredLaunch, resent: Bool) {
        let wasEditing = editing
        editing = false
        if !resent { host.sent(form: attempt.commandID) }
        // Kept until the Mac answers, also if the sheet closes or the app ends meanwhile.
        let previous = host.unansweredLaunch
        host.unansweredLaunch = attempt
        // The next New session for this agent starts from these.
        host.remember(attempt.request.settings, for: attempt.request.agent, path: attempt.request.candidate.path)
        launching = true
        Task { await send(attempt, resent: resent, previous: previous, editing: wasEditing) }
    }

    /// `editing`: the form was a change of `previous`, which it is again if this is never
    /// handed to the channel (so Launch sends the form, not `previous`).
    private func send(
        _ attempt: UnansweredLaunch, resent: Bool, previous: UnansweredLaunch?, editing wasEditing: Bool
    ) async {
        let handed = Flag()
        var sent = false
        // Taken: the sheet closes, and nothing more is sent from it meanwhile.
        defer { if !sent { launching = false } }
        do {
            let id = try await host.launch(
                attempt.request, commandID: attempt.commandID, sentAt: attempt.sentAt, resent: resent,
                images: images, handedOff: { handed.value = true })
            if host.settledLaunch?.commandID == attempt.commandID { host.settledLaunch = nil }
            if host.unansweredLaunch == attempt { host.unansweredLaunch = nil }
            sent = true
            taken = true
            ownTaken = host.isForm(attempt.commandID)
            // Used by the launch: the Mac keeps them, and this device its copies.
            images.removeAll()
            dismiss()
            launched(id)
        } catch let failed as HostConnection.CommandFailed {
            // Refused: the Mac keeps that answer for this command id, so a new try is a new one.
            if host.unansweredLaunch == attempt {
                host.unansweredLaunch = nil
                restore(attempt)
            }
            host.settledLaunch = SettledLaunch(
                commandID: attempt.commandID,
                refusal: LaunchRefusal.text(failed, for: attempt.request.resume == nil ? .start : .resume),
                request: attempt.request,
                attachmentsRefused: failed.code == "bad_attachment" ? true : nil)
            if failed.code == "bad_attachment" {
                host.refusedAttachments.formUnion(attempt.request.attachments)
                images.forgetUploads()
            }
            if attempt.request.takeOver != nil || failed.message?.code == "codex_open_in_app" {
                // What has the conversation at the Mac isn't as it was shown.
                let resumed = attempt.request.resume
                await loadHistory(more: false) { $0.id == resumed }
            }
            if failed.code == "not_found" {
                // No longer a candidate, or no such conversation: show the list as it is now.
                conversation.keep(nil)
                selected = nil
                generation += 1
            }
        } catch {
            // Never given to the channel: a request it replaced is still the one the Mac may
            // have. Once given, it may have gone out.
            if !handed.value, previous != attempt, host.unansweredLaunch == attempt {
                host.unansweredLaunch = previous
                if wasEditing { editing = true }
            }
            // An earlier send's answer may have come meanwhile: it is this one's.
            if let settled = host.settledLaunch, settled.commandID == attempt.commandID {
                show(settled)
            } else {
                self.error = LaunchRefusal.text(error, for: attempt.request.resume == nil ? .start : .resume)
            }
        }
    }

    private struct SettledShown: Equatable {
        var settled: SettledLaunch?
        var openable: Bool
    }

    /// Whether the launch of a late acceptance can be opened: known as a launch or a session.
    private var settledOpenable: Bool {
        guard let id = host.settledLaunch?.launch else { return false }
        return host.launches[id] != nil || host.sessions.values.contains { $0.summary.launchID == id }
    }

    /// The alert shown was acknowledged: what it showed is done with, and anything else to
    /// tell comes next.
    private func acknowledge() {
        guard let shown = shownAlert else { return }
        if let command = shown.refusal {
            if host.settledLaunch?.commandID == command { host.settledLaunch = nil }
        } else if error == shown.text {
            error = nil
        }
        shownAlert = nil
        if let next = alerted { Task { shownAlert = next } }
    }

    /// A late answer to the unanswered launch, as if it came in time.
    private func show(_ settled: SettledLaunch) {
        if let id = settled.launch {
            host.settledLaunch = nil
            if editing {
                // Not to lose what is being written: the launch is listed meanwhile.
                editing = false
                error = String(localized: "The Mac took the earlier request after all; it is listed with the sessions.")
                return
            }
            taken = true
            ownTaken = host.isForm(settled.commandID)
            // Opened to be read: the images written with it, which the Mac wasn't sent, go along
            // (not those of a failed launch being changed here meanwhile).
            if host.conversationRead(id), ownTaken { host.giveDraft("", of: id, images: images) }
            dismiss()
            launched(id)
        } else {
            // The refusal shows (the alert) until acknowledged. What is being written stays
            // as it is.
            if !editing, let request = settled.request { restore(UnansweredLaunch(request: request)) }
            // Its images are no longer taken as uploaded, also by a form being changed.
            if settled.attachmentsRefused == true, let ids = settled.request?.attachments { images.forgetUploads(ids) }
            editing = false
            // A copy that couldn't be made: its reason was shown already.
            if settled.refusal == nil { host.settledLaunch = nil }
        }
    }

    private static func key(_ agent: Agent, _ path: String) -> String { agent.rawValue + "\u{0}" + path }

    private struct ModelsFor: Equatable {
        var agent: Agent
        var online: Bool
    }

    private struct VocabularyFor: Equatable {
        var path: String?
        var online: Bool
    }

    /// The form's own state, as the lock keeps it.
    private var form: LaunchForm {
        LaunchForm(prompt: prompt, images: images, editing: editing, agent: agent, worktrees: worktrees, settings: settings,
                   conversation: keptConversation)
    }

    /// The past conversation picked, with its directory, or one still kept.
    private var keptConversation: ConversationChoice.Kept? {
        guard let picked = conversation.picked, let selected, selectedAgent == agent else { return conversation.kept }
        return .init(agent: agent, candidate: selected, conversation: picked)
    }

    /// The settings for the agent picked.
    private var settingsDraft: Binding<SettingsDraft> {
        let agent = agent
        return Binding {
            var draft = settings[agent.rawValue]
                ?? SettingsDraft(agent: agent, settings: .remembered(for: agent), catalog: host.models[agent] ?? [],
                              modes: host.permissionModes[agent])
            draft.use(defaultsOf: host, path: selectedAgent == agent ? selected?.path : nil)
            // What it last ran with isn't known here.
            draft.continues = conversation.picked != nil
            return draft
        } set: {
            settings[agent.rawValue] = $0
        }
    }

    private func remember() {
        if let selected { worktrees[Self.key(agent, selected.path)] = worktree }
    }

    /// The form as the lock closed it, given back once.
    private func takeDraft() {
        guard let draft = host.launchDraft else { return }
        host.launchDraft = nil
        // Still changing the request it was changing (the form as saved, nothing put back
        // from the request): if the Mac took that one meanwhile, its answer says so without
        // closing the change. The directory and Worktree are picked again from the list, but
        // for a past conversation's, which is picked with it.
        let given = draft.given(over: form)
        prompt = given.prompt
        images = given.images
        editing = given.editing
        agent = given.agent
        worktrees = given.worktrees
        conversation.keep(given.conversation)
        pickKept()
        // The catalogs may have come while the form was closed.
        settings = given.settings.mapValues { draft in
            var draft = draft
            draft.use(host.models[draft.agent] ?? draft.catalog)
            draft.listedModes = host.permissionModes[draft.agent] ?? draft.listedModes
            return draft
        }
    }

    /// Listening ends; what was heard so far stays in the prompt, to look at.
    private func quiet() {
        let heard = voice.draft.trimmingCharacters(in: .whitespacesAndNewlines)
        if voice.active, !heard.isEmpty { prompt = prompt.appending(dictation: heard) }
        voice.cancel()
    }

    /// Puts a request given up back in the form, to change and send anew: the agent and the
    /// prompt (the directory is picked again from the list as it is now), and the past
    /// conversation it goes on with, with its directory.
    private func restore(_ attempt: UnansweredLaunch) {
        let r = attempt.request
        worktrees[Self.key(r.agent, r.candidate.path)] = r.worktree
        // Its directory already picked: the toggle shows the request's choice too.
        if let selected, selected.path == r.candidate.path, agent == r.agent { worktree = r.worktree && selected.git }
        agent = attempt.request.agent
        settings[r.agent.rawValue] = SettingsDraft(agent: r.agent, settings: r.settings, catalog: host.models[r.agent] ?? [],
                                                      modes: host.permissionModes[r.agent])
        if prompt.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { prompt = attempt.request.draft ?? attempt.request.prompt }
        // Its images, as uploaded: sent unchanged, the request is still the same one.
        images.keep(attempt.request.attachments, from: host.host.id)
        conversation.keep(r.kept)
        pickKept()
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

/// Set once, from a callback.
private final class Flag {
    var value = false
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
