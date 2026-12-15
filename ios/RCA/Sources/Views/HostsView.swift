import RCAKit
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

    var body: some View {
        NavigationStack(path: $path) {
            List {
                if model.hosts.isEmpty {
                    ContentUnavailableView {
                        Label("No Macs yet", systemImage: "laptopcomputer")
                    } description: {
                        Text("Run rca pair on your Mac, then scan its QR code.")
                    } actions: {
                        Button("Pair a Mac") { pairing = true }
                            .buttonStyle(.borderedProminent)
                    }
                }
                ForEach(model.hosts) { host in
                    NavigationLink(value: host.id) {
                        HostRow(host: host)
                    }
                    .swipeActions {
                        Button("Forget", role: .destructive) { model.remove(host) }
                    }
                }
            }
            .navigationTitle("rca")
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
            .onChange(of: lock.locked) { _, locked in
                // Nothing stays above the lock screen.
                if locked {
                    pairing = false
                    settings = false
                } else if model.pendingLink != nil, !pairingVisible {
                    pairing = true
                }
            }
            .onChange(of: model.pendingLink) { _, link in
                // A pairing sheet that is up takes the link itself; one that is closing
                // passes it on when it has closed (`pairingDismissed`).
                if link != nil, !lock.locked, !pairingVisible { pairing = true }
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

    var body: some View {
        HStack {
            Image(systemName: "laptopcomputer")
                .foregroundStyle(host.state == .online ? .green : .secondary)
            VStack(alignment: .leading) {
                Text(host.hostName).font(.headline)
                StateLabel(host: host).font(.caption).foregroundStyle(.secondary)
            }
            Spacer()
            if host.needsAttention > 0 {
                Text("\(host.needsAttention)")
                    .font(.caption.bold())
                    .padding(.horizontal, 7)
                    .padding(.vertical, 2)
                    .background(.orange, in: Capsule())
                    .foregroundStyle(.white)
            }
        }
    }
}

/// A host's connection state: how far connecting has got, why it failed, or the path in use.
struct StateLabel: View {
    let host: HostConnection

    var body: some View {
        switch host.state {
        case .offline: Text("Offline")
        case .connecting:
            if let note = host.note {
                Text("Connecting… \(note)").lineLimit(3)
            } else {
                Text("Connecting…")
            }
        case .online:
            switch host.path {
            case .internet?: Text("Online · internet")
            case .local?: Text("Online · local network")
            case nil: Text("Online")
            }
        case .failed(let why): Text("Not connected: \(why)").lineLimit(3)
        }
    }
}
