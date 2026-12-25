import SwiftUI

/// The status bar menu: one line of state, what needs the user, then the conversations from
/// devices, the devices, and the rest in submenus, so its height doesn't grow with the
/// conversations.
struct MenuContent: View {
    /// How windows are opened from outside the app's scenes.
    var opened: OpenWindowAction?
    @Environment(AppModel.self) private var model
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Text(model.statusLine)
        if let reason = model.failureLine {
            Text(reason)
            Button("Try Again") { model.supervisor.retry() }
            Button("Open Logs") { model.openLogs() }
        }
        if let line = model.externalLine {
            Text(line)
        }
        if let line = model.pairingLine {
            Text(line)
        }
        AttentionItems()
        if let version = model.updater.waitingVersion {
            Button("Update to denrei for Mac \(version)…") { model.updater.checkNow() }
        }
        // Nothing to hurry for: they do no harm.
        if !model.installedPlugins.isEmpty {
            Button("denrei's Plugins Aren't Needed Anymore…") { InstalledPlugins.explain(model.installedPlugins) }
        }
        if let conversations = model.conversations {
            Divider()
            if conversations.isEmpty {
                Text("No conversations from your devices")
            } else {
                Menu(String(localized: "Conversations from your devices: \(conversations.count)")) {
                    ConversationItems()
                }
            }
        }
        Divider()
        Button("Pair a New Device…") { open(WindowID.pair) }
            .disabled(!model.supervisor.isReachable)
        Button("Paired Devices…") { open(WindowID.devices) }
            .disabled(!model.supervisor.isReachable)
        Divider()
        Menu("Settings") { SettingsItems() }
        Menu("About denrei for Mac") { AboutItems(open: open) }
        // Only in a build that updates itself (Updater).
        if model.updater.isAvailable {
            Button("Check for Updates…") { model.updater.checkNow() }
                .disabled(!model.updater.canCheck)
        }
        Divider()
        Button("Quit denrei for Mac") { model.quit() }
            .keyboardShortcut("q")
    }

    private func open(_ id: String) {
        (opened ?? openWindow)(id: id)
        NSApp.activate()
    }
}

/// What needs the user: devices or this app too old, and the Local Network permission.
struct AttentionItems: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        // Two devices can have the same name.
        ForEach(Array(model.attentionLines.enumerated()), id: \.offset) { _, line in
            Label(line, systemImage: "exclamationmark.triangle")
        }
        if model.needsLocalNetwork {
            // System Settings has no link to the Local Network pane itself: the item names it.
            Button("Turn On denrei for Mac in Privacy & Security > Local Network…") {
                model.openLocalNetworkSettings()
            }
        }
    }
}

/// The conversations devices started or resumed, each opening in a Terminal window.
struct ConversationItems: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        ForEach(model.conversationLines, id: \.conversation.id) { line in
            Menu(line.text) {
                Button("Open in a Terminal") { model.openInTerminal(line.conversation) }
                Button("Copy Command") { model.copyCommand(line.conversation) }
            }
            .disabled(!line.conversation.canOpen)
        }
        if let more = model.moreConversations {
            Text(more)
        }
    }
}

struct SettingsItems: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        Toggle(
            "Open at Login",
            isOn: Binding(
                get: { model.loginItem.isEnabled },
                set: { model.loginItem.set($0) }))
        if model.updater.isAvailable {
            Toggle(
                "Check for Updates Automatically",
                isOn: Binding(
                    get: { model.updater.checksAutomatically },
                    set: { model.updater.setChecksAutomatically($0) }))
        }
        // docs/spec/04-transport.md#through-a-hub: the daemon restarts with the new setting. Only
        // where it can apply, or while it is on, so that it can be turned off.
        if model.canBeHub || model.hub {
            Divider()
            Toggle(
                "Hub for Macs on This Network",
                isOn: Binding(get: { model.hub }, set: { model.setHub($0) })
            )
            .disabled(model.supervisor.state != .running || model.supervisor.restarting)
        }
        Divider()
        // Which terminal the conversations from the iPhone open in: only where there is a choice.
        let terminals = Terminals.installed
        if terminals.count > 1 {
            Picker("Open Conversations In", selection: Binding(get: { model.terminal }, set: { model.terminal = $0 })) {
                Text("Default (\(Terminals.standard?.name ?? "Terminal"))").tag(String?.none)
                ForEach(terminals) { Text(verbatim: $0.name).tag(String?.some($0.id)) }
            }
            .pickerStyle(.menu)
        }
        Button("Install Command Line Tool…") { model.installCommandLineTool() }
        if ChatGPTApp.installed != nil {
            Divider()
            Button("Same Codex Conversations in the ChatGPT App…") { ChatGPTApp.share(client: model.client) }
                .disabled(!model.supervisor.isReachable)
        }
    }
}

struct AboutItems: View {
    @Environment(AppModel.self) private var model
    let open: (String) -> Void

    var body: some View {
        Text("Version \(BuildInfo.version) (\(BuildInfo.build))")
        if let line = model.daemonVersionLine {
            Text(line)
        }
        Divider()
        Button("Open Logs") { model.openLogs() }
        Button("Acknowledgements…") { open(WindowID.acknowledgements) }
    }
}
