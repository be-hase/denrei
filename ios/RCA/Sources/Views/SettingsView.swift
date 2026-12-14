import SwiftUI

struct SettingsView: View {
    @Environment(\.dismiss) private var dismiss
    @State private var appLock = Settings.shared.appLock
    @State private var lockAfter = Settings.shared.appLockAfterMinutes
    @State private var faceIDForApprovals = Settings.shared.faceIDForApprovals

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
            .onChange(of: appLock) { _, v in Settings.shared.appLock = v }
            .onChange(of: lockAfter) { _, v in Settings.shared.appLockAfterMinutes = v }
            .onChange(of: faceIDForApprovals) { _, v in Settings.shared.faceIDForApprovals = v }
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
