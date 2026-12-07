// swift-tools-version: 6.2
import PackageDescription

let package = Package(
  name: "ScreenShareHost",
  platforms: [.macOS(.v26)],
  targets: [.executableTarget(name: "ScreenShareHost", path: ".", swiftSettings: [.swiftLanguageMode(.v5)])]
)
