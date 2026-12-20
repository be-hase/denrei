import DenreiKit
import UIKit

/// The UIKit side. It owns the app's state from launch on.
final class AppDelegate: NSObject, UIApplicationDelegate {
    let model = AppModel()

    func application(
        _ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        // Follows the keyboard from launch on, for automatic dictation.
        _ = KeyboardLanguage.shared
        #if DEBUG
        Demo.fill(model)
        #endif
        return true
    }
}
