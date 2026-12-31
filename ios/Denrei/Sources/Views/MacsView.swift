import DenreiKit
import SwiftUI

/// The paired Macs, each on a card (docs/spec/07-ios-app.md#macs).
struct MacsView: View {
    let pair: () -> Void
    @Environment(AppModel.self) private var model
    @Environment(AppLock.self) private var lock
    @State private var path: [String] = []
    /// A Mac the user asked to stop telling of an unpairing, until they confirm.
    @State private var stopping: PendingUnpairing?

    var body: some View {
        NavigationStack(path: $path) {
            List {
                NoticeSection()
                if model.hosts.isEmpty { NoMacs(pair: pair) }
                // Forgotten here, the Mac not told yet: it gets this device's unpairing once
                // it can be reached, unless the user stops trying.
                ForEach(model.unpairing) { pending in
                    Section {
                        Label("Removing from \(pending.name)… The Mac will be told when it is reachable.",
                              systemImage: "hourglass")
                            .foregroundStyle(.secondary)
                        Button("Stop Trying", role: .destructive) { stopping = pending }
                    }
                }
                ForEach(model.hosts) { host in
                    Section {
                        NavigationLink(value: host.id) { MacCard(host: host) }
                    }
                }
            }
            .listSectionSpacing(.compact)
            .navigationTitle("Macs")
            .navigationDestination(for: String.self) { id in
                if let host = model.host(id) { MacView(host: host) }
            }
            .toolbar {
                Button("Pair a Mac", systemImage: "plus", action: pair)
            }
            .confirmationDialog(
                stopping.map { String(localized: "Stop trying to tell \($0.name)?") } ?? "",
                isPresented: Binding(get: { stopping != nil }, set: { if !$0 { stopping = nil } }),
                titleVisibility: .visible, presenting: stopping
            ) { pending in
                Button("Stop Trying", role: .destructive) { model.stopUnpairing(pending.id) }
            } message: { pending in
                Text("\(pending.name) keeps this device until you revoke it there, in Paired Devices… in the Denrei menu.")
            }
            .onChange(of: lock.locked) { _, locked in if locked { stopping = nil } }
            // Forgotten, here or at the Mac.
            .onChange(of: model.hosts.map(\.id)) { _, ids in path.removeAll { !ids.contains($0) } }
        }
    }
}

private struct MacCard: View {
    let host: HostConnection
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        let large = typeSize.isAccessibilitySize
        VStack(alignment: .leading, spacing: 12) {
            // At the largest text sizes, the name gets the whole width.
            let layout = large ? AnyLayout(VStackLayout(alignment: .leading)) : AnyLayout(HStackLayout(spacing: 12))
            layout {
                HostIcon(host: host)
                    .font(.title3)
                    .frame(width: 44, height: 44)
                    .background((host.state == .online ? Color.green : .secondary).opacity(0.14), in: .rect(cornerRadius: 10))
                VStack(alignment: .leading, spacing: 2) {
                    Text(host.hostName).font(.headline)
                    Text(ConnectionText.title(host)).font(.footnote).foregroundStyle(.secondary)
                }
            }
            if host.state == .online {
                let tiles = large ? AnyLayout(VStackLayout(alignment: .leading, spacing: 8)) : AnyLayout(HStackLayout(spacing: 8))
                tiles {
                    tile(.needsYou, .attentionMark)
                    tile(.running, .accentColor)
                    tile(.idle, .secondary)
                }
            } else if let detail = ConnectionText.detail(host) {
                Text(detail).font(.footnote).foregroundStyle(.secondary)
            }
        }
        .padding(.vertical, 6)
        .accessibilityElement(children: .combine)
    }

    private func tile(_ section: SessionSection, _ color: Color) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 5) {
                Circle().fill(color).frame(width: 7, height: 7).accessibilityHidden(true)
                Text(section.title).font(.caption).foregroundStyle(.secondary).lineLimit(1).minimumScaleFactor(0.8)
            }
            Text(verbatim: "\(host.sessions(in: section).count)").font(.title3.weight(.semibold).monospacedDigit())
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .background(Color(.tertiarySystemGroupedBackground), in: .rect(cornerRadius: 10))
    }
}

/// One Mac: its connection, where its agents worked last, its notifications, and leaving it.
struct MacView: View {
    let host: HostConnection
    @Environment(AppModel.self) private var model
    @Environment(AppLock.self) private var lock
    @State private var recent: [RecentDirectory] = []
    @State private var endingSeveral = false
    @State private var forgetting = false
    @State private var renaming = false
    /// The name being written for the Mac, kept when the lock closes Rename.
    @State private var name: String?

    var body: some View {
        List {
            if host.state != .online {
                Section { ConnectionCard(host: host, showsRoute: true) }
            } else if let route = host.route {
                Section { RouteView(route: route, mac: host.hostName).padding(.vertical, 6) }
            }
            Section {
                Button {
                    // The list of a single Mac is of that one anyway.
                    model.onlyHost = model.hosts.count > 1 ? host.id : nil
                    model.tab = .sessions
                } label: {
                    LabeledContent {
                        Text(verbatim: "\(host.sessions.values.count { $0.section != .ended })")
                    } label: {
                        Text("Sessions").foregroundStyle(Color.primary)
                    }
                }
            }
            if host.state == .online, !recent.isEmpty {
                Section("Recent Directories") {
                    ForEach(recent) { one in
                        Button { model.startSession(on: host, in: one) } label: {
                            HStack {
                                Label {
                                    Text(one.directory.name).foregroundStyle(Color.primary)
                                } icon: {
                                    Image(systemName: "folder")
                                }
                                Spacer()
                                ElapsedText(since: Date(milliseconds: one.directory.lastUsed))
                                    .font(.footnote).foregroundStyle(Color.secondary)
                            }
                        }
                    }
                }
            }
            if model.notifications.available { MacNotificationsSection(host: host) }
            if model.hub(for: host, ignoringSwitch: true) != nil {
                Section { HubLinkToggle(host: host) }
            }
            Section {
                if let version = host.version { LabeledContent("Denrei Version", value: version) }
                Button("Rename") { renaming = true }.foregroundStyle(Color.primary)
                if !host.ends.isEmpty {
                    Button("End Sessions…") { endingSeveral = true }.foregroundStyle(Color.primary)
                }
                Button("Forget", role: .destructive) { forgetting = true }
                    .confirmationDialog("Forget \(host.hostName)?", isPresented: $forgetting, titleVisibility: .visible) {
                        Button("Forget", role: .destructive) { model.remove(host) }
                    } message: {
                        Text("This device stops connecting to \(host.hostName), and \(host.hostName) is told to remove it. To use it again, pair again.")
                    }
            }
        }
        .navigationTitle(host.hostName)
        .navigationSubtitle(ConnectionSubtitle.text([host]))
        .sheet(isPresented: $endingSeveral) { EndSessionsView(host: host) }
        .alert("Rename", isPresented: $renaming) {
            TextField(host.host.name, text: Binding(get: { name ?? host.hostName }, set: { name = $0 }))
            Button("Cancel", role: .cancel) { name = nil }
            Button("Rename") {
                if let name { host.rename(name) }
                name = nil
            }
        } message: {
            Text("The name changes in this app only. Leave it empty to go back to the Mac's own name.")
        }
        .task(id: host.state == .online) {
            // What was listed stays while they are asked for again.
            guard host.state == .online, let now = try? await RecentDirectory.of(host) else { return }
            recent = now
        }
        .onChange(of: lock.locked) { _, locked in
            guard locked else { return }
            endingSeveral = false
            forgetting = false
            renaming = false
        }
    }
}
