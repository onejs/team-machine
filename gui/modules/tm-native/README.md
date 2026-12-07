# Native terminal

Renders the iOS terminal with the vendored `GhosttyKit.xcframework`, built from
pinned official Ghostty source by `gui/scripts/build-ghosttykit-ios.sh`. Ghostty
owns parsing, rendering, input, selection, and scrollback; the module feeds it
the raw PTY byte stream. `gui/vendor/ghostty/versions.env` owns the pinned
source revision and exact iOS Zig identity.

Android runs the bundled xterm document in One's native WebView. It consumes
the same PTY bytes and reports keyboard input and viewport changes through
the WebView bridge.
