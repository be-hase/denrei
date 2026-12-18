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
