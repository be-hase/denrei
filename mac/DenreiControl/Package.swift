// swift-tools-version: 6.2
import PackageDescription

/// The Mac app's client for the daemon's local control socket. It knows the socket's framing
/// and the shapes of the replies the menu shows, and nothing of the protocol to devices.
let package = Package(
    name: "DenreiControl",
    defaultLocalization: "en",
    platforms: [.macOS(.v26)],
    products: [
        .library(name: "DenreiControl", targets: ["DenreiControl"]),
    ],
    targets: [
        // Localizable.xcstrings: its text for the user (UserText.swift), in English and Japanese.
        .target(name: "DenreiControl", resources: [.process("Localizable.xcstrings")]),
        .testTarget(name: "DenreiControlTests", dependencies: ["DenreiControl"]),
    ]
)
