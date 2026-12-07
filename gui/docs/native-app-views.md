# App native views

The terminal and screen share use One's Swift source host. The Swift
adapters in `native/` wrap the existing UIKit bodies with `UIViewRepresentable`.
The iOS JS wrappers import those Swift files. One generates prop declarations
and native dispatch during prebuild.

View callbacks carry typed arguments. Terminal and screen share refs call app
Swift modules with stable instance IDs. Weak maps find mounted UIKit views;
dismantling removes the entries and clears callbacks. Terminal commands wait
for the first native update before feeding initial session output. These views
have no React Native view managers or numeric React view tags.

The screen share package owns its UIKit view, RoyalVNC dependency and existing
keychain implementation. Credential calls use `ScreenShareCommands` alongside
keyboard and zoom commands. The gallery uses One's `MediaViewer`; the app no
longer ships a gallery native module.

Commit `Package.swift`, Swift sources and `.d.swift.ts` declarations. The
`.one-native-source.*` files are generated transport artifacts and stay ignored.
Give UIKit wrappers flex sizing so One fills the bounded viewport instead of
measuring the UIKit view's intrinsic height.

Reinstall local native packages after changing their contents. Bun's `file:`
packages can use hardlinks: edits propagate, but deleted source files can remain
in an installed package. Native builds use the installed copy, so confirm removed
managers are absent there before prebuilding. Follow the
[mobile validation guide](../../docs/mobile-dev-validation.md) for the DEV app
and dedicated simulator workflow.

`native-project.ts` adds the local `TeamMachineTerminal` pod and the host's
dependency on it. Its podspec lives in `modules/tm-native/ios` and compiles the
terminal body, input helpers and Ghostty framework. FluidSpeechHost uses
FluidAudio through its own Swift package and pod. CloudProxyHost and
LocalTokenHost build directly from their Swift sources.

The pod Swift package integration uses explicit module-map headers for static
pods with package dependencies. Their compatibility headers share a build
directory, so umbrella module maps would each claim the same directory.
