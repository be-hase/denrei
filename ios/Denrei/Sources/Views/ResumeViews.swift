import DenreiKit
import SwiftUI

/// Resume: a closed or disconnected session's conversation, started again from this device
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
                    Text("The conversation goes on from where it ended, in a new session started from the app.")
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
                    } else if (!keepsItsSettings && draft.settings == nil) || host.state != .online {
                        // Plain: a disabled prominent glass button looks the same as an enabled one.
                        Button("Resume") {}.disabled(true)
                    } else {
                        Button("Resume") { start() }.buttonStyle(.glassProminent)
                    }
                }
            }
            .task(id: host.state == .online) { await host.loadModels(s.agent) }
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

    /// A Claude Code session launched from a device: Claude Code keeps it among its
    /// background sessions, which go on as they last ran, so no settings are offered.
    private var keepsItsSettings: Bool {
        session.summary.agent == .claude && session.summary.surface == .launched
    }

    private func start() {
        guard !sending, let settings = keepsItsSettings ? session.summary.launchSettings : draft.settings, let request = session.resumeRequest(settings: settings) else { return }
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
                self.error = LaunchRefusal.text(error, for: .resume)
            }
        }
    }
}

/// A past conversation of the directory picked, in New session's Resume a Conversation.
struct PastConversationRow: View {
    let conversation: PastConversation
    let selected: Bool

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: selected ? "checkmark.circle.fill" : "bubble.left.and.text.bubble.right")
                .foregroundStyle(selected ? AnyShapeStyle(.tint) : AnyShapeStyle(.secondary))
                .frame(minWidth: 22)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 2) {
                Text(conversation.title ?? String(localized: "Untitled conversation"))
                    .lineLimit(2)
                    .foregroundStyle(conversation.running ? .secondary : .primary)
                HStack(spacing: 6) {
                    if let updated = conversation.updated {
                        ElapsedText(since: updated)
                    }
                    if conversation.denrei {
                        Text(verbatim: "denrei")
                            .font(.caption2.weight(.semibold))
                            .padding(.horizontal, 5).padding(.vertical, 1)
                            .background(.tint.opacity(0.15), in: Capsule())
                    }
                    if conversation.running {
                        Text("Open on the Mac")
                    }
                }
                .font(.caption).foregroundStyle(.secondary)
            }
            Spacer(minLength: 0)
        }
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
    }
}
