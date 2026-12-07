// swift-tools-version: 6.2
import PackageDescription

let package = Package(
  name: "FluidSpeechHost",
  platforms: [.iOS(.v17)],
  dependencies: [.package(url: "https://github.com/FluidInference/FluidAudio.git", exact: "0.18.2")],
  targets: [.executableTarget(
    name: "FluidSpeechHost",
    dependencies: [.product(name: "FluidAudio", package: "FluidAudio")],
    path: ".",
    swiftSettings: [.swiftLanguageMode(.v5)]
  )]
)
