import SwiftUI

/// The status bar menu.
struct MenuContent: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Text(model.daemonLine)
        ForEach(model.detailLines, id: \.self) { line in
            Text(line)
        }
        if !model.sessionLines.isEmpty {
            Divider()
            Section("Sessions rc on") {
                ForEach(model.sessionLines, id: \.self) { line in
                    Text(line)
                }
            }
        }
        if model.needsLocalNetwork {
            Button("Open Privacy & Security Settings…") { model.openLocalNetworkSettings() }
        }
        if model.canRetry {
            Button("Try Again") { model.supervisor.retry() }
        }
        if let version = model.updater.waitingVersion {
            Button("Update to denrei for Mac \(version)…") { model.updater.checkNow() }
        }
        Divider()
        Button("Pair a Device…") { open(WindowID.pair) }
            .disabled(!model.supervisor.isReachable)
        Button("Devices…") { open(WindowID.devices) }
            .disabled(!model.supervisor.isReachable)
        // docs/spec/04-transport.md#through-a-hub: the daemon restarts with the new setting.
        Toggle(
            "Hub for Macs on This Network",
            isOn: Binding(get: { model.hub }, set: { model.setHub($0) })
        )
        .disabled(
            model.supervisor.state != .running || model.supervisor.restarting
                || (!model.canBeHub && !model.hub)
        )
        Divider()
        Button("Install Command Line Tool…") { model.installCommandLineTool() }
        Toggle(
            "Open at Login",
            isOn: Binding(
                get: { model.loginItem.isEnabled },
                set: { model.loginItem.set($0) }))
        // Only in a build that updates itself (Updater).
        if model.updater.isAvailable {
            Button("Check for Updates…") { model.updater.checkNow() }
                .disabled(!model.updater.canCheck)
            Toggle(
                "Check for Updates Automatically",
                isOn: Binding(
                    get: { model.updater.checksAutomatically },
                    set: { model.updater.setChecksAutomatically($0) }))
        }
        Button("Open Logs") { model.openLogs() }
        Button("Acknowledgements…") { open(WindowID.acknowledgements) }
        Divider()
        Button("Quit denrei for Mac") { AppDelegate.quit() }
            .keyboardShortcut("q")
    }

    private func open(_ id: String) {
        openWindow(id: id)
        NSApp.activate()
    }
}
