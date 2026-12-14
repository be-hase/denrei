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
            .sheet(isPresented: $pairing) {
                PairView(initialLink: model.pendingLink)
            }
            .sheet(isPresented: $settings) {
                SettingsView()
            }
            .onChange(of: lock.locked) { _, locked in
                // Nothing stays above the lock screen.
                if locked {
                    pairing = false
                    settings = false
                } else if model.pendingLink != nil {
                    pairing = true
                }
            }
            .onChange(of: model.pendingLink) { _, link in
                if link != nil, !lock.locked { pairing = true }
            }
            .onChange(of: pairing) { _, shown in
                guard !shown else { return }
                // A link that arrived while the sheet was closing (or waits for an unlock)
                // stays; PairView takes a link only when its attempt starts.
                if model.pendingLink != nil, !lock.locked {
                    // Once the dismissal has finished: a sheet presented during it is dropped.
                    Task {
                        try? await Task.sleep(for: .milliseconds(500))
                        if model.pendingLink != nil, !lock.locked { pairing = true }
                    }
                    return
                }
                if let id = model.openHost {
                    model.openHost = nil
                    path = NavigationPath([id])
                }
            }
            .onAppear {
                if !openedSingle, model.hosts.count == 1, let only = model.hosts.first {
                    openedSingle = true
                    path.append(only.id)
                }
            }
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
                StateLabel(state: host.state).font(.caption).foregroundStyle(.secondary)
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

struct StateLabel: View {
    let state: HostConnection.State

    var body: some View {
        switch state {
        case .offline: Text("Offline")
        case .connecting: Text("Connecting…")
        case .online: Text("Online")
        case .failed(let why): Text("Not connected: \(why)").lineLimit(3)
        }
    }
}
