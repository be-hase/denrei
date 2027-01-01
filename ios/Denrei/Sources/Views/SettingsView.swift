import SwiftUI
import DenreiKit

struct SettingsView: View {
    @Environment(AppModel.self) private var model
    @State private var appearance = Settings.shared.appearance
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

    var body: some View {
        NavigationStack {
            Form {
                if model.notifications.available { NotificationsSection() }
                Section {
                    Picker("Appearance", selection: $appearance) {
                        Text("System").tag(Appearance.system)
                        Text("Light").tag(Appearance.light)
                        Text("Dark").tag(Appearance.dark)
                    }
                }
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
                    Picker("Language", selection: $voiceLanguage) {
                        Text("Automatic").tag(VoiceLanguage.automatic)
                        Text("Japanese").tag(VoiceLanguage.japanese)
                        Text("English").tag(VoiceLanguage.english)
                    }
                    Picker("After holding the mic", selection: $sendAfterDictation) {
                        Text("Review first").tag(false)
                        Text("Send directly").tag(true)
                    }
                    .roomyChoices()
                    Toggle("Read replies aloud", isOn: $readRepliesAloud)
                    // Only with replies read aloud: it listens again after one was read.
                    if readRepliesAloud {
                        Toggle("Hands-free with headphones", isOn: $handsFree)
                    }
                } header: {
                    Text("Voice")
                } footer: {
                    if readRepliesAloud {
                        Text("Speech is recognized on this iPhone. Automatic follows the keyboard's language. Hands-free: with headphones, the app listens again after a reply was read, and sends what you said.")
                    } else {
                        Text("Speech is recognized on this iPhone. Automatic follows the keyboard's language.")
                    }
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
                // What the app is, not settings: last.
                Section {
                    LabeledContent("Version",
                                   value: Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "")
                    LabeledContent("Internet", value: AppModel.gateway == nil
                        ? String(localized: "Off in this build") : String(localized: "Through the gateway"))
                    NavigationLink("Acknowledgements") { AcknowledgementsView() }
                    NavigationLink("Debug log") { DebugLogView() }
                } header: {
                    Text("About")
                } footer: {
                    Text("Away from the Mac's network, the app reaches it through the gateway's relay, which forwards only encrypted messages.")
                }
            }
            .navigationTitle("Settings")
            // With the lock on, notifications leave the titles out.
            .onChange(of: appLock) { _, _ in model.notifications.changed() }
            .onChange(of: appearance) { _, v in
                Settings.shared.appearance = v
                v.show()
            }
            .onChange(of: imageLongEdge) { _, v in Settings.shared.imageLongEdge = v }
            .onChange(of: imageFormat) { _, v in Settings.shared.imageFormat = v }
            .onChange(of: voiceLanguage) { _, v in Settings.shared.voiceLanguage = v }
            .onChange(of: sendAfterDictation) { _, v in Settings.shared.sendAfterDictation = v }
            .onChange(of: readRepliesAloud) { _, v in Settings.shared.readRepliesAloud = v }
            .onChange(of: handsFree) { _, v in Settings.shared.handsFree = v }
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
    var body: some View {
        List {
            ForEach(Array(Log.shared.lines.reversed().enumerated()), id: \.offset) { _, line in
                Text(line).font(.caption.monospaced())
            }
        }
        .navigationTitle("Debug log")
        .toolbar {
            ShareLink(item: Log.shared.lines.joined(separator: "\n"))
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
