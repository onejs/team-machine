// swift-tools-version: 6.2
import PackageDescription

let package = Package(
  name: "TeamMachineIOSPackages",
  platforms: [.iOS(.v18)],
  // keep ghostty's wuffs and fluidaudio's rust unwind data out of the one executable.
  products: [.library(name: "TeamMachineIOSPackages", type: .dynamic, targets: ["TeamMachineTerminal"])],
  dependencies: [
    .package(url: "https://github.com/FluidInference/FluidAudio.git", exact: "0.18.2"),
    .package(url: "https://github.com/royalapplications/royalvnc.git", revision: "92d4427c73817d8f849bb289ff190aa4b40c44ea"),
  ],
  targets: [
    .target(
      name: "TeamMachineTerminal",
      dependencies: [
        .product(name: "FluidAudio", package: "FluidAudio"),
        .product(name: "RoyalVNCKit", package: "royalvnc"),
        "GhosttyKit",
      ],
      path: "Terminal",
      exclude: ["TeamMachineTerminal.podspec"],
      swiftSettings: [.swiftLanguageMode(.v5)]
    ),
    .binaryTarget(name: "GhosttyKit", path: "GhosttyKit.xcframework"),
  ]
)
