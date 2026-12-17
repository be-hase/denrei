import DenreiKit
import SwiftUI
import UIKit

/// Which alerts the Macs send this device, and quiet hours
/// (docs/spec/08-notifications.md#quiet-hours-and-preferences). Stored on each Mac, which
/// gets them over its next channel.
struct NotificationSettingsView: View {
    @Environment(AppModel.self) private var model
    @State private var prefs = Settings.shared.notificationPrefs

    var body: some View {
        Form {
            permission
            Section {
                Toggle("Approvals", isOn: $prefs.approval)
                Toggle("Questions", isOn: $prefs.question)
                Picker("Finished turns", selection: $prefs.turn) {
                    Text("Off").tag(NotificationPrefs.Turn.off)
                    Text("Started from a device").tag(NotificationPrefs.Turn.device)
                    Text("All").tag(NotificationPrefs.Turn.all)
                }
                .roomyChoices()
                Toggle("Connected and disconnected", isOn: $prefs.connection)
                Toggle("Problems", isOn: $prefs.problem)
            } header: {
                Text("Notify about")
            } footer: {
                Text("Your Macs send no notifications while this app is open with them.")
            }
            Section {
                Toggle("Quiet hours", isOn: quietOn)
                if let quiet = prefs.quiet {
                    DatePicker("From", selection: minutes(\.start, quiet), displayedComponents: .hourAndMinute)
                    DatePicker("To", selection: minutes(\.end, quiet), displayedComponents: .hourAndMinute)
                }
            } footer: {
                Text("During quiet hours, notifications arrive without sound.")
            }
            Section {
                Picker("Live Activities", selection: $prefs.liveActivity) {
                    Text("Off").tag("off")
                    Text("Minimal").tag("minimal")
                    Text("Standard").tag("standard")
                }
                Toggle("Started by the Mac", isOn: $prefs.liveActivityStart)
                    .disabled(prefs.liveActivity == "off")
            } header: {
                Text("Lock Screen")
            } footer: {
                Text("A Live Activity shows a session's state on the Lock Screen and in the Dynamic Island: the agent, the session's name and how long it has been in its state; Standard adds the directory and the tool running. Started by the Mac: a session that needs you shows one by itself, outside quiet hours.")
            }
        }
        .navigationTitle("Notifications")
        .task { await model.notifier.refresh() }
        .onChange(of: prefs) { _, prefs in
            Settings.shared.notificationPrefs = prefs
            model.preferencesChanged()
        }
    }

    @ViewBuilder private var permission: some View {
        switch model.notifier.authorization {
        case .notDetermined:
            Section {
                Button("Allow Notifications") { Task { await model.notifier.requestPermission() } }
            } footer: {
                Text("Answer approvals and replies from notifications.")
            }
        case .denied:
            Section {
                Button("Open Settings") {
                    if let url = URL(string: UIApplication.openNotificationSettingsURLString) {
                        UIApplication.shared.open(url)
                    }
                }
            } footer: {
                Text("Notifications are off for denrei in Settings.")
            }
        default:
            EmptyView()
        }
    }

    private var quietOn: Binding<Bool> {
        Binding(
            get: { prefs.quiet != nil },
            set: { prefs.quiet = $0 ? .init(start: 22 * 60, end: 7 * 60, utcOffset: 0) : nil })
    }

    /// A time of day for a quiet-hours bound, kept as minutes after midnight.
    private func minutes(_ key: WritableKeyPath<NotificationPrefs.Quiet, Int>, _ quiet: NotificationPrefs.Quiet) -> Binding<Date> {
        Binding(
            get: {
                Calendar.current.date(bySettingHour: quiet[keyPath: key] / 60, minute: quiet[keyPath: key] % 60, second: 0, of: .now)
                    ?? .now
            },
            set: { date in
                let c = Calendar.current.dateComponents([.hour, .minute], from: date)
                prefs.quiet?[keyPath: key] = (c.hour ?? 0) * 60 + (c.minute ?? 0)
            })
    }
}
