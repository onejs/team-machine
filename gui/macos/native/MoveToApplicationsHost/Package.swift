// swift-tools-version: 6.2
import PackageDescription

let package = Package(
  name: "MoveToApplicationsHost",
  platforms: [.macOS(.v26)],
  targets: [.executableTarget(name: "MoveToApplicationsHost", path: ".", swiftSettings: [.swiftLanguageMode(.v5)])]
)
