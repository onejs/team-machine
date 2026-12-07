// swift-tools-version: 6.2
import PackageDescription

let package = Package(
  name: "PipPullHost",
  platforms: [.iOS(.v17)],
  targets: [.executableTarget(name: "PipPullHost", path: ".", swiftSettings: [.swiftLanguageMode(.v5)])]
)
