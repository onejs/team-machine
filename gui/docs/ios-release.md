# iOS release → TestFlight (proven 2026-06-10, build 1.0.0 (1))

The local release lane exists for emergency/manual validation only. A release
is intentional: publishing a version through `release.yml` uploads the
TestFlight build alongside the binaries and the Mac app, through the same
xcodebuild / ASC API flow. Test unreleased work on the Dev app instead. App Store Connect record:
**Team Machine**, apple id `6778793243`, bundle `<production-bundle-id>`, team
Tamagui LLC (`399WY8X9HY`), SKU `team-machine-ios`.

## One v3

The **One v3 TestFlight** workflow uses release Xcode 27.2 (27B52). It builds the
One commit in `.github/one-v3-sha` with the latest uploaded build number plus one.
A manual dispatch can name either; leave **Upload** off to produce only the
archive and signed IPA as workflow artifacts. The workflow uses the existing Apple credentials
and a `ONE_V3_SOURCE_TOKEN` with read access to the private One v3 and Skia
repositories.

To build from `gui` on a Mac, set `ONE_V3_ROOT` to the installed One v3 source
checkout and install the pinned Zig toolchain with
`bash scripts/ghosttykit-zig.sh install`. The simulator and device commands
both build the app's Swift packages for the selected SDK.
The simulator build prepares its pinned native Skia archive itself, fetching it
from the fleet cache when another Mac already built it.

```sh
bun run ios:build:v3 --out dist/ios
```

This builds the production app identity for the simulator, with the
`team-machine://` scheme and the App Store bundle ID. Add `--dev` to build
Team Machine Dev with `team-machine-dev://` and the separate Dev bundle ID.
Each build also accepts its legacy pairing links during the transition.
For JS iteration, add `--dev-server <url>` to a `--dev` build to load JS
from `bun run ios:serve:v3` instead of compiling it in (see
[simulator validation](../../docs/mobile-dev-validation.md#iterate-on-js-without-a-native-build)).

For export or upload, set `APPLE_API_KEY_FILE`, `APPLE_API_KEY` and
`APPLE_API_ISSUER` to the App Store Connect Admin team key.

```sh
export DEVELOPER_DIR=/Applications/Xcode-27.2.0.app/Contents/Developer
xcodebuild -version
bun run ios:release:v3 --team-id 399WY8X9HY --build-number <number> --export-only
```

Check that the build version is `27B52` before archiving.
Use `--archive-only` to prepare the archive without Apple credentials. Use
`--upload` to send an internal-only build to TestFlight. The same command
keeps the archive, dSYM and JavaScript source map under `dist/ios`.

## Direct iPhone installation

Use a paired, unlocked iPhone with Developer Mode enabled and a local signing
identity covered by a Tamagui LLC provisioning profile that includes the phone.
A team wildcard development profile covers the separate Team Machine v3 bundle.

```sh
bun run ios:release:v3 --out dist/ios --build-number 1 \
  --install-device <iPhone-UDID> --provisioning-profile <profile.mobileprovision>
```

The command builds a standalone production app, signs it, installs it under
`dev.tamagui.agentbus.v3`, and opens it. On first launch, the app copies the
stable app's saved pairing and encryption keys into its own Keychain group.
Debug and verify builds on iOS Simulator before installing on the phone.
Run physical installs from the Mac that hosts the updater. Manual and scheduled
installs share one device window and leave two minutes between attempts.

For continuous delivery from the fast-track Contrast showcase branch (`tm-showcase`,
which auto-merges Contrast `main` cleanly and accepts direct fast-track fixes without
waiting on the land queue) and Team Machine `main`, run the following once on the Mac
paired with the destination phone. Use a persistent state directory on the build volume:

```sh
bun --no-env-file scripts/ios-v3-watch.ts --install-agent \
  --state-dir <build-volume-directory> --framework-repo <Contrast-checkout> \
  --framework-branch tm-showcase --app-repo <Team-Machine-checkout> \
  --device <iPhone-UDID> --profile <profile.mobileprovision>
```

The LaunchAgent checks for revisions every ten seconds and starts preparing each
new revision as soon as it observes it. It reuses dependencies when the install
inputs are unchanged. Native builds reserve eight cores and JS-only builds
reserve two. Every update installs a compiled V3 `.app` directly once the phone is
reachable and unlocked. Revisions that arrive during a build are picked up on
the next check.

The updater installs only when a path changed since the last installed pair can
reach the iOS app (`scripts/ios-v3-phone-paths.ts`). Other changes are recorded as
seen and logged as `Skipped phone build ...`; a build logs `Phone build for ...`
with the paths that caused it. Anything the rules do not recognize builds. To force
a build, put `[phone-build]` in a commit subject or a `Phone-Build: now` trailer line.

Installs are at least 20 minutes apart, because each one restarts the app on the phone.
Each slot gets one build, started eight minutes before it opens. Later pushes ride the
next one.

The state directory contains the source pair and latest build log. The updater log lives in
`~/Library/Application Support/Team Machine/iphone-v3-updater/updates.log`.
Stop the agent with
`launchctl bootout gui/$(id -u)/dev.tamagui.agentbus.v3.updater`.

## CI runner and signing

The One v3 TestFlight workflow defaults to ci-64 (`m1max`). Set
`TM_V3_TESTFLIGHT_RUNNER` to select another runner with Xcode installed at the
same path. The workflow
uses the App Store Connect secrets `APPLE_API_KEY`, `APPLE_API_ISSUER`, and
`APPLE_AUTH_KEY_P8` for signing.
