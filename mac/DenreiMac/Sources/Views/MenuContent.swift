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
        if model.canRetry {
            Button("Try Again") { model.supervisor.retry() }
        }
        Divider()
        Button("Pair a Device…") { open(WindowID.pair) }
            .disabled(!model.supervisor.isReachable)
        Button("Devices…") { open(WindowID.devices) }
            .disabled(!model.supervisor.isReachable)
        Divider()
        Button("Install Command Line Tool…") { model.installCommandLineTool() }
        Toggle(
            "Open at Login",
            isOn: Binding(
                get: { model.loginItem.isEnabled },
                set: { model.loginItem.set($0) }))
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
