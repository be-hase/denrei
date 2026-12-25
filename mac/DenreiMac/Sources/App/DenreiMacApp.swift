import SwiftUI

@main
enum Main {
    static func main() {
        #if DEBUG
        // Screenshots with made-up data, instead of the app.
        if Demo.run() { return }
        #endif
        DenreiMacApp.main()
    }
}

struct DenreiMacApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate

    var body: some Scene {
        // Always inserted, as the app sees it: without that, macOS quits the app, and the daemon with
        // it, once its item is hidden in System Settings. The menu then opens as the app is opened
        // again (`AppDelegate.applicationShouldHandleReopen`).
        MenuBarExtra(isInserted: .constant(true)) {
            MenuContent()
                .environment(delegate.model)
        } label: {
            MenuBarLabel(delegate: delegate)
        }
        .menuBarExtraStyle(.menu)

        Window("Pair a New Device", id: WindowID.pair) {
            PairingView()
                .environment(delegate.model)
        }
        .windowResizability(.contentSize)
        .defaultLaunchBehavior(.suppressed)
        .restorationBehavior(.disabled)

        Window("Paired Devices", id: WindowID.devices) {
            DevicesView()
                .environment(delegate.model)
        }
        .defaultSize(width: 560, height: 320)
        .defaultLaunchBehavior(.suppressed)
        .restorationBehavior(.disabled)

        Window("Acknowledgements", id: WindowID.acknowledgements) {
            AcknowledgementsView()
        }
        .defaultSize(width: 640, height: 560)
        .defaultLaunchBehavior(.suppressed)
        .restorationBehavior(.disabled)
    }
}

private struct MenuBarLabel: View {
    let delegate: AppDelegate
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        Image(systemName: delegate.model.menuBarSymbol)
            .accessibilityLabel("denrei for Mac")
            // For the menu outside the menu bar, which belongs to no scene.
            .onAppear { delegate.openWindow = openWindow }
    }
}

enum WindowID {
    static let pair = "pair"
    static let devices = "devices"
    static let acknowledgements = "acknowledgements"
}
