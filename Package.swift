// swift-tools-version: 6.0

import PackageDescription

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
            path: "Sources/QwenSkydive"
        )
    ]
)
