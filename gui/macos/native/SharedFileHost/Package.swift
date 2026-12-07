// swift-tools-version: 6.2
import PackageDescription

let package = Package(
  name: "SharedFileHost",
  platforms: [.macOS(.v26)],
  targets: [.executableTarget(name: "SharedFileHost", path: ".", swiftSettings: [.swiftLanguageMode(.v5)])]
)
