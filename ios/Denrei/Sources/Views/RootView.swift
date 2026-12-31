import DenreiKit
import SwiftUI

/// The app's three tabs, and the sheets any of them opens: pairing and New Session.
struct RootView: View {
    @Environment(AppModel.self) private var model
    @Environment(AppLock.self) private var lock
    @State private var pairing = false
    /// The pairing sheet is on screen, or still closing.
    @State private var pairingVisible = false

    /// The launches whose change was asked for on their page: New Session opens with them.
    private var changeAsked: HostConnection? { model.hosts.first(where: \.launching.changeRequest) }

    init() {
        // SwiftUI has no way to color a tab's badge: yellow, as what waits for the user is elsewhere.
        let look = UITabBarAppearance()
        for layout in [look.stackedLayoutAppearance, look.inlineLayoutAppearance, look.compactInlineLayoutAppearance] {
            layout.normal.badgeBackgroundColor = UIColor(Color.attentionBadge)
            layout.selected.badgeBackgroundColor = UIColor(Color.attentionBadge)
        }
        UITabBar.appearance().standardAppearance = look
    }

    var body: some View {
        @Bindable var model = model
        TabView(selection: $model.tab) {
            Tab("Sessions", systemImage: "bubble.left.and.text.bubble.right", value: .sessions) {
                SessionsView { pairing = true }
            }
            .badge(model.hosts.reduce(0) { $0 + $1.needsAttention })
            Tab("Macs", systemImage: "laptopcomputer", value: .macs) {
                MacsView { pairing = true }
            }
            Tab("Settings", systemImage: "gearshape", value: .settings) {
                SettingsView()
            }
        }
        .sheet(isPresented: $pairing, onDismiss: pairingDismissed) {
            PairView(initialLink: model.pendingLink)
                .onAppear { pairingVisible = true }
        }
        .sheet(item: $model.newSession) { form in
            NewSessionSheet(first: form)
        }
        .onChange(of: changeAsked?.id) { _, _ in
            guard let host = changeAsked else { return }
            host.launching.changeSeen()
            model.startSession(on: host)
        }
        .onChange(of: lock.locked) { _, locked in
            // Nothing stays above the lock screen.
            if locked {
                pairing = false
                model.newSession = nil
            } else if model.pendingLink != nil, !pairingVisible {
                pairing = true
            }
        }
        .onChange(of: model.pendingLink) { _, link in
            // A pairing sheet that is up takes the link itself; one that is closing
            // passes it on when it has closed (`pairingDismissed`).
            if link != nil, !lock.locked, !pairingVisible { pairing = true }
        }
    }

    /// The pairing sheet has closed. A link that arrived meanwhile (and wasn't taken) opens
    /// it again; a link waiting for an unlock stays.
    private func pairingDismissed() {
        pairingVisible = false
        if model.pendingLink != nil, !lock.locked { pairing = true }
    }
}

/// New Session, of the Mac picked in it.
private struct NewSessionSheet: View {
    @State private var form: NewSessionForm
    @Environment(AppModel.self) private var model

    init(first: NewSessionForm) { _form = State(initialValue: first) }

    var body: some View {
        NewSessionView(form: form) { host in form = form.move(to: host) } launched: { id in
            form.host.openLaunch = id
            model.tab = .sessions
        }
        // Another form, with what it asks its own Mac.
        .id(form.id)
        // Its Mac was forgotten, here or there.
        .onChange(of: model.hosts.map(\.id)) { _, ids in
            if !ids.contains(form.host.id) { model.newSession = nil }
        }
    }
}

/// What the user is told until they dismiss it, above a tab's list.
struct NoticeSection: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        if let notice = model.notice {
            Section {
                Label(notice, systemImage: "exclamationmark.triangle.fill")
                    .foregroundStyle(Color.badText)
                Button("OK") { model.notice = nil }
            }
        }
    }
}

/// In place of a list while no Mac is paired.
struct NoMacs: View {
    let pair: () -> Void

    var body: some View {
        ContentUnavailableView {
            Label("No Macs yet", systemImage: "laptopcomputer")
        } description: {
            Text("Choose Pair a New Device in the Denrei menu on your Mac, then scan its QR code.")
        } actions: {
            Button("Pair a Mac", action: pair)
                .buttonStyle(.borderedProminent)
        }
    }
}
