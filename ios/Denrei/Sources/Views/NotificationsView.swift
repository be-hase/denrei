import DenreiKit
import SwiftUI

/// In the settings: what every Mac tells this device (docs/spec/07-ios-app.md#notifications).
struct NotificationsSection: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openURL) private var openURL

    private var denied: Bool { model.notifications.permission == .denied }

    var body: some View {
        Section {
            ForEach(NotifyGroup.allCases, id: \.self) { NotifyToggle(group: $0) }
                .disabled(denied)
            if denied {
                Text("Notifications from Denrei are off in this device's settings.")
                Button("Open Settings") {
                    if let url = URL(string: UIApplication.openNotificationSettingsURLString) { openURL(url) }
                }
            }
        } header: {
            Text("Notifications")
        } footer: {
            Text(notes.joined(separator: "\n"))
        }
    }

    /// What they are, and what stands in the way of all.
    private var notes: [String] {
        var notes = [String(localized: "Work waits for you at an approval, a question, an error, or an instruction that wasn't delivered.")]
        if model.notifications.tokenFailed, model.notifications.permission == .allowed, !model.notifications.on.isEmpty {
            notes.append(String(localized: "Apple's push service couldn't be reached, so notifications aren't set up yet. The app tries again the next time you open it."))
        }
        let later = model.hosts.filter { model.notifications.waits(for: $0) && !$0.caughtUp }.map(\.hostName)
        if !later.isEmpty {
            notes.append(String(localized: "On \(later.formatted(.list(type: .and))), the change takes effect the next time this device connects."))
        }
        return notes
    }
}

/// On a Mac's page: what is in the way of its notifications, or goes with them.
struct MacNotificationsSection: View {
    let host: HostConnection
    @Environment(AppModel.self) private var model

    var body: some View {
        if let note {
            Section("Notifications") { Text(note).font(.subheadline).foregroundStyle(.secondary) }
        }
    }

    private var note: String? {
        if host.host.notifies == false { return String(localized: "To get notifications, update Denrei on this Mac.") }
        guard host.host.localOnly else { return nil }
        let hubs = HubLink.notifying(for: host.host, among: model.hosts.map(\.host)).prefix(NotifyAddress.maxHubs)
            .compactMap { hub in model.hosts.first { $0.host.id == KeyID(publicKey: hub.key) }?.hostName }
        switch hubs.count {
        case 0: return String(localized: "This Mac uses the local network only. Its notifications need a hub on the same network.")
        case 1: return String(localized: "Notifications come through \(hubs[0]), and don't arrive while it is asleep.")
        default: return String(localized: "Notifications come through whichever of \(hubs.formatted(.list(type: .or))) is awake.")
        }
    }
}

private struct NotifyToggle: View {
    let group: NotifyGroup
    @Environment(AppModel.self) private var model

    var body: some View {
        // Shows what is stored: one the user doesn't allow the system stays off.
        Toggle(isOn: Binding(
            get: { model.notifications.on.contains(group) },
            set: { on in Task { await model.notifications.set(group, on: on) } })
        ) {
            switch group {
            case .answer: Text("When work waits for you")
            case .done: Text("When work is finished")
            }
        }
    }
}

/// On a session's screen: while the user sees it, it has no notifications.
struct SeenSession: ViewModifier {
    let host: String
    let session: String
    @Environment(AppModel.self) private var model
    @Environment(AppLock.self) private var lock
    @Environment(\.scenePhase) private var scenePhase

    private var inSight: Bool { scenePhase == .active && !lock.locked }

    func body(content: Content) -> some View {
        content
            // Also when what covered it is closed.
            .onAppear { seen(inSight) }
            .onChange(of: inSight) { _, now in seen(now) }
            .onDisappear { seen(false) }
    }

    private func seen(_ now: Bool) {
        if now {
            model.notifications.opened(host: host, session: session)
        } else {
            model.notifications.closed(host: host, session: session)
        }
    }
}
