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
        MenuBarExtra {
            MenuContent()
                .environment(delegate.model)
        } label: {
            Image(systemName: delegate.model.menuBarSymbol)
                .accessibilityLabel("denrei for Mac")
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

enum WindowID {
    static let pair = "pair"
    static let devices = "devices"
    static let acknowledgements = "acknowledgements"
}
