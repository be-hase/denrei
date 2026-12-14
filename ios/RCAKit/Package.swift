// swift-tools-version: 6.2
import PackageDescription

let package = Package(
    name: "RCAKit",
    platforms: [.iOS(.v26), .macOS(.v26)],
    products: [
        .library(name: "RCAKit", targets: ["RCAKit"])
    ],
    targets: [
        .target(name: "RCAKit"),
        .testTarget(name: "RCAKitTests", dependencies: ["RCAKit"]),
    ]
)
