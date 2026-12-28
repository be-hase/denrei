import DenreiKit
import SwiftUI

/// Settings > Notifications: what each Mac tells this device (docs/spec/07-ios-app.md#notifications).
struct NotificationsView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openURL) private var openURL

    var body: some View {
        Form {
            if model.notifications.permission == .denied {
                Section {
                    Text("Notifications from Denrei are off in this device's settings.")
                    Button("Open Settings") {
                        if let url = URL(string: UIApplication.openNotificationSettingsURLString) { openURL(url) }
                    }
                }
            }
            if model.notifications.tokenFailed, model.notifications.permission == .allowed,
               model.hosts.contains(where: { !$0.host.notifyOn.isEmpty }) {
                Section {
                    Text("Apple's push service couldn't be reached, so notifications aren't set up yet. The app tries again the next time you open it.")
                }
            }
            ForEach(model.hosts) { host in
                Section {
                    ForEach(NotifyGroup.allCases, id: \.self) { NotifyToggle(group: $0, host: host) }
                        .disabled(model.notifications.permission == .denied || host.host.notifies == false)
                } header: {
                    Text(host.hostName)
                } footer: {
                    // Only what stands in the way, or what the user should know.
                    let notes = notes(host)
                    if !notes.isEmpty { Text(notes.joined(separator: "\n")) }
                }
            }
            Section {} footer: {
                Text("Work waits for you at an approval, a question, an error, or an instruction that wasn't delivered.")
            }
        }
        .navigationTitle("Notifications")
        .navigationBarTitleDisplayMode(.inline)
    }

    private func notes(_ host: HostConnection) -> [String] {
        if host.host.notifies == false {
            return [String(localized: "To get notifications, update Denrei on this Mac.")]
        }
        var notes: [String] = []
        if host.host.localOnly {
            let hubs = HubLink.notifying(for: host.host, among: model.hosts.map(\.host)).prefix(NotifyAddress.maxHubs)
                .compactMap { hub in model.hosts.first { $0.host.id == KeyID(publicKey: hub.key) }?.hostName }
            switch hubs.count {
            case 0: notes.append(String(localized: "This Mac uses the local network only. Its notifications need a hub on the same network."))
            case 1: notes.append(String(localized: "Notifications come through \(hubs[0]), and don't arrive while it is asleep."))
            default:
                notes.append(String(localized: "Notifications come through whichever of \(hubs.formatted(.list(type: .or))) is awake."))
            }
        }
        if model.notifications.waits(for: host), !host.caughtUp {
            notes.append(String(localized: "The change takes effect the next time this device connects to the Mac."))
        }
        return notes
    }
}

private struct NotifyToggle: View {
    let group: NotifyGroup
    let host: HostConnection
    @Environment(AppModel.self) private var model

    var body: some View {
        // Shows what is stored: one the user doesn't allow the system stays off.
        Toggle(isOn: Binding(
            get: { host.host.notifyOn.contains(group) },
            set: { on in Task { await model.notifications.set(group, on: on, for: host) } })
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
