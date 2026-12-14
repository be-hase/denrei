import SwiftUI

struct SettingsView: View {
    @Environment(\.dismiss) private var dismiss
    @State private var appLock = Settings.shared.appLock
    @State private var lockAfter = Settings.shared.appLockAfterMinutes
    @State private var faceIDForApprovals = Settings.shared.faceIDForApprovals
    @State private var needsPasscode = false

    var body: some View {
        NavigationStack {
            Form {
                Section("Security") {
                    Toggle("Lock the app", isOn: $appLock)
                    if appLock {
                        Picker("Lock after", selection: $lockAfter) {
                            Text("Immediately").tag(0)
                            Text("1 minute").tag(1)
                            Text("5 minutes").tag(5)
                            Text("15 minutes").tag(15)
                        }
                    }
                    Toggle("Face ID for approvals", isOn: $faceIDForApprovals)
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
            .onChange(of: appLock) { old, new in change(old, new, \.appLock, $appLock) }
            .onChange(of: lockAfter) { old, new in
                // A longer delay weakens the lock: ask first.
                guard Settings.shared.appLock, new > old else {
                    Settings.shared.appLockAfterMinutes = new
                    return
                }
                Task {
                    if await AppLock.authenticate(reason: String(localized: "Change the app lock")) {
                        Settings.shared.appLockAfterMinutes = new
                    } else {
                        lockAfter = old
                    }
                }
            }
            .onChange(of: faceIDForApprovals) { old, new in
                change(old, new, \.faceIDForApprovals, $faceIDForApprovals)
            }
            .alert("Set a passcode first", isPresented: $needsPasscode) {
                Button("OK") {}
            } message: {
                Text("The app lock and Face ID for approvals need a passcode on this device.")
            }
        }
    }
}

extension SettingsView {
    /// Turning a protection on needs a passcode on the device; turning it off needs
    /// the owner. A change that is refused is put back.
    private func change(
        _ old: Bool, _ new: Bool, _ key: ReferenceWritableKeyPath<Settings, Bool>, _ binding: Binding<Bool>
    ) {
        guard Settings.shared[keyPath: key] != new else { return }
        if new {
            guard AppLock.available else {
                needsPasscode = true
                binding.wrappedValue = false
                return
            }
            Settings.shared[keyPath: key] = true
        } else {
            Task {
                if await AppLock.authenticate(reason: String(localized: "Turn off a protection")) {
                    Settings.shared[keyPath: key] = false
                } else {
                    binding.wrappedValue = true
                }
            }
        }
    }
}

private struct DebugLogView: View {
    var body: some View {
        List(Log.shared.lines.reversed(), id: \.self) { line in
            Text(line).font(.caption.monospaced())
        }
        .navigationTitle("Debug log")
        .toolbar {
            ShareLink(item: Log.shared.lines.joined(separator: "\n"))
        }
    }
}
