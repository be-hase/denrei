// swift-tools-version: 6.2
import PackageDescription

let package = Package(
    name: "RCAKit",
    platforms: [.iOS(.v26), .macOS(.v26)],
    products: [
        .library(name: "RCAKit", targets: ["RCAKit"]),
        .executable(name: "rca-swift-dev", targets: ["rca-swift-dev"]),
    ],
    targets: [
        .target(name: "RCAKit"),
        // A terminal device client for checking RCAKit against the daemon (macOS only).
        .executableTarget(name: "rca-swift-dev", dependencies: ["RCAKit"]),
        .testTarget(name: "RCAKitTests", dependencies: ["RCAKit"]),
    ]
)
