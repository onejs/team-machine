// swift-tools-version: 6.2
import PackageDescription

let package = Package(
  name: "ProjectFolderHost",
  platforms: [.macOS(.v26)],
  targets: [.executableTarget(name: "ProjectFolderHost", path: ".", swiftSettings: [.swiftLanguageMode(.v5)])]
)
