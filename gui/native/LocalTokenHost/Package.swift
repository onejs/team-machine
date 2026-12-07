// swift-tools-version: 6.2
import PackageDescription

let package = Package(
  name: "LocalTokenHost",
  platforms: [.iOS(.v17)],
  targets: [.executableTarget(name: "LocalTokenHost", path: ".", swiftSettings: [.swiftLanguageMode(.v5)])]
)
