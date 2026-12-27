import DenreiKit
import SwiftUI

/// Resume: an ended session's conversation, started again from this device
/// as a launch in its directory (docs/spec/07-ios-app.md#resuming). The launch's screen
/// shows how it starts.
struct ResumeSheet: View {
    @State private var form: ResumeForm
    @Environment(\.dismiss) private var dismiss

    init(host: HostConnection, session: SessionModel) {
        _form = State(initialValue: ResumeForm(host: host, session: session))
    }

    var body: some View {
        let (host, session) = (form.host, form.session)
        let s = session.summary
        NavigationStack {
            Form {
                Section {
                    LabeledContent("Agent", value: s.agent.displayName)
                    LabeledContent("Directory") {
                        VStack(alignment: .trailing, spacing: 2) {
                            let home = SessionModel.home(of: s.cwd)
                            Text(verbatim: session.directory + (home.worktree ? " · " + String(localized: "Worktree") : ""))
                            Text(SessionHeader.short(home.path)).font(.caption).foregroundStyle(.secondary)
                                .lineLimit(1).truncationMode(.head)
                        }
                    }
                    if session.title != session.directory {
                        LabeledContent("Name", value: session.title)
                    }
                } footer: {
                    Text("The conversation goes on from where it ended.")
                }
                if form.keepsItsSettings {
                    Section {
                        LabeledContent("Model and Permissions",
                                       value: SettingsDraft.summary(s.launchSettings, agent: s.agent, catalog: host.models[s.agent] ?? []))
                    } footer: {
                        Text("Claude Code goes on with the settings this session last ran with.")
                    }
                } else {
                    Section {
                        LaunchSettingsFields(draft: $form.draft)
                    }
                    .disabled(form.sending)
                }
                switch form.note {
                case .read(let mac):
                    Section {
                        ReadNote(mac: mac)
                    }
                case .said(let note):
                    Section {
                        Label(note, systemImage: "desktopcomputer")
                            .foregroundStyle(.secondary)
                    }
                case nil: EmptyView()
                }
                if host.state != .online {
                    Section {
                        Text("Launches are sent only while connected to the Mac.").foregroundStyle(.secondary)
                    }
                }
            }
            .navigationTitle("Resume")
            .navigationBarTitleDisplayMode(.inline)
            .interactiveDismissDisabled(form.sending)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }.disabled(form.sending)
                }
                ToolbarItem(placement: .confirmationAction) {
                    if form.sending {
                        ProgressView()
                    } else if !form.ready {
                        // Plain: a disabled prominent glass button looks the same as an enabled one.
                        Button("Resume") {}.disabled(true)
                    } else if form.opened != nil {
                        Button("Open") { form.start(taking: nil) }
                            .buttonStyle(.glassProminent)
                    } else {
                        Button("Resume") { form.start() }
                            .buttonStyle(.glassProminent)
                            .takeOverQuestion($form.asking) { form.start(taking: $0) }
                    }
                }
            }
            .task(id: AtMacAsked(online: host.state == .online, held: session.held)) {
                await host.loadModels(s.agent)
                await form.followAtMac()
            }
            .task(id: host.state == .online) { await host.loadDefaults(s.agent, path: s.cwd) }
            .onChange(of: host.launchDefaults, initial: true) { _, _ in form.use() }
            .onChange(of: host.models[s.agent] ?? [], initial: true) { _, _ in form.use() }
            .alert("Couldn't resume", isPresented: Binding(get: { form.error != nil }, set: { if !$0 { form.error = nil } })) {
                Button("OK") {}
            } message: {
                Text(form.error ?? "")
            }
            .onAppear {
                form.opens = { [host] id in
                    dismiss()
                    // The Mac's screen opens it, in place of this session.
                    host.openLaunch = id
                }
            }
        }
    }

    private struct AtMacAsked: Equatable {
        var online: Bool
        var held: ConversationPlace?
    }
}

/// New Session's choice of conversation: a new one, or one of the directory's past ones to go
/// on with (docs/spec/07-ios-app.md#new-session). Picking one goes back to the form.
struct ConversationPicker: View {
    let choice: ConversationChoice
    /// What opens the session a conversation (its id) has in the list of sessions; nil when it
    /// has none there.
    var open: (_ conversation: String) -> (() -> Void)? = { _ in nil }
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
                        // One in use in a session of the list: that is where it goes on.
                        let shown = c.available ? nil : open(c.id)
                        row(picked: choice.picked?.id == c.id, leads: shown != nil) {
                            if let shown { shown() } else { choice.pick(c) }
                        } label: {
                            PastConversationLabel(conversation: c)
                        }
                        // In use, or open at the Mac in what denrei can't close: it can't go on
                        // here until it ends there.
                        .disabled(!c.available && shown == nil)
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

    /// `leads`: it opens a session, rather than being picked.
    private func row(picked: Bool, leads: Bool = false, pick: @escaping () -> Void, @ViewBuilder label: () -> some View)
        -> some View
    {
        Button {
            pick()
            dismiss()
        } label: {
            HStack(spacing: 10) {
                label()
                Spacer(minLength: 0)
                if leads {
                    Image(systemName: "chevron.right").font(.footnote).foregroundStyle(.tertiary)
                        .accessibilityHidden(true)
                }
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
