// swift-tools-version: 6.2
import Foundation
import PackageDescription

/// denrei-ios, the internet path and the app's core in one static library: built by scripts/build-rtc-xcframework.sh.
/// DENREI_RTC_XCFRAMEWORK (relative to this directory) points to a test build of it instead.
let rtc = ProcessInfo.processInfo.environment["DENREI_RTC_XCFRAMEWORK"] ?? "../build/DenreiRtc.xcframework"

let package = Package(
    name: "DenreiKit",
    defaultLocalization: "en",
    platforms: [.iOS(.v26), .macOS(.v26)],
    products: [
        .library(name: "DenreiKit", targets: ["DenreiKit"]),
        .library(name: "DenreiAppCore", targets: ["DenreiAppCore"]),
        .executable(name: "denrei-swift-dev", targets: ["denrei-swift-dev"]),
    ],
    targets: [
        .binaryTarget(name: "DenreiRtc", path: rtc),
        // Localizable.xcstrings: the kit's text for the user (UserText.swift), in English and Japanese.
        .target(name: "DenreiKit", dependencies: ["DenreiRtc"], resources: [.process("Localizable.xcstrings")]),
        // The app's core in the same library. Apart from DenreiKit: the app's extensions don't need it,
        // and what isn't called isn't linked.
        .target(name: "DenreiAppCore", dependencies: ["DenreiRtc"]),
        // A terminal device client for checking DenreiKit against the daemon (macOS only).
        .executableTarget(name: "denrei-swift-dev", dependencies: ["DenreiKit"]),
        .testTarget(name: "DenreiKitTests", dependencies: ["DenreiKit"]),
        .testTarget(name: "DenreiAppCoreTests", dependencies: ["DenreiAppCore", "DenreiKit"]),
    ]
)
