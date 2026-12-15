// swift-tools-version: 6.2
import PackageDescription

/// The Mac app's client for the daemon's local control socket. It knows the socket's framing
/// and the shapes of the replies the menu shows, and nothing of the protocol to devices.
let package = Package(
    name: "RCAControl",
    platforms: [.macOS(.v26)],
    products: [
        .library(name: "RCAControl", targets: ["RCAControl"]),
    ],
    targets: [
        .target(name: "RCAControl"),
        .testTarget(name: "RCAControlTests", dependencies: ["RCAControl"]),
    ]
)
