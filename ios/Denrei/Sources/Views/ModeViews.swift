import DenreiKit
import SwiftUI

/// One permission mode to pick: its symbol, its name and what it does, and a checkmark on the
/// current one.
struct ModeRow: View {
    let agent: Agent
    /// nil: Default, as the agent is set up on the Mac.
    let mode: String?
    let selected: Bool
    let action: () -> Void
    @ScaledMetric(relativeTo: .body) private var symbolWidth: CGFloat = 28

    var body: some View {
        Button(action: action) {
            HStack(spacing: 12) {
                Image(systemName: PermissionModes.symbol(mode, agent: agent))
                    .font(.body)
                    .foregroundStyle(.secondary)
                    .frame(width: symbolWidth)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 2) {
                    Text(mode.map { PermissionModes.name($0, agent: agent) }
                         ?? String(localized: "Default", comment: "Launch settings"))
                        .foregroundStyle(.primary)
                    if let about = PermissionModes.about(mode, agent: agent) {
                        Text(about).font(.footnote).foregroundStyle(.secondary)
                    }
                }
                Spacer(minLength: 8)
                if selected { Image(systemName: "checkmark").foregroundStyle(.tint).accessibilityHidden(true) }
            }
            .padding(.vertical, 2)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(selected ? .isSelected : [])
    }
}

/// The modes to pick from in a settings form (New session, Resume): picking one goes back.
struct ModeList: View {
    let agent: Agent
    let modes: [String]
    /// Default is among them: the Mac doesn't say which one it is.
    let defaultListed: Bool
    @Binding var selection: String?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        List {
            if defaultListed { row(nil) }
            ForEach(modes, id: \.self) { row($0) }
        }
        .navigationTitle("Permission Mode")
        .navigationBarTitleDisplayMode(.inline)
    }

    private func row(_ mode: String?) -> some View {
        ModeRow(agent: agent, mode: mode, selected: selection == mode) {
            selection = mode
            dismiss()
        }
    }
}

/// The composer's mode button: the current mode's symbol, quiet, in the accent color only
/// for a mode that changes how the agent works (anything but Default and asking). Tapping it
/// opens `ModeSheet`.
struct ModeButton: View {
    let agent: Agent
    let mode: String?
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: PermissionModes.symbol(mode ?? "manual", agent: agent))
                .font(.body)
                .foregroundStyle(mode == nil || mode == "manual" ? AnyShapeStyle(.secondary) : AnyShapeStyle(.tint))
                .frame(width: 32, height: 32)
                .iconButtonSize()
        }
        .buttonStyle(.plain)
        .accessibilityLabel("Permission Mode")
        .accessibilityValue(mode.map { PermissionModes.name($0, agent: agent) }
                            ?? String(localized: "Default", comment: "Launch settings"))
        .accessibilityHint("Opens the list of modes")
    }
}

/// "Choose Mode": a launched session's permission modes, the current one checked. Picking
/// another applies it at once, with the session's model and effort, as Model and Effort would;
/// while settings can't change, the rows are off and the reason shows.
struct ModeSheet: View {
    let host: HostConnection
    let session: SessionModel
    /// Applies a mode; throws what the Mac said.
    let apply: (String?) async throws -> Void
    @State private var applying: String??
    @State private var error: String?
    @Environment(\.dismiss) private var dismiss

    private var agent: Agent { session.summary.agent }
    /// The one chosen, or the one it runs in with none.
    private var current: String? { session.summary.launchSettings.mode ?? session.summary.launchRuns.mode }

    var body: some View {
        let blocked = session.settingsBlocked(in: host)
        let modes = PermissionModes.offered(agent, listed: host.permissionModes[agent])
        let shown = current.map { modes.contains($0) ? modes : modes + [$0] } ?? modes
        NavigationStack {
            List {
                Section {
                    // Only where the Mac doesn't say which one it is.
                    if current == nil || host.defaults(agent)?.mode == nil && !host.awaitsDefaults(agent),
                       PermissionModes.defaultOffered(agent, current: current, running: true) { row(nil) }
                    ForEach(shown, id: \.self) { row($0) }
                } footer: {
                    VStack(alignment: .leading, spacing: 4) {
                        if let error { Text(error).foregroundStyle(Color.badText) }
                        if let blocked { Text(blocked) }
                        if agent == .codex {
                            Text("Codex takes the new mode from its next turn.")
                        } else if session.openAtMac {
                            Text("The new mode applies once the conversation goes on here.")
                        } else if session.takesSettingsAnytime {
                            Text("Claude Code takes the new mode at once; the conversation goes on.")
                        } else {
                            Text("Claude Code restarts to change its mode; the conversation goes on.")
                        }
                    }
                }
                .disabled(blocked != nil || applying != nil)
            }
            .navigationTitle("Choose Mode")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    if applying != nil { ProgressView() } else { Button(role: .close) { dismiss() } }
                }
            }
        }
        // All of Claude Code's modes in view at once; Codex's few in half the screen.
        .presentationDetents(shown.count > 3 ? [.fraction(0.8), .large] : [.medium, .large])
        .task(id: host.state == .online) {
            if host.state == .online, host.models[agent] == nil { await host.loadModels(agent) }
        }
        .task(id: host.state == .online) {
            if host.awaitsDefaults(agent) { await host.loadDefaults(agent) }
        }
    }

    private func row(_ mode: String?) -> some View {
        ModeRow(agent: agent, mode: mode, selected: current == mode) {
            guard mode != current else { return dismiss() }
            applying = .some(mode)
            error = nil
            Task {
                defer { applying = nil }
                do {
                    try await apply(mode)
                    dismiss()
                } catch {
                    self.error = LaunchRefusal.text(error, for: .settings)
                }
            }
        }
    }
}
