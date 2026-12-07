// swift-tools-version: 6.2
import PackageDescription

let package = Package(
  name: "SupportStoreHost",
  platforms: [.iOS(.v17), .macOS(.v26)],
  targets: [.executableTarget(name: "SupportStoreHost", path: ".", swiftSettings: [.swiftLanguageMode(.v5)])]
)
