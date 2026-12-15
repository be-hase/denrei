import RCAKit
import SwiftUI

/// The sessions of one Mac, by section.
struct SessionsView: View {
    let host: HostConnection
    @State private var renaming: SessionModel?
    @State private var newLabel = ""
    @State private var showClosed = false
    @State private var error: String?
    /// What the Mac said about a command that went through (a stop with nothing to stop).
    @State private var info: String?
    @State private var opened: SessionModel?

    var body: some View {
        List {
            if host.state != .online {
                Section {
                    StateLabel(host: host).foregroundStyle(.secondary)
                }
            }
            OutboxSection(host: host)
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
            if host.state == .online, host.sessions.isEmpty {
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
        .onChange(of: host.sessions.count) { _, _ in
            #if DEBUG
            // For trying the app in the simulator: open the first session.
            if opened == nil, ProcessInfo.processInfo.environment["RCA_OPEN_SESSION"] != nil {
                opened = host.sessions.values.first
            }
            #endif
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

    @ViewBuilder
    private func actions(for s: SessionModel) -> some View {
        if s.summary.rc, s.summary.turn == .running || s.summary.turn == .awaitingApproval {
            Button("Stop") { run(.turnStop(session: s.id)) }.tint(.red)
        }
        if s.summary.rc {
            Button("Disconnect") { run(.sessionRcOff(session: s.id)) }.tint(.orange)
        }
        Button("Rename") {
            newLabel = s.title
            renaming = s
        }
    }

    private func run(_ op: Command.Op) {
        Task {
            do {
                // A stop with nothing to stop, or one already under way, says so.
                let result = try await host.send(op)
                if let message = result.message { info = message }
            } catch {
                self.error = String(describing: error)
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
                Section("From notifications") {
                    ForEach(entries) { entry in
                        let stale = entry.stale(nowMS: context.date.unixMilliseconds)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(entry.summary)
                            Text(entry.pushed != nil ? "Sent, not confirmed yet" : stale ? "Not sent" : "Waiting to be sent")
                                .font(.caption).foregroundStyle(.secondary)
                        }
                        .swipeActions {
                            Button("Discard", role: .destructive) { model.notifier.discard(entry) }
                            if stale, entry.renewable(nowMS: context.date.unixMilliseconds) {
                                Button("Send Again") { Task { await model.notifier.sendAgain(entry, via: host) } }
                            }
                        }
                    }
                }
            }
        }
    }
}
