# macOS app

The Mac app runs the shared chats interface on the One v3 AppKit host. Its
route files live in `gui/macos/app`. Shared imports resolve the `.macos`
file first, followed by the plain file.

## Build and run

Install the frozen dependencies in `gui`. Prepare the native Skia artifacts
with the native host setup in the One v3 source checkout, then build from
`gui/macos`.

```sh
bun run build:v3 --contrast /path/to/contrast --out /path/to/output
```

Use the Contrast checkout containing the combined One v3 Mac host.
The command produces `Team Machine v3.app` and `Team Machine v3.zip`. The
bundle identifier `dev.teammachine.one-v3` gives the app its own preferences.
The app requires Apple silicon and macOS 26 or later.

For live edits, run `bun run dev` in `gui`. The browser and the Mac app use
the same port. The first request from a Mac app starts its compiler. From
`gui/macos`, point the local dev host at that server:

```sh
bun run build:v3 --contrast /path/to/contrast --out /path/to/output --dev-server http://127.0.0.1:4280
```

This produces `Team Machine Dev.app`. Opening it loads the current bundle from
the server. To use demo data, start the server with `VITE_TM_FIXTURE_ONLY=1`
and `ONE_PUBLIC_TM_DEMO=1`.

Launch a test instance from a Team Machine session with
`bun scripts/dev/launch-test-app.ts "/path/to/output/Team Machine v3.app" --peach-app-home "$scratch/app-home"`.
Give each test its own app-home directory under its task scratch and keep the
signed bundle identity. Use the app's own window and PID for captures and
accessibility actions. See [Computer use](../../docs/computer-use.md).

To drag, scroll, select or copy in that window without focusing it, add
`--env ONE_TEST_INPUT=$TMPDIR/<task>.sock` to the launch and drive it with
`bun scripts/dev/mac-input.ts select|tap|send <socket> ...`; cua-driver has no
background drag. Keep `--stdout`/`--stderr` files on the startup disk, or the
launch fails with -10810.

At launch, the app reads the existing local daemon credential or the configured
desktop pairing from the Team Machine state directory. Edits to the connection
in Settings use the v3 app's preferences. Fixture builds keep connection settings
in memory and skip the local daemon and preferences reads.

The build caches the pinned GhosttyKit and RoyalVNC libraries in its output
directory. It uses Team Machine's GhosttyKit Zig toolchain and the macOS 26
Command Line Tools SDK for GhosttyKit, and SwiftPM for RoyalVNC.
`--native-dependencies <directory>` shares another build's `native-dependencies` folder and builds what it lacks.
The same React terminal and screen-sharing components call One Swift on both
platforms. The Mac build resolves those calls to the AppKit packages in
`gui/macos/native`. iPhone builds continue to use the UIKit packages in `gui/native`.

To enable screen-sharing credentials, build with `--signing-identity <identity>`
and `--provisioning-profile <path>` for a macOS profile that authorizes
`dev.teammachine.one-v3`. The app keeps remote logins in the data protection
Keychain, gated by device-owner authentication. The default ad-hoc signature
is suitable for local development and fixture checks.

Use `--package-only` with the version, build number and Sparkle feed URL to
create a Developer ID-signed DMG in `release/<build-number>`. Pass the
`tm-macos-arm64` release artifact from the same commit as `--daemon-binary`.
The build signs the helper before sealing the app, so the notarized DMG
and the Sparkle archive carry the same binary. Notarize the DMG and sign
the Sparkle appcast with your own Developer ID and Sparkle keys.

The direct download starts its local service on launch and adds `tm` to
`~/.local/bin` when that command is available. The service keeps running
after the app quits and picks up the new binary when the updated app opens.

## Native walkthrough

Build with `--fixture` to embed synthetic demo data and give the test app a
separate identifier. Run from the repository root on a logged-in Mac with
CuaDriver Accessibility and Screen Recording grants and `ffmpeg`.

```sh
bun run --cwd gui/macos build:v3 --fixture --contrast "$contrast" --out "$build"
bun gui/scripts/mac-v3-walk.ts "$build/Team Machine QA.app" "$contrast" "$walk"
```

Use a new output directory on the startup disk: launchd and CuaDriver cannot
write to an external volume. `--appearance dark` or `light` sets the app's
appearance. The runner launches an isolated app in the
background and saves window screenshots, accessibility snapshots, app output,
native frame timings, repeated navigation memory samples and a native-resolution
MP4 of the fixture's windows. The video intervals measure updates delivered to
ScreenCaptureKit.
Resizing uses stepped geometry to leave keyboard focus and the pointer alone.

## Window appearance

> Mac should look way better. See how nicely Liquid Glass is shed here - we need this. And not having 3 different backgorund colors. And everything visually perfectly aligning perfect gap usage etc etc

Use the AppKit window material as the ground of the workspace, Settings and
detached windows. The sidebar sits straight on that ground with no vertical
divider. Sidebar content scrolls under its section tabs behind a hard scroll
edge, so row titles never read through the tab icons. The detail is an opaque
surface flush to the top, right and bottom edges (`interface/tm/workspace/WorkspaceSurface.tsx`). Web and Linux use
the same flush detail surface beside a flat sidebar ground with no divider.
Keep the native traffic lights and toolbar controls on their shared centre line
in the full-height window.

Use native Liquid Glass for floating controls, the Chats search field and the
composer. Set the window title and subtitle in the unified toolbar beside Back
and Forward. Keep the Feed filter in the same header band. Let Tasks fill the
content width and show a second pane when there is room for both. Keep the
composer chips inside the composer and set the composer 12 points above the
bottom edge.

Use 4-point spacing increments. Centre the transcript and composer on the same
axis. Inset the message cards 24 points, and their text and metadata another
12 points. Inset the composer 12 points from that same column. Use a 28-point
pitch in Chats, with the same label inset for rows at the same outline level.

Review the active workspace, Chats, Settings and a detached terminal against
the reference at 2× with colourful wallpaper behind each window. Measure the
background planes, card and composer edges, metadata insets and vertical gaps.
