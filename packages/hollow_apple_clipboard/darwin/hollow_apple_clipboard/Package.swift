// swift-tools-version: 5.9
import PackageDescription

let package = Package(
  name: "hollow_apple_clipboard",
  platforms: [
    .iOS("15.0"),
    .macOS("12.0"),
  ],
  products: [
    .library(name: "hollow-apple-clipboard", targets: ["hollow_apple_clipboard"])
  ],
  dependencies: [],
  targets: [
    .target(
      name: "hollow_apple_clipboard",
      dependencies: []
    )
  ]
)
