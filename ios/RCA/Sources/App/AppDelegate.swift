import RCAKit
import UIKit
import UserNotifications

/// The UIKit side: remote notifications. It owns the app's state, so a push that launches
/// the app in the background finds it without a scene.
final class AppDelegate: NSObject, UIApplicationDelegate, UNUserNotificationCenterDelegate {
    let model = AppModel()

    func application(
        _ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        // Quiet pushes only (gateway challenges and sealed messages), which need no
        // permission to show notifications.
        application.registerForRemoteNotifications()
        // The Mac's answer to an internet attempt is an alert push ("Your Mac answered"),
        // which reaches a foreground app here, not as a remote notification.
        UNUserNotificationCenter.current().delegate = self
        return true
    }

    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
        model.push.registered(token: deviceToken)
    }

    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: any Error) {
        model.push.registrationFailed(error)
    }

    func application(
        _ application: UIApplication, didReceiveRemoteNotification userInfo: [AnyHashable: Any]
    ) async -> UIBackgroundFetchResult {
        await model.push.received(userInfo)
    }

    /// A sealed push that arrives as an alert while the app is in the foreground: handled,
    /// and not presented (docs/spec/04-transport.md#push-gateway).
    func userNotificationCenter(
        _ center: UNUserNotificationCenter, willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        let userInfo = notification.request.content.userInfo
        guard PushPayload(userInfo) != nil else { return [.banner, .list] }
        _ = await model.push.received(userInfo)
        return []
    }
}
