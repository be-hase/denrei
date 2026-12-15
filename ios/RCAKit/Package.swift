// swift-tools-version: 6.2
import Foundation
import PackageDescription

/// rca-rtc, the internet path, as a static library: built by scripts/build-rtc-xcframework.sh.
/// RCA_RTC_XCFRAMEWORK (relative to this directory) points to a test build of it instead.
let rtc = ProcessInfo.processInfo.environment["RCA_RTC_XCFRAMEWORK"] ?? "../build/RcaRtc.xcframework"

let package = Package(
    name: "RCAKit",
    platforms: [.iOS(.v26), .macOS(.v26)],
    products: [
        .library(name: "RCAKit", targets: ["RCAKit"]),
        .executable(name: "rca-swift-dev", targets: ["rca-swift-dev"]),
    ],
    targets: [
        .binaryTarget(name: "RcaRtc", path: rtc),
        .target(name: "RCAKit", dependencies: ["RcaRtc"]),
        // A terminal device client for checking RCAKit against the daemon (macOS only).
        .executableTarget(name: "rca-swift-dev", dependencies: ["RCAKit"]),
        .testTarget(name: "RCAKitTests", dependencies: ["RCAKit"]),
    ]
)
