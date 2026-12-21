import Foundation

/// Values the build put in Info.plist (see Config/*.xcconfig).
enum BuildInfo {
    static var bundleID: String { Bundle.main.bundleIdentifier ?? "com.example.denrei.mac" }

    /// The gateway whose relay the daemon connects to; empty in a build without one.
    static var gateway: String {
        let value = Bundle.main.object(forInfoDictionaryKey: "DenreiGatewayURL") as? String ?? ""
        return value.trimmingCharacters(in: .whitespaces)
    }

    static var version: String {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "?"
    }

    static var build: String {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleVersion") as? String ?? "?"
    }

    /// The bundled `denrei` binary.
    static var helper: URL {
        Bundle.main.bundleURL.appending(path: "Contents/Helpers/denrei")
    }
}
