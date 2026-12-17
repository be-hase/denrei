import DenreiControl
import Foundation

/// Values the build put in Info.plist (see Config/*.xcconfig).
enum BuildInfo {
    static var bundleID: String { Bundle.main.bundleIdentifier ?? "com.example.denrei.mac" }

    static var pushEnvironment: PushRegistration.Environment {
        let value = Bundle.main.object(forInfoDictionaryKey: "DenreiPushEnvironment") as? String
        return value == PushRegistration.Environment.production.rawValue ? .production : .sandbox
    }

    static var gateway: String {
        Bundle.main.object(forInfoDictionaryKey: "DenreiGatewayURL") as? String ?? ""
    }

    static var version: String {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "?"
    }

    /// The bundled `denrei` binary.
    static var helper: URL {
        Bundle.main.bundleURL.appending(path: "Contents/Helpers/denrei")
    }
}
