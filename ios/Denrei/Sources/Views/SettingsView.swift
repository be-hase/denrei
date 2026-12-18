import SwiftUI
import DenreiKit

struct SettingsView: View {
    @Environment(\.dismiss) private var dismiss
    @Environment(AppModel.self) private var model
    @State private var appLock = Settings.shared.appLock
    @State private var lockAfter = Settings.shared.appLockAfterMinutes
    @State private var faceIDForApprovals = Settings.shared.faceIDForApprovals
    @State private var needsPasscode = false
    @State private var authenticating = false
    @State private var imageLongEdge = Settings.shared.imageLongEdge
    @State private var imageFormat = Settings.shared.imageFormat
    @State private var voiceLanguage = Settings.shared.voiceLanguage
    @State private var sendAfterDictation = Settings.shared.sendAfterDictation
    @State private var readRepliesAloud = Settings.shared.readRepliesAloud
    @State private var handsFree = Settings.shared.handsFree
    @State private var backgroundRefresh = UIApplication.shared.backgroundRefreshStatus
    @Environment(\.scenePhase) private var scenePhase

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
                    Picker("Language", selection: $voiceLanguage) {
                        Text("Automatic").tag(VoiceLanguage.automatic)
                        Text("Japanese").tag(VoiceLanguage.japanese)
                        Text("English").tag(VoiceLanguage.english)
                    }
                    Picker("After dictation", selection: $sendAfterDictation) {
                        Text("Review first").tag(false)
                        Text("Send directly").tag(true)
                    }
                    .roomyChoices()
                    Toggle("Read replies aloud", isOn: $readRepliesAloud)
                    Toggle("Hands-free with headphones", isOn: $handsFree)
                        .disabled(!readRepliesAloud)
                } header: {
                    Text("Voice")
                } footer: {
                    Text("Speech is recognized on this iPhone. Automatic follows the keyboard's language. Hands-free: with headphones, the app listens again after a reply was read, and sends what you said.")
                }
                Section("Images") {
                    Picker("Maximum size", selection: $imageLongEdge) {
                        Text("1024 px").tag(1024)
                        Text("2048 px").tag(2048)
                        Text("4096 px").tag(4096)
                    }
                    Picker("Format", selection: $imageFormat) {
                        Text("Automatic").tag(ImagePreparation.Format.automatic)
                        Text("JPEG").tag(ImagePreparation.Format.jpeg)
                        Text("PNG").tag(ImagePreparation.Format.png)
                    }
                }
                Section {
                    LabeledContent("Push", value: model.push.summary)
                } footer: {
                    VStack(alignment: .leading, spacing: 8) {
                        Text("Lets your Mac reach this device when it isn't on the same network.")
                        // Without it, this device renews its push addresses only when the app
                        // runs (docs/spec/04-transport.md#push-addresses).
                        if backgroundRefresh != .available, model.push.status != .unconfigured {
                            Text("Background App Refresh is off for denrei. Notifications from your Mac may stop if you don't open the app for about 20 days.")
                        }
                    }
                }
                Section {
                    NavigationLink("Debug log") { DebugLogView() }
                }
                Section {
                    LabeledContent("Version",
                                   value: Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "")
                    NavigationLink("Acknowledgements") { AcknowledgementsView() }
                }
            }
            .navigationTitle("Settings")
            .navigationBarTitleDisplayMode(.inline)
            .onChange(of: imageLongEdge) { _, v in Settings.shared.imageLongEdge = v }
            .onChange(of: imageFormat) { _, v in Settings.shared.imageFormat = v }
            .onChange(of: voiceLanguage) { _, v in Settings.shared.voiceLanguage = v }
            .onChange(of: sendAfterDictation) { _, v in Settings.shared.sendAfterDictation = v }
            .onChange(of: readRepliesAloud) { _, v in Settings.shared.readRepliesAloud = v }
            .onChange(of: handsFree) { _, v in Settings.shared.handsFree = v }
            // It may have changed in the Settings app meanwhile.
            .onChange(of: scenePhase) { _, _ in backgroundRefresh = UIApplication.shared.backgroundRefreshStatus }
            .onReceive(NotificationCenter.default.publisher(for: UIApplication.backgroundRefreshStatusDidChangeNotification)) { _ in
                backgroundRefresh = UIApplication.shared.backgroundRefreshStatus
            }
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

extension View {
    /// A picker's menu cuts a long choice short at the largest text sizes; there, the choices
    /// open on a page of their own, and the one chosen shows in full.
    func roomyChoices() -> some View { modifier(RoomyChoices()) }
}

private struct RoomyChoices: ViewModifier {
    @Environment(\.dynamicTypeSize) private var typeSize

    func body(content: Content) -> some View {
        if typeSize.isAccessibilitySize {
            content.pickerStyle(.navigationLink)
        } else {
            content
        }
    }
}
