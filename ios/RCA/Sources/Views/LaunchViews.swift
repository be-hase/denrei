import RCAKit
import SwiftUI

extension Agent {
    var displayName: String {
        switch self {
        case .claude: String(localized: "Claude Code")
        case .codex: String(localized: "Codex")
        default: rawValue
        }
    }
}

/// Starts an agent on the Mac in one of its recent directories (docs/spec/07-ios-app.md#new-session).
struct NewSessionView: View {
    let host: HostConnection
    /// With the id of the launch once the Mac took it.
    let launched: (String) -> Void
    @Environment(\.dismiss) private var dismiss
    @State private var agent: Agent = .claude
    @State private var query = ""
    @State private var candidates: [LaunchCandidate] = []
    @State private var cursor: String?
    @State private var loading = false
    @State private var loadError: String?
    @State private var selected: LaunchCandidate?
    @State private var worktree = false
    @State private var prompt = ""
    @State private var launching = false
    @State private var error: String?
    /// What the list shows: a page that comes back for an older agent or query is dropped.
    @State private var listed = ListKey(agent: .claude, query: "")

    private struct ListKey: Equatable {
        var agent: Agent
        var query: String
    }

    var body: some View {
        NavigationStack {
            Form {
                Section {
                    Picker("Agent", selection: $agent) {
                        Text(Agent.claude.displayName).tag(Agent.claude)
                        Text(Agent.codex.displayName).tag(Agent.codex)
                    }
                    .pickerStyle(.segmented)
                }
                Section {
                    ForEach(candidates) { c in
                        Button {
                            selected = c
                        } label: {
                            CandidateRow(candidate: c, selected: selected?.path == c.path)
                        }
                        .buttonStyle(.plain)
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
                            Button("Try Again") { Task { await load(more: false) } }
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
                    Text("Directories \(agent.displayName) was used in, newest first.")
                }
                if let selected, selected.git {
                    Section {
                        Toggle("Worktree", isOn: $worktree)
                    } footer: {
                        Text("Work in a new Git worktree instead of the directory itself.")
                    }
                }
                Section("First prompt") {
                    TextField("What should it do?", text: $prompt, axis: .vertical)
                        .lineLimit(3...10)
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
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel") { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    if launching {
                        ProgressView()
                    } else {
                        Button("Launch") { Task { await launch() } }
                            .disabled(selected == nil || host.state != .online)
                    }
                }
            }
            .task(id: ListKey(agent: agent, query: query)) {
                // Typing: wait for a pause before asking the Mac.
                if !query.isEmpty { try? await Task.sleep(for: .milliseconds(300)) }
                guard !Task.isCancelled else { return }
                await load(more: false)
            }
            .onChange(of: host.state) { _, state in
                // Reconnected after a failed load: try again.
                if state == .online, loadError != nil { Task { await load(more: false) } }
            }
            .onChange(of: agent) { _, _ in
                // A directory of one agent can't be launched with another.
                selected = nil
            }
            .onChange(of: selected) { _, c in
                if c?.git != true { worktree = false }
            }
            .alert("Couldn't launch", isPresented: Binding(get: { error != nil }, set: { if !$0 { error = nil } })) {
                Button("OK") {}
            } message: {
                Text(error ?? "")
            }
        }
    }

    private func load(more: Bool) async {
        let key = ListKey(agent: agent, query: query)
        if !more {
            listed = key
            candidates = []
            cursor = nil
        }
        guard host.state == .online else {
            loadError = String(localized: "Not connected to the Mac.")
            return
        }
        loading = true
        loadError = nil
        defer { if listed == key { loading = false } }
        do {
            let page = try await host.candidates(agent: key.agent, query: key.query, cursor: more ? cursor : nil)
            guard listed == key else { return }
            // A page may repeat one the list has, if the Mac's list changed in between.
            let known = Set(candidates.map(\.path))
            candidates += page.candidates.filter { !known.contains($0.path) }
            cursor = page.cursor
        } catch {
            guard listed == key else { return }
            loadError = LaunchRefusal.text(error)
        }
    }

    private func launch() async {
        guard let selected, !launching else { return }
        launching = true
        defer { launching = false }
        let text = prompt.trimmingCharacters(in: .whitespacesAndNewlines)
        do {
            let id = try await host.launch(agent: agent, in: selected, worktree: worktree, prompt: text)
            dismiss()
            launched(id)
        } catch {
            self.error = LaunchRefusal.text(error)
            if let failed = error as? HostConnection.CommandFailed, failed.code == "not_found" {
                // No longer a candidate: show the list as it is now.
                self.selected = nil
                await load(more: false)
            }
        }
    }
}

private struct CandidateRow: View {
    let candidate: LaunchCandidate
    let selected: Bool

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: selected ? "checkmark.circle.fill" : "folder")
                .foregroundStyle(selected ? AnyShapeStyle(.tint) : AnyShapeStyle(.secondary))
                .frame(width: 22)
            VStack(alignment: .leading, spacing: 2) {
                HStack {
                    Text(candidate.name).font(.body.weight(.medium)).lineLimit(1)
                    if candidate.git {
                        Text("Git")
                            .font(.caption2.weight(.semibold))
                            .padding(.horizontal, 5).padding(.vertical, 1)
                            .background(.tint.opacity(0.15), in: Capsule())
                    }
                    Spacer()
                    if candidate.lastUsed > 0 {
                        Text(Date(timeIntervalSince1970: Double(candidate.lastUsed) / 1000), style: .relative)
                            .font(.caption2).foregroundStyle(.secondary)
                    }
                }
                Text(candidate.path).font(.caption).foregroundStyle(.secondary)
                    .lineLimit(1).truncationMode(.head)
            }
        }
        .contentShape(Rectangle())
    }
}

/// A launch from this device: "Starting…" until it is bound, then its session; or how it ended.
struct LaunchView: View {
    let host: HostConnection
    let launchID: String
    @State private var ending = false
    @State private var error: String?

    var body: some View {
        let launch = host.launches[launchID]
        Group {
            if let sid = launch?.session, let session = host.sessions[sid] {
                SessionView(host: host, session: session)
            } else if let launch {
                status(launch)
            } else {
                ContentUnavailableView("Unknown launch", systemImage: "questionmark.circle")
            }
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
                    if let reason = launch.reason { Text(reason) }
                    if let advice = LaunchRefusal.advice(agent: launch.agent, reason: launch.reason) {
                        Text(advice).font(.footnote)
                    }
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
                    Button("End", role: .destructive) { Task { await end() } }
                        .buttonStyle(.bordered)
                        .disabled(ending || host.state != .online)
                }
            }
            .padding()
            .navigationTitle(place)
            .navigationBarTitleDisplayMode(.inline)
        }
    }

    private func end() async {
        ending = true
        defer { ending = false }
        do {
            try await host.end(launch: launchID)
        } catch {
            self.error = LaunchRefusal.text(error)
        }
    }
}

/// The command that continues a launched session at the Mac.
struct OpenOnMacSheet: View {
    let agent: Agent
    let hint: String
    @Environment(\.dismiss) private var dismiss
    @State private var copied = false

    var body: some View {
        NavigationStack {
            VStack(alignment: .leading, spacing: 16) {
                Text(agent == .codex
                     ? "Codex can't run this session in two places. End it here first, then run this in a terminal on the Mac:"
                     : "Run this in a terminal on the Mac to continue this session there:")
                Text(hint)
                    .font(.system(.body, design: .monospaced))
                    .textSelection(.enabled)
                    .padding(12)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(.secondary.opacity(0.12), in: RoundedRectangle(cornerRadius: 10))
                Button(copied ? "Copied" : "Copy", systemImage: copied ? "checkmark" : "doc.on.doc") {
                    UIPasteboard.general.string = hint
                    copied = true
                }
                .buttonStyle(.borderedProminent)
                Spacer()
            }
            .padding()
            .navigationTitle("Open on Mac")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
        }
        .presentationDetents([.medium])
    }
}

/// The launched sessions still running, and launches still starting: to end several at once.
struct LaunchedListView: View {
    let host: HostConnection
    @Environment(\.dismiss) private var dismiss
    @State private var selection = Set<String>()
    @State private var confirming = false
    @State private var ending = false
    @State private var errors: [String] = []

    /// What can be ended: by launch id, or by session for one whose launch this device
    /// doesn't know.
    struct Item: Identifiable, Hashable {
        enum Target: Hashable {
            case launch(String)
            case session(String)
        }
        var target: Target
        var title: String
        var detail: String
        var id: Target { target }
    }

    static func items(_ host: HostConnection) -> [Item] {
        var items: [Item] = []
        var covered = Set<String>()
        for launch in host.launches.values where launch.active {
            let place = URL(fileURLWithPath: launch.path).lastPathComponent
            if let sid = launch.session {
                covered.insert(sid)
                // A bound launch whose session closed has nothing left to end.
                if let s = host.sessions[sid], s.summary.status == .closed { continue }
            }
            let title = launch.session.flatMap { host.sessions[$0]?.title } ?? place
            let detail = launch.state == .starting
                ? String(localized: "\(launch.agent.displayName) · starting")
                : launch.agent.displayName
            items.append(Item(target: .launch(launch.id), title: title, detail: detail))
        }
        for s in host.sessions.values
        where s.summary.surface == .launched && s.summary.status != .closed && !covered.contains(s.id) {
            if let id = s.summary.launchID, let launch = host.launches[id], !launch.active { continue }
            items.append(Item(target: .session(s.id), title: s.title, detail: s.summary.agent.displayName))
        }
        return items.sorted { $0.title.localizedStandardCompare($1.title) == .orderedAscending }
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
                    .tag(Self.key(item.target))
                }
                if items.isEmpty {
                    Text("No launched session is running.").foregroundStyle(.secondary)
                }
                if !errors.isEmpty {
                    Section("Couldn't end") {
                        ForEach(errors, id: \.self) { Text($0).foregroundStyle(.secondary) }
                    }
                }
            }
            .environment(\.editMode, .constant(.active))
            .navigationTitle("Launched")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Done") { dismiss() }
                }
                ToolbarItem(placement: .bottomBar) {
                    if ending {
                        ProgressView()
                    } else {
                        Button("End Selected (\(selection.count))", role: .destructive) { confirming = true }
                            .disabled(selection.isEmpty || host.state != .online)
                    }
                }
            }
            .confirmationDialog("End \(selection.count) sessions?", isPresented: $confirming, titleVisibility: .visible) {
                Button("End", role: .destructive) {
                    let chosen = items.filter { selection.contains(Self.key($0.target)) }
                    Task { await end(chosen) }
                }
            } message: {
                Text("Each stops its current turn and its agent on the Mac.")
            }
        }
    }

    static func key(_ target: Item.Target) -> String {
        switch target {
        case .launch(let id): "l:" + id
        case .session(let id): "s:" + id
        }
    }

    private func end(_ chosen: [Item]) async {
        ending = true
        defer { ending = false }
        errors = []
        for item in chosen {
            do {
                switch item.target {
                case .launch(let id): try await host.end(launch: id)
                case .session(let id): try await host.end(session: id)
                }
                selection.remove(Self.key(item.target))
            } catch {
                errors.append("\(item.title): \(LaunchRefusal.text(error))")
            }
        }
    }
}
