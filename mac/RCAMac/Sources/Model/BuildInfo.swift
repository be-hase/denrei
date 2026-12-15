import Foundation
import RCAControl

/// Values the build put in Info.plist (see Config/*.xcconfig).
enum BuildInfo {
    static var bundleID: String { Bundle.main.bundleIdentifier ?? "com.example.rca.mac" }

    static var pushEnvironment: PushRegistration.Environment {
        let value = Bundle.main.object(forInfoDictionaryKey: "RCAPushEnvironment") as? String
        return value == PushRegistration.Environment.production.rawValue ? .production : .sandbox
    }

    static var gateway: String {
        Bundle.main.object(forInfoDictionaryKey: "RCAGatewayURL") as? String ?? ""
    }

    static var version: String {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "?"
    }

    /// The bundled `rca` binary.
    static var helper: URL {
        Bundle.main.bundleURL.appending(path: "Contents/Helpers/rca")
    }
}
