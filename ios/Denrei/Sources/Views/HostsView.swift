import DenreiKit
import SwiftUI

/// The paired Macs. With one Mac, its sessions open directly.
struct HostsView: View {
    @Environment(AppModel.self) private var model
    @Environment(AppLock.self) private var lock
    @State private var pairing = false
    @State private var settings = false
    @State private var path = NavigationPath()
    @State private var openedSingle = false
    /// The pairing sheet is on screen, or still closing.
    @State private var pairingVisible = false
    /// A Mac the user asked to stop telling of an unpairing, until they confirm.
    @State private var stopping: PendingUnpairing?
    /// A Mac the user asked to forget, until they confirm.
    @State private var forgetting: HostConnection?

    var body: some View {
        NavigationStack(path: $path) {
            List {
                if model.hosts.isEmpty {
                    ContentUnavailableView {
                        Label("No Macs yet", systemImage: "laptopcomputer")
                    } description: {
                        Text("Choose Pair a New Device in the denrei menu on your Mac, then scan its QR code.")
                    } actions: {
                        Button("Pair a Mac") { pairing = true }
                            .buttonStyle(.borderedProminent)
                    }
                }
                if let notice = model.notice {
                    Section {
                        Label(notice, systemImage: "exclamationmark.triangle.fill")
                            .foregroundStyle(Color.badText)
                        Button("OK") { model.notice = nil }
                    }
                }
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
                    NavigationLink(value: host.id) {
                        HostRow(host: host)
                    }
                    // Never on a full swipe: forgetting asks first.
                    .swipeActions(allowsFullSwipe: false) {
                        Button("Forget", role: .destructive) { forgetting = host }
                    }
                    .swipeActions(edge: .leading) {
                        ConnectionButton(host: host).tint(model.connects(host) ? .gray : .accentColor)
                    }
                    .contextMenu {
                        ConnectionButton(host: host)
                        HubLinkToggle(host: host)
                    }
                    // Refused in cleartext, which proves nothing: never acted on by itself, but
                    // the user may forget the Mac here.
                    if host.refused {
                        Button("Forget \(host.hostName)", role: .destructive) { forgetting = host }
                    }
                }
                FailedSharesSection(host: nil)
            }
            .navigationTitle("denrei")
            .navigationDestination(for: String.self) { id in
                if let host = model.host(id) {
                    SessionsView(host: host)
                }
            }
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button("Settings", systemImage: "gearshape") { settings = true }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button("Pair a Mac", systemImage: "plus") { pairing = true }
                }
            }
            .sheet(isPresented: $pairing, onDismiss: pairingDismissed) {
                PairView(initialLink: model.pendingLink)
                    .onAppear { pairingVisible = true }
            }
            .sheet(isPresented: $settings) {
                SettingsView()
            }
            .confirmationDialog(
                stopping.map { String(localized: "Stop trying to tell \($0.name)?") } ?? "",
                isPresented: Binding(get: { stopping != nil }, set: { if !$0 { stopping = nil } }),
                titleVisibility: .visible, presenting: stopping
            ) { pending in
                Button("Stop Trying", role: .destructive) { model.stopUnpairing(pending.id) }
            } message: { pending in
                Text("\(pending.name) keeps this device until you revoke it there, in Paired Devices… in the denrei menu.")
            }
            .confirmationDialog(
                forgetting.map { String(localized: "Forget \($0.hostName)?") } ?? "",
                isPresented: Binding(get: { forgetting != nil }, set: { if !$0 { forgetting = nil } }),
                titleVisibility: .visible, presenting: forgetting
            ) { host in
                Button("Forget", role: .destructive) { model.remove(host) }
            } message: { host in
                Text("This device stops connecting to \(host.hostName), and \(host.hostName) is told to remove it. To use it again, pair again.")
            }
            .onChange(of: lock.locked) { _, locked in
                // Nothing stays above the lock screen.
                if locked {
                    pairing = false
                    settings = false
                    forgetting = nil
                } else if model.pendingLink != nil, !pairingVisible {
                    pairing = true
                } else if let id = model.openHost, !pairingVisible {
                    // A widget link opened while locked.
                    model.openHost = nil
                    path = NavigationPath([id])
                }
            }
            .onChange(of: model.pendingLink) { _, link in
                // A pairing sheet that is up takes the link itself; one that is closing
                // passes it on when it has closed (`pairingDismissed`).
                if link != nil, !lock.locked, !pairingVisible { pairing = true }
            }
            .onChange(of: path) { _, path in
                // Back at the host list: no Mac's screens are open.
                if path.isEmpty { model.shownHost = nil }
            }
            .onChange(of: model.openHost, initial: true) { _, id in
                // A Mac to show (one just paired, or the widget's session): its sessions.
                guard let id, !pairingVisible, !lock.locked else { return }
                model.openHost = nil
                settings = false
                path = NavigationPath([id])
            }
            .onAppear {
                if !openedSingle, model.hosts.count == 1, let only = model.hosts.first {
                    openedSingle = true
                    path.append(only.id)
                }
            }
        }
    }

    /// The pairing sheet has closed. A link that arrived meanwhile (and wasn't taken) opens
    /// it again; a link waiting for an unlock stays.
    private func pairingDismissed() {
        pairingVisible = false
        if model.pendingLink != nil, !lock.locked {
            pairing = true
            return
        }
        if let id = model.openHost {
            model.openHost = nil
            path = NavigationPath([id])
        }
    }
}

private struct HostRow: View {
    let host: HostConnection
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        // At the largest text sizes, the name gets the whole width.
        let layout = typeSize.isAccessibilitySize ? AnyLayout(VStackLayout(alignment: .leading)) : AnyLayout(HStackLayout())
        layout {
            HostIcon(host: host)
            VStack(alignment: .leading) {
                Text(host.hostName).font(.headline)
                StateLabel(host: host).font(.caption).foregroundStyle(.secondary)
            }
            if !typeSize.isAccessibilitySize { Spacer() }
            RowConnectionButton(host: host)
            if host.needsAttention > 0 {
                Text("\(host.needsAttention)")
                    .font(.caption.bold())
                    .padding(.horizontal, 7)
                    .padding(.vertical, 2)
                    .background(Color(red: 0.75, green: 0.35, blue: 0), in: Capsule())
                    .foregroundStyle(.white)
                    .accessibilityLabel("\(host.needsAttention) sessions need you")
            }
        }
    }
}

/// A host's connection state in its row: the state, and on a line of its own what goes with
/// it (how far connecting has got, why it failed), cut to one line: the Mac's screen has it
/// whole.
struct StateLabel: View {
    let host: HostConnection
    @Environment(AppModel.self) private var model

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            Text(ConnectionText.title(host))
            if let detail = ConnectionText.detail(host, closed: model.closed.contains(host.id)) {
                // One line, but for which side to update: that is the user's to do, cut short
                // it wouldn't say it.
                let update = host.outdated.map { host.update($0) }
                Text(detail).lineLimit(detail == update ? 2 : 1)
            }
        }
    }
}

/// Instructions shared from other apps that won't be sent (of one Mac, or all), each with
/// why, until the user discards it.
struct FailedSharesSection: View {
    let host: String?
    @Environment(AppModel.self) private var model

    var body: some View {
        let failed = model.failedShares.filter { host == nil || $0.host == host }
        if !failed.isEmpty {
            Section("Shared, not sent") {
                ForEach(failed) { share in
                    VStack(alignment: .leading, spacing: 2) {
                        Text(share.text.isEmpty ? String(localized: "Images only") : share.text).lineLimit(2)
                        Text(share.failure ?? "").font(.caption).foregroundStyle(.secondary)
                    }
                    .swipeActions {
                        Button("Discard", role: .destructive) { model.discardShare(share.id) }
                    }
                }
            }
        }
    }
}
