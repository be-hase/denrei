import AppKit
import Dispatch

/// The AppKit side: remote notifications, and stopping the daemon before the app quits.
final class AppDelegate: NSObject, NSApplicationDelegate {
    let model = AppModel()
    private var signalSources: [any DispatchSourceSignal] = []
    private var terminating = false

    func applicationDidFinishLaunching(_ notification: Notification) {
        quitOnSignals()
        model.launch()
        // The token goes to the daemon. The app never asks to show notifications: it
        // receives pushes only to hand them over.
        NSApplication.shared.registerForRemoteNotifications()
        Task {
            // After the menu bar item is up.
            try? await Task.sleep(for: .milliseconds(500))
            await model.loginItem.askOnce()
        }
    }

    func application(
        _ application: NSApplication,
        didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data
    ) {
        model.pushRegistered(deviceToken)
    }

    func application(
        _ application: NSApplication,
        didFailToRegisterForRemoteNotificationsWithError error: any Error
    ) {
        model.pushRegistrationFailed(error)
    }

    func application(
        _ application: NSApplication, didReceiveRemoteNotification userInfo: [String: Any]
    ) {
        model.pushReceived(userInfo)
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
