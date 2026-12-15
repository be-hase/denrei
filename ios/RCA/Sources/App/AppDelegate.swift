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
        // Gateway challenges and sealed messages all carry content-available, so they reach
        // the app below without permission to show notifications.
        application.registerForRemoteNotifications()
        // The Mac's answer to an internet attempt is also an alert ("Your Mac answered"),
        // which a foreground app must not show.
        UNUserNotificationCenter.current().delegate = self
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
        _ = await model.push.received(userInfo)
        return []
    }
}
