// swift-tools-version: 6.0
// SPDX-License-Identifier: AGPL-3.0-only
import PackageDescription

let package = Package(
    name: "PsycheSurface",
    platforms: [.macOS(.v14)],
    products: [
        // Only the library is shipped. The signed app around it belongs to the product.
        .library(name: "PsycheSurface", targets: ["PsycheSurface"])
    ],
    targets: [
        .target(name: "PsycheSurface"),
        // The two programs of the tests: the smallest host, and a form to read and operate.
        .executableTarget(name: "TestHost", dependencies: ["PsycheSurface"]),
        .executableTarget(name: "TestForm"),
        .testTarget(name: "PsycheSurfaceTests", dependencies: ["PsycheSurface"]),
    ]
)
