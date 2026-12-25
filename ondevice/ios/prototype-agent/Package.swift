// swift-tools-version: 6.3
import PackageDescription

// The prototype agent's UIKit-free core and its unit tests, on the Mac. The injected dylib, this core
// with the UIKit half and Loader.c, is one module scripts/ondevice-build.sh builds with swiftc.
let package = Package(
    name: "AutoMobilePrototypeAgent",
    platforms: [.iOS(.v17), .macOS(.v15)],
    targets: [
        .target(name: "AutoMobilePrototypeAgentCore", swiftSettings: [.swiftLanguageMode(.v6)]),
        .testTarget(
            name: "AutoMobilePrototypeAgentCoreTests",
            dependencies: ["AutoMobilePrototypeAgentCore"],
            swiftSettings: [.swiftLanguageMode(.v6)]
        ),
    ]
)
