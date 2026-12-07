// swift-tools-version: 6.2
import PackageDescription

let package = Package(
  name: "TerminalHost",
  platforms: [.iOS(.v17)],
  targets: [.executableTarget(name: "TerminalHost", path: ".", swiftSettings: [.swiftLanguageMode(.v5)])]
)
