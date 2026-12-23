import DenreiKit
import SwiftUI

/// Resume: an ended session's conversation, started again from this device
/// as a launch in its directory (docs/spec/07-ios-app.md#resuming). The launch's screen
/// shows how it starts.
struct ResumeSheet: View {
    let host: HostConnection
    let session: SessionModel
    @State private var draft: SettingsDraft
    @State private var sending = false
    @State private var error: String?
    /// The command id of the request last sent, kept while it has no answer.
    @State private var attempts = ResumeAttempts()
    /// What has its conversation at the Mac, as the directory's past conversations say.
    @State private var hold = ResumeHold()
    /// It works there: what becomes of that is asked.
    @State private var asking: AtMac?
    @Environment(\.dismiss) private var dismiss

    init(host: HostConnection, session: SessionModel) {
        self.host = host
        self.session = session
        let agent = session.summary.agent
        // As it last ran when launched from a device; otherwise as the last launch had them.
        let launched = session.summary.launchSettings
        let settings = launched.isDefault ? LaunchSettings.remembered(for: agent) : launched
        _draft = State(initialValue: SettingsDraft(agent: agent, settings: settings, catalog: host.models[agent] ?? [],
                                                   modes: host.permissionModes[agent]))
    }

    var body: some View {
        let s = session.summary
        NavigationStack {
            Form {
                Section {
                    LabeledContent("Agent", value: s.agent.displayName)
                    LabeledContent("Directory") {
                        VStack(alignment: .trailing, spacing: 2) {
                            Text(URL(fileURLWithPath: s.cwd).lastPathComponent)
                            Text(SessionHeader.short(s.cwd)).font(.caption).foregroundStyle(.secondary)
                                .lineLimit(1).truncationMode(.head)
                        }
                    }
                    if session.title != URL(fileURLWithPath: s.cwd).lastPathComponent {
                        LabeledContent("Name", value: session.title)
                    }
                } footer: {
                    Text("The conversation goes on from where it ended.")
                }
                if keepsItsSettings {
                    Section {
                        LabeledContent("Model and Permissions",
                                       value: SettingsDraft.summary(s.launchSettings, agent: s.agent, catalog: host.models[s.agent] ?? []))
                    } footer: {
                        Text("Claude Code goes on with the settings this session last ran with.")
                    }
                } else {
                    Section {
                        LaunchSettingsFields(draft: $draft)
                    }
                    .disabled(sending)
                }
                if let copied {
                    Section {
                        Label {
                            VStack(alignment: .leading, spacing: 4) {
                                if let app = copied.app {
                                    Text("This conversation is open in the \(app) app. Here you can continue in a copy. To resume the original here, quit the app on the Mac.")
                                } else {
                                    Text("This conversation is open in another Codex. Here you can continue in a copy. To resume the original here, close it on the Mac.")
                                }
                                if copied.working { Text("The copy won't include the turn that is running.") }
                            }
                        } icon: {
                            Image(systemName: "desktopcomputer")
                        }
                        .foregroundStyle(.secondary)
                    }
                } else if openAtMac {
                    Section {
                        Label(mac?.hold != nil
                              ? "This conversation is open at the Mac. Resuming it here closes it in the terminal there. Anything typed there but not sent is lost."
                              : mac?.place == .claudeApp
                              ? "The Claude app at the Mac works in this conversation. Resume it here once that is done."
                              : "This conversation is open at the Mac. Close it there to resume it here.",
                              systemImage: "desktopcomputer")
                            .foregroundStyle(.secondary)
                    }
                } else if session.maybeOpenAtMac, !hold.known {
                    Section {
                        Label("If this session is still open at the Mac, close it there first.", systemImage: "desktopcomputer")
                            .foregroundStyle(.secondary)
                    }
                }
                if host.state != .online {
                    Section {
                        Text("Launches are sent only while connected to the Mac.").foregroundStyle(.secondary)
                    }
                }
            }
            .navigationTitle("Resume")
            .navigationBarTitleDisplayMode(.inline)
            .interactiveDismissDisabled(sending)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }.disabled(sending)
                }
                ToolbarItem(placement: .confirmationAction) {
                    if sending {
                        ProgressView()
                    } else if (!keepsItsSettings && draft.settings == nil) || host.state != .online
                                || (openAtMac && mac?.hold == nil && copied == nil) {
                        // Plain: a disabled prominent glass button looks the same as an enabled one.
                        Button("Resume") {}.disabled(true)
                    } else if copied != nil {
                        Button("Continue in a Copy") { start(taking: nil) }
                            .buttonStyle(.glassProminent)
                    } else {
                        Button("Resume") { start() }
                            .buttonStyle(.glassProminent)
                            .takeOverQuestion($asking) { start(taking: $0) }
                    }
                }
            }
            .task(id: AtMacAsked(online: host.state == .online, held: session.held)) {
                await host.loadModels(s.agent)
                await followAtMac()
            }
            .onChange(of: host.models[s.agent] ?? [], initial: true) { _, catalog in
                draft.use(catalog)
                draft.listedModes = host.permissionModes[s.agent] ?? draft.listedModes
            }
            .alert("Couldn't resume", isPresented: Binding(get: { error != nil }, set: { if !$0 { error = nil } })) {
                Button("OK") {}
            } message: {
                Text(error ?? "")
            }
        }
    }

    /// A Claude Code session launched from a device by a Mac that ran it as a background
    /// session (one that doesn't say where its conversations are): those go on as they last
    /// ran, so no settings are offered. The Mac's denrei takes the settings given.
    private var keepsItsSettings: Bool {
        session.summary.agent == .claude && session.summary.surface == .launched && session.held == nil
    }

    private struct AtMacAsked: Equatable {
        var online: Bool
        var held: ConversationPlace?
    }

    /// Open at the Mac, as the session's summary says while the Mac lists it, or as the
    /// directory's past conversations did.
    private var openAtMac: Bool {
        hold.atMac || (session.held == .mac && session.maybeOpenAtMac)
    }

    private var mac: AtMac? { hold.atMac ? hold.mac : session.atMac }

    /// Another Codex has it, and it goes on here in a copy.
    private var copied: AtMac? { mac.flatMap { $0.copy ? $0 : nil } }

    /// What `hold` looks for, and how.
    private var asked: (id: String, page: (String?) async throws -> PastConversations)? {
        let s = session.summary
        guard host.state == .online, host.resumeAgents.contains(s.agent),
              let id = session.conversationID else { return nil }
        return (id, { try await host.history(agent: s.agent, path: s.cwd, cursor: $0) })
    }

    /// Looks whether its conversation is open at the Mac, and again while it is: the Claude app
    /// may be done answering, or the terminal closed.
    private func followAtMac() async {
        guard let asked else { return }
        await hold.follow(asked.id, while: { openAtMac }, ask: asked.page)
    }

    private func checkAtMac() async {
        guard let asked else { return }
        await hold.look(for: asked.id, ask: asked.page)
    }

    private func start() {
        guard openAtMac, let mac, let hold = mac.hold else { return start(taking: nil) }
        if mac.state == .idle { start(taking: TakeOver(hold: hold)) } else { asking = mac }
    }

    private func start(taking takeOver: TakeOver?) {
        guard !sending, let settings = keepsItsSettings ? session.summary.launchSettings : draft.settings, let request = session.resumeRequest(settings: settings, takeOver: takeOver, copy: copied != nil) else { return }
        let commandID = attempts.commandID(for: request)
        if !keepsItsSettings { LaunchSettings.remember(settings, for: request.agent) }
        sending = true
        Task {
            defer { sending = false }
            do {
                let id = try await host.launch(request, commandID: commandID)
                dismiss()
                // The Mac's screen opens it, in place of this session.
                host.openLaunch = id
            } catch {
                attempts.failed(error)
                // What has it at the Mac may have changed.
                await checkAtMac()
                self.error = LaunchRefusal.text(error, for: .resume)
            }
        }
    }
}

/// New Session's choice of conversation: a new one, or one of the directory's past ones to go
/// on with (docs/spec/07-ios-app.md#new-session). Picking one goes back to the form.
struct ConversationPicker: View {
    let choice: ConversationChoice
    /// Asks for the first page again, or for the next one with one to show.
    let load: (_ more: Bool, _ shows: @escaping (PastConversation) -> Bool) -> Void
    @State private var query = ""
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        let searching = !query.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        let days = ConversationDay.days(choice.list.conversations, matching: query)
        List {
            if !searching {
                Section {
                    row(picked: choice.picked == nil) {
                        choice.pick(nil)
                    } label: {
                        Label("New Conversation", systemImage: "plus.bubble")
                    }
                } footer: {
                    Text("A past conversation goes on from where it ended, in its own directory.")
                }
            }
            ForEach(days) { day in
                Section {
                    ForEach(day.conversations) { c in
                        row(picked: choice.picked?.id == c.id) {
                            choice.pick(c)
                        } label: {
                            PastConversationLabel(conversation: c)
                        }
                        // In use, or open at the Mac in what denrei can't close: it can't go on
                        // here until it ends there.
                        .disabled(!c.available)
                    }
                } header: {
                    switch day.id {
                    case .today: Text("Today")
                    case .yesterday: Text("Yesterday")
                    case .earlier: Text("Earlier")
                    }
                }
            }
            end(empty: days.isEmpty, searching: searching)
        }
        .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .always), prompt: "Search conversations")
        .autocorrectionDisabled()
        .textInputAutocapitalization(.never)
        .navigationTitle("Conversation")
        .navigationBarTitleDisplayMode(.inline)
    }

    private func load(more: Bool) {
        let query = query
        load(more) { $0.matches(query) }
    }

    private func row(picked: Bool, pick: @escaping () -> Void, @ViewBuilder label: () -> some View) -> some View {
        Button {
            pick()
            dismiss()
        } label: {
            HStack(spacing: 10) {
                label()
                Spacer(minLength: 0)
                if picked {
                    Image(systemName: "checkmark")
                        .font(.body.weight(.semibold))
                        .foregroundStyle(.tint)
                        .accessibilityHidden(true)
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(picked ? .isSelected : [])
    }

    /// After the conversations: loading, what went wrong, the next page, or that there is
    /// nothing to show.
    @ViewBuilder
    private func end(empty: Bool, searching: Bool) -> some View {
        if choice.loading {
            HStack {
                Spacer()
                ProgressView()
                Spacer()
            }
        } else if let error = choice.error {
            VStack(alignment: .leading, spacing: 6) {
                Text(error).foregroundStyle(.secondary)
                Button("Try Again") { load(more: choice.list.cursor != nil) }
            }
        } else if choice.list.cursor != nil {
            Section {
                Button("Load More") { load(more: true) }
            } footer: {
                // The titles are searched here, not on the Mac.
                if searching { Text("Only the conversations loaded so far are searched.") }
            }
        } else if empty {
            Text(searching ? "No conversation matches." : "No past conversations in this directory.")
                .foregroundStyle(.secondary)
        }
    }
}

/// A past conversation in `ConversationPicker`: its title, when it was last used, and whether
/// it is in use.
struct PastConversationLabel: View {
    let conversation: PastConversation
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        let large = typeSize.isAccessibilitySize
        // At the largest text sizes, each gets the whole width.
        let line = large ? AnyLayout(VStackLayout(alignment: .leading, spacing: 2)) : AnyLayout(HStackLayout(spacing: 6))
        VStack(alignment: .leading, spacing: 3) {
            Text(conversation.name)
                .lineLimit(large ? 4 : 2)
                .foregroundStyle(conversation.title == nil ? .secondary : .primary)
            line {
                if let updated = conversation.updated {
                    ElapsedText(since: updated, ago: true)
                }
                if !large, conversation.updated != nil, conversation.atMac || conversation.running {
                    Text(verbatim: "·").accessibilityHidden(true)
                }
                if conversation.atMac {
                    Text(AtMac.label(conversation.mac))
                } else if conversation.running {
                    Text("In use")
                }
            }
            .font(.caption).foregroundStyle(.secondary)
        }
        .accessibilityElement(children: .combine)
    }
}

extension PastConversation {
    /// Its title, or that it has none.
    var name: String { title ?? String(localized: "Untitled conversation") }
}
