import BackgroundTasks
import DenreiKit
import UIKit
import UserNotifications

/// The UIKit side: remote notifications. It owns the app's state, so a push that launches
/// the app in the background finds it without a scene.
final class AppDelegate: NSObject, UIApplicationDelegate, UNUserNotificationCenterDelegate {
    let model = AppModel()

    func application(
        _ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        // Gateway challenges and sealed messages all carry content-available, so they reach
        // the app below without permission to show notifications.
        application.registerForRemoteNotifications()
        // Follows the keyboard from launch on, for automatic dictation.
        _ = KeyboardLanguage.shared
        // The Mac's answer to an internet attempt is also an alert ("Your Mac answered"),
        // which a foreground app must not show; and actions on alerts come here, also when
        // iOS launches the app in the background for them.
        UNUserNotificationCenter.current().delegate = self
        model.notifier.start()
        #if DEBUG
        Demo.fill(model)
        #endif
        model.liveActivities.start()
        PushRefresh.register(model)
        return true
    }

    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
        model.push.registered(token: deviceToken)
    }

    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: any Error) {
        model.push.registrationFailed(error)
    }

    /// Every push of the gateway's, in the foreground and the background: the Mac's answer
    /// to an internet attempt included, whether or not the app may show notifications.
    func application(
        _ application: UIApplication, didReceiveRemoteNotification userInfo: [AnyHashable: Any]
    ) async -> UIBackgroundFetchResult {
        await model.push.received(userInfo)
    }

    /// A sealed push that arrives as an alert while the app is in the foreground: not
    /// presented (docs/spec/04-transport.md#push-gateway). It is handed on as well, for a
    /// delivery that skips the call above; when both come, the second finds the message's
    /// id in the replay guard and does nothing.
    func userNotificationCenter(
        _ center: UNUserNotificationCenter, willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        let userInfo = notification.request.content.userInfo
        guard PushPayload(userInfo) != nil else { return [.banner, .list] }
        // An alert the extension verified: shown, as it may have left before the Mac saw
        // this app in the foreground, or it withdraws one already shown.
        // A withdrawal (passive) corrects the list quietly.
        if userInfo[AlertRecords.shownKey] as? Bool == true {
            return notification.request.content.interruptionLevel == .passive ? [.list] : [.banner, .list]
        }
        _ = await model.push.received(userInfo)
        return []
    }

    /// An action on a notification, or a tap on it. Actions that act don't open the app
    /// (docs/spec/07-ios-app.md#lifecycle): iOS runs the app in the background for them.
    func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse) async {
        let content = response.notification.request.content
        let userInfo = content.userInfo
        switch response.actionIdentifier {
        case UNNotificationDismissActionIdentifier:
            return
        case UNNotificationDefaultActionIdentifier, AlertAction.open.rawValue:
            // The session of the verified alert (or the one this app's notification names);
            // otherwise only the Mac the push came from.
            if let target = model.notifier.target(of: response.notification.request), model.host(target.host) != nil {
                model.openSession = target
                model.openHost = target.host
            } else if case .sealed(let from, _)? = PushPayload(userInfo), model.host(from) != nil {
                model.openHost = from
            }
        default:
            guard let action = AlertAction(rawValue: response.actionIdentifier) else { return }
            let text = (response as? UNTextInputNotificationResponse)?.userText
            let model = model
            await withDeadline(PushService.backgroundBudget, fallback: ()) {
                await model.notifier.perform(action, content: content, text: text, model: model)
            }
        }
    }
}

/// The background app refresh that renews this device's push addresses for its hosts when
/// the app isn't opened (docs/spec/04-transport.md#push-addresses). iOS decides when it runs,
/// and doesn't while Background App Refresh is off for the app.
enum PushRefresh {
    /// Listed in Info.plist (`BGTaskSchedulerPermittedIdentifiers`).
    static var identifier: String { (Bundle.main.bundleIdentifier ?? "com.example.denrei") + ".push-refresh" }

    /// Registers the handler; before the end of launch, as iOS requires. Runs on the main
    /// queue.
    static func register(_ model: AppModel) {
        let registered = BGTaskScheduler.shared.register(forTaskWithIdentifier: identifier, using: .main) { task in
            MainActor.assumeIsolated { run(task, model: model) }
        }
        if !registered { Log.shared.add("push: cannot register the background refresh") }
    }

    /// Asks for the next run. A request already made is replaced.
    static func schedule(_ push: PushService) {
        let request = BGAppRefreshTaskRequest(identifier: identifier)
        request.earliestBeginDate = push.nextRefresh()
        do {
            try BGTaskScheduler.shared.submit(request)
        } catch {
            // The simulator has none, nor has an app whose Background App Refresh is off.
            Log.shared.add("push: cannot schedule a background refresh: \(error)")
        }
    }

    private static func run(_ task: BGTask, model: AppModel) {
        // The next one first: this one may run out of time.
        schedule(model.push)
        let completion = Completion(task)
        let work = Task {
            let done = await model.push.refresh()
            Log.shared.add("push: background refresh \(done ? "done" : "out of time")")
            // Again, from what this run left: an address it couldn't send is tried sooner.
            schedule(model.push)
            completion.finish(success: done)
        }
        // iOS ends the time early: the task is completed at once, and the steps go on to no
        // further host. A request already under way stops when the app is suspended; an
        // address is stored before it is sent, so none is handed out twice.
        let push = model.push
        task.expirationHandler = { @Sendable in
            work.cancel()
            completion.finish(success: false)
            Task { @MainActor in push.stopBackgroundWork() }
        }
    }

    /// Completes a task once, from whichever comes first: the work or the expiration.
    private nonisolated final class Completion: @unchecked Sendable {
        private let lock = NSLock()
        private var task: BGTask?

        init(_ task: BGTask) { self.task = task }

        func finish(success: Bool) {
            lock.withLock { task.take() }?.setTaskCompleted(success: success)
        }
    }
}
