// swift-tools-version: 6.0

import Foundation
import PackageDescription

// Embed an Info.plist into the executable so macOS can show the microphone
// and speech-recognition prompts (a bare SwiftPM binary has no bundle
// metadata and the privacy checks abort without usage strings).
let plistPath = URL(fileURLWithPath: #filePath)
    .deletingLastPathComponent()
    .appendingPathComponent("Resources/Info.plist")
    .path

let package = Package(
    name: "qwen-skydive",
    platforms: [
        .macOS(.v15)
    ],
    products: [
        .executable(
            name: "qwen-skydive",
            targets: ["qwen-skydive"]
        )
    ],
    targets: [
        .executableTarget(
            name: "qwen-skydive",
            path: "Sources/QwenSkydive",
            linkerSettings: [
                .unsafeFlags([
                    "-Xlinker", "-sectcreate",
                    "-Xlinker", "__TEXT",
                    "-Xlinker", "__info_plist",
                    "-Xlinker", plistPath,
                ])
            ]
        )
    ]
)
