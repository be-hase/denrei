import DenreiKit
import UIKit
import UserNotifications

/// The UIKit side. It owns the app's state from launch on.
final class AppDelegate: NSObject, UIApplicationDelegate {
    let model = AppModel()

    func application(
        _ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        // Follows the keyboard from launch on, for automatic dictation.
        _ = KeyboardLanguage.shared
        // Before the launch ends: a tap on a notification may be what started the app.
        UNUserNotificationCenter.current().delegate = self
        #if DEBUG
        Demo.fill(model)
        #endif
        return true
    }

    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken token: Data) {
        model.notifications.registered(token)
    }

    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: any Error) {
        model.notifications.notRegistered(error)
    }
}

extension AppDelegate: UNUserNotificationCenterDelegate {
    /// The system's handlers, which it doesn't mark as safe to pass on.
    private nonisolated struct Handler<T>: @unchecked Sendable { let call: (T) -> Void }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        let content = notification.request.content
        let (payload, done) = (NotifyPayload(content.userInfo), Handler(call: completionHandler))
        // One that the extension made quiet stays in the list.
        let how: UNNotificationPresentationOptions = content.interruptionLevel == .passive ? [.list] : [.banner, .list, .sound]
        Task { @MainActor in done.call(model.notifications.shows(payload) ? how : []) }
    }

    nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        let payload = NotifyPayload(response.notification.request.content.userInfo)
        let (opens, done) = (response.actionIdentifier == UNNotificationDefaultActionIdentifier, Handler<Void> { completionHandler() })
        Task { @MainActor in
            if opens { model.notifications.tapped(payload) }
            done.call(())
        }
    }
}
