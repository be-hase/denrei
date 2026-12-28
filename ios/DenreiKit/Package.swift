// swift-tools-version: 6.2
import PackageDescription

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
        // denrei-ios, the app's Rust code in one static library: built by scripts/build-rtc-xcframework.sh.
        .binaryTarget(name: "DenreiRtc", path: "../build/DenreiRtc.xcframework"),
        // Localizable.xcstrings: the kit's text for the user (UserText.swift), in English and Japanese.
        .target(name: "DenreiKit", resources: [.process("Localizable.xcstrings")]),
        // The app's core and the device's, in Rust. Apart from DenreiKit: the app's extensions don't
        // need them.
        .target(name: "DenreiAppCore", dependencies: ["DenreiRtc"]),
        // The app's Swift code in a terminal, for checking it against the daemon (macOS only).
        .executableTarget(name: "denrei-swift-dev", dependencies: ["DenreiKit", "DenreiAppCore"]),
        .testTarget(name: "DenreiKitTests", dependencies: ["DenreiKit"]),
        .testTarget(name: "DenreiAppCoreTests", dependencies: ["DenreiAppCore", "DenreiKit"]),
    ]
)
