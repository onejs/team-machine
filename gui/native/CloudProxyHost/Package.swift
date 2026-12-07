// swift-tools-version: 6.2
import PackageDescription

let package = Package(
  name: "CloudProxyHost",
  platforms: [.iOS(.v17)],
  targets: [.executableTarget(name: "CloudProxyHost", path: ".", swiftSettings: [.swiftLanguageMode(.v5)])]
)
