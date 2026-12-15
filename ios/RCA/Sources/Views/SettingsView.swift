import SwiftUI
import RCAKit

struct SettingsView: View {
    @Environment(\.dismiss) private var dismiss
    @Environment(AppModel.self) private var model
    @State private var appLock = Settings.shared.appLock
    @State private var lockAfter = Settings.shared.appLockAfterMinutes
    @State private var faceIDForApprovals = Settings.shared.faceIDForApprovals
    @State private var needsPasscode = false
    @State private var authenticating = false

    var body: some View {
        NavigationStack {
            Form {
                Section("Security") {
                    Toggle("Lock the app", isOn: guarded($appLock, \.appLock, weakens: { $0 && !$1 }, needsPasscode: { $0 }))
                    if appLock {
                        Picker("Lock after", selection: guarded($lockAfter, \.appLockAfterMinutes, weakens: { $1 > $0 })) {
                            Text("Immediately").tag(0)
                            Text("1 minute").tag(1)
                            Text("5 minutes").tag(5)
                            Text("15 minutes").tag(15)
                        }
                    }
                    Toggle("Face ID for approvals",
                           isOn: guarded($faceIDForApprovals, \.faceIDForApprovals, weakens: { $0 && !$1 },
                                         needsPasscode: { $0 }))
                }
                Section {
                    NavigationLink("Notifications") { NotificationSettingsView() }
                }
                Section {
                    LabeledContent("Push", value: model.push.summary)
                } footer: {
                    Text("Lets your Mac reach this device when it isn't on the same network.")
                }
                Section {
                    NavigationLink("Debug log") { DebugLogView() }
                }
                Section {
                    LabeledContent("Version",
                                   value: Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "")
                }
            }
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("Done") { dismiss() }
                }
            }
            .alert("Set a passcode first", isPresented: $needsPasscode) {
                Button("OK") {}
            } message: {
                Text("The app lock and Face ID for approvals need a passcode on this device.")
            }
        }
    }

    /// The controls show what is saved. A change that weakens a protection is saved only
    /// after the owner authenticates; one at a time.
    private func guarded<T: Equatable>(
        _ state: Binding<T>, _ key: ReferenceWritableKeyPath<Settings, T>, weakens: @escaping (T, T) -> Bool,
        needsPasscode check: @escaping (T) -> Bool = { _ in false }
    ) -> Binding<T> {
        Binding(
            get: { state.wrappedValue },
            set: { new in
                let saved = Settings.shared[keyPath: key]
                guard new != saved, !authenticating else { return }
                if check(new), !AppLock.available {
                    needsPasscode = true
                    return
                }
                guard weakens(saved, new) else {
                    Settings.shared[keyPath: key] = new
                    state.wrappedValue = new
                    return
                }
                authenticating = true
                Task {
                    if await AppLock.authenticate(reason: String(localized: "Change a protection")) {
                        Settings.shared[keyPath: key] = new
                        state.wrappedValue = new
                    }
                    authenticating = false
                }
            }
        )
    }
}

private struct DebugLogView: View {
    /// The notification extensions' lines (why an alert kept the generic text, for example).
    @State private var extensions: [String] = []

    var body: some View {
        List {
            Section {
                ForEach(Array(Log.shared.lines.reversed().enumerated()), id: \.offset) { _, line in
                    Text(line).font(.caption.monospaced())
                }
            }
            if !extensions.isEmpty {
                Section("Notifications") {
                    ForEach(Array(extensions.reversed().enumerated()), id: \.offset) { _, line in
                        Text(line).font(.caption.monospaced())
                    }
                }
            }
        }
        .navigationTitle("Debug log")
        .task {
            let text = (try? String(contentsOf: SharedPaths.extensionLog, encoding: .utf8)) ?? ""
            extensions = text.split(separator: "\n").map(String.init)
        }
        .toolbar {
            ShareLink(item: (Log.shared.lines + ["", "Notifications:"] + extensions).joined(separator: "\n"))
        }
    }
}
