// swift-tools-version:5.9
// HorcruxConsoleKit: the platform-neutral half of the Horcrux Console iOS/iPadOS app (wire format, touch model, keys,
// gamepad, data saver, node API, H.264 framing). Everything here builds and tests on Linux too (`swift test` in a
// swift container), so the logic is checked without a Mac; Apple-only parts (VideoToolbox, Security, CryptoKit) sit
// behind `#if canImport(...)` and are tested on the iOS Simulator by the app's CI job.
import PackageDescription

let package = Package(
    name: "HorcruxConsoleKit",
    platforms: [.iOS(.v17), .tvOS(.v17), .macOS(.v14)],
    products: [
        .library(name: "HorcruxConsoleKit", targets: ["HorcruxConsoleKit"]),
    ],
    targets: [
        .target(name: "HorcruxConsoleKit"),
        .testTarget(
            name: "HorcruxConsoleKitTests",
            dependencies: ["HorcruxConsoleKit"],
            resources: [.copy("Fixtures")]
        ),
    ]
)
