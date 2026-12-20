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

    var body: some View {
        NavigationStack(path: $path) {
            List {
                if model.hosts.isEmpty {
                    ContentUnavailableView {
                        Label("No Macs yet", systemImage: "laptopcomputer")
                    } description: {
                        Text("Choose Pair a Device in the denrei menu on your Mac, then scan its QR code.")
                    } actions: {
                        Button("Pair a Mac") { pairing = true }
                            .buttonStyle(.borderedProminent)
                    }
                }
                if let notice = model.removalNotice {
                    Section {
                        Label(notice, systemImage: "exclamationmark.triangle.fill")
                            .foregroundStyle(Color.badText)
                        Button("OK") { model.removalNotice = nil }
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
                    .swipeActions {
                        Button("Forget", role: .destructive) { model.remove(host) }
                    }
                    .contextMenu {
                        ConnectionButton(host: host)
                    }
                    // Refused in cleartext, which proves nothing: never acted on by itself, but
                    // the user may forget the Mac here.
                    if host.refused {
                        Button("Forget \(host.hostName)", role: .destructive) { model.remove(host) }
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
                Text("\(pending.name) keeps this device until you revoke it there, in Devices… in the denrei menu.")
            }
            .onChange(of: lock.locked) { _, locked in
                // Nothing stays above the lock screen.
                if locked {
                    pairing = false
                    settings = false
                } else if model.pendingLink != nil, !pairingVisible {
                    pairing = true
                } else if let id = model.openHost, !pairingVisible {
                    // A notification opened while locked.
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
                // A notification was opened: its Mac's sessions.
                guard let id, !pairingVisible, !lock.locked else { return }
                model.openHost = nil
                settings = false
                path = NavigationPath([id])
            }
            .alert("Get notified on this device?", isPresented: askingForNotifications) {
                Button("Allow Notifications") { Task { await model.notifier.requestPermission() } }
                Button("Not Now", role: .cancel) { model.notifier.declined() }
            } message: {
                Text("denrei tells you when Claude or Codex needs your approval, asks a question, or finishes a turn you started, and lets you answer from the notification. What a notification says is encrypted from your Mac to this device.")
            }
            .onAppear {
                if !openedSingle, model.hosts.count == 1, let only = model.hosts.first {
                    openedSingle = true
                    path.append(only.id)
                }
            }
        }
    }

    /// Asks after the first pairing, once the pairing sheet has closed.
    private var askingForNotifications: Binding<Bool> {
        Binding(
            get: { model.notifier.askForPermission && !pairingVisible && !lock.locked },
            set: { if !$0, model.notifier.askForPermission { model.notifier.declined() } })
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

/// A host's connection state: how far connecting has got, why it failed, or the path in use.
struct StateLabel: View {
    let host: HostConnection

    var body: some View {
        Text(Self.text(host))
    }

    static func text(_ host: HostConnection) -> String {
        // Which side to update, also while it tries again.
        if let side = host.outdated, host.state != .online, host.state != .offline { return host.update(side) }
        switch host.state {
        case .offline: return String(localized: "Not connected")
        case .connecting:
            if let note = host.note { return String(localized: "Connecting… \(note)") }
            return String(localized: "Connecting…")
        case .online:
            switch host.path {
            case .internet?: return String(localized: "Online · internet")
            case .local?: return String(localized: "Online · local network")
            case nil: return String(localized: "Online")
            }
        case .failed(let why): return String(localized: "Not connected: \(why)")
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
