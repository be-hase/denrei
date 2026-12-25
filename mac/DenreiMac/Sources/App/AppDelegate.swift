import AppKit
import Dispatch
import SwiftUI

/// The app's menu bar item, which the user can hide in System Settings: it is taken out then, and
/// macOS doesn't put it back once it is allowed there again. So it is asked for again while System
/// Settings is in front, and as another app comes to the front; macOS takes it out again while it isn't allowed.
@Observable final class MenuBarItem {
    var inserted = true
    @ObservationIgnored private var watching: Task<Void, Never>?

    func watchSettings() {
        watching = Task {
            let activated = NSWorkspace.shared.notificationCenter.notifications(
                named: NSWorkspace.didActivateApplicationNotification)
            for await _ in activated.map({ _ in () }) {
                // Also as System Settings is left, which may have been in front since before.
                inserted = true
                while Self.settingsInFront {
                    try? await Task.sleep(for: .seconds(2))
                    inserted = true
                }
            }
        }
    }

    private static var settingsInFront: Bool {
        NSWorkspace.shared.frontmostApplication?.bundleIdentifier == "com.apple.systempreferences"
    }
}

/// The AppKit side: starting, and stopping the daemon before the app quits.
final class AppDelegate: NSObject, NSApplicationDelegate {
    let model = AppModel()
    let menuBarItem = MenuBarItem()
    private var signalSources: [any DispatchSourceSignal] = []
    private var terminating = false
    /// Opens the app's windows (`WindowID`), once the menu bar item is up.
    var openWindow: OpenWindowAction?
    /// The menu, at the pointer.
    private var menu: NSMenu?

    func applicationDidFinishLaunching(_ notification: Notification) {
        quitOnSignals()
        menuBarItem.watchSettings()
        model.launch()
        Task {
            // After the menu bar item is up.
            try? await Task.sleep(for: .milliseconds(500))
            await model.loginItem.askOnce()
        }
    }

    /// Opened again while it runs: its menu, at the pointer, as its item may be hidden in System
    /// Settings, or behind the notch.
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        guard !hasVisibleWindows, !terminating, menu == nil else { return true }
        // In the app's language, which only a scene has by itself.
        let language = Locale(identifier: Bundle.main.preferredLocalizations.first ?? "en")
        let menu = NSHostingMenu(
            rootView: MenuContent(opened: openWindow).environment(model).environment(\.locale, language))
        self.menu = menu
        // After the event that opened it, which the menu would hold up.
        RunLoop.main.perform {
            MainActor.assumeIsolated {
                NSApp.activate()
                menu.popUp(positioning: nil, at: NSEvent.mouseLocation, in: nil)
                self.menu = nil
            }
        }
        return false
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        // A second request while the daemon stops: the first one finishes the job.
        guard !terminating else { return .terminateCancel }
        terminating = true
        Task {
            await model.shutdown()
            NSApp.reply(toApplicationShouldTerminate: true)
        }
        return .terminateLater
    }

    /// Quits from the run loop. `terminate` waits for the daemon to stop in a nested run
    /// loop, which can't serve the main queue if it is called from a block on it.
    nonisolated static func quit() {
        RunLoop.main.perform(inModes: [.common]) {
            MainActor.assumeIsolated { NSApp.terminate(nil) }
        }
    }

    /// SIGTERM and SIGINT quit like the menu's Quit, so the daemon is stopped too. A write
    /// to a connection the daemon closed fails instead of raising SIGPIPE.
    private func quitOnSignals() {
        signal(SIGPIPE, SIG_IGN)
        for sig in [SIGTERM, SIGINT, SIGHUP] {
            signal(sig, SIG_IGN)
            let source = DispatchSource.makeSignalSource(signal: sig, queue: .main)
            source.setEventHandler { AppDelegate.quit() }
            source.resume()
            signalSources.append(source)
        }
    }
}
