# Native updates

Team Machine uses One v3's signed iOS source updates. The launcher and manifest
compiler live in `packages/one-v3` in the framework checkout.

`gui/native-updates.ts` sets `https://ota.teammachine.sh` and the runtime version.
`app.config.ts` passes these to `native.app.updates`. The One v3 release builder
embeds the URL and runtime alongside the binary's update trust key when supplied with
`ONE_UPDATES_PUBLIC_KEY`, a base64-encoded Ed25519 public key.

The launcher chooses the newest complete compatible update before the app starts,
checks downloaded file hashes, and rolls back updates that fail before first
render. The app checks on launch and resume, downloads, asks once before
reloading, and exposes staged updates in Settings. Running commit metadata comes
from `manifest.metadata.gitCommit`. Release notes retain their existing chain.

## Production iOS signing

On `studio-64`, the private Ed25519 PEM lives at
`~/.config/team-machine/ota/ios-production.pem`. The Team Machine repository's
GitHub Actions secret `ONE_UPDATES_SIGNING_KEY_PEM` holds a copy.

For an App Store archive, set `ONE_UPDATES_PUBLIC_KEY` to the contents of
`~/.config/team-machine/ota/ios-production.pub.b64` on `studio-64`. For an
approved production update, set `ONE_UPDATES_SIGNING_KEY` to the private PEM path.

## Building and publishing updates

From `gui/`, run `bun scripts/ota-publish.ts` to build a signed source update
locally. Set `ONE_V3_ROOT` to a checkout of the One commit used for the iOS binary.
It defaults to `~/contrast`. A published update needs that checkout at `one-v3/` in this
repository, as in the release workflow: background scripts are named by their path. The local build creates a disposable signing
key and leaves the public key beside the update for verification. The dispatch-only
OTA workflow runs the same local build.

After cutting a compatible App Store or TestFlight baseline with the update
trust key, run `bun run ota:publish` for an approved release. The wrapper uploads
signed assets and release notes before promoting the manifest, then verifies the
bundle hash on the update host.

`gui/ota/worker.ts` serves static JSON at
`/<platform>/<runtimeVersion>/manifest.json`, relative `assets/<hash>` files, and
`/notes/<platform>/<runtimeVersion>/<commit>`. Missing manifests return 404,
which One treats as no update. The Deploy OTA host workflow manages
`ota.teammachine.sh` and the existing `workers.dev` hostname, which is embedded
in older builds. Both serve the same objects from the original R2 prefix, so
installed builds keep receiving updates for their runtime.

Publish only to a runtime whose TestFlight binary supports the update's native
surface and format. Native changes that break compatibility need a new runtime
and a fresh TestFlight binary before publishing.

On iOS, Clear local cache records the reset, clears the session snapshot and
composer drafts, and reloads the app runtime through `One.AppInfo.reload()`.
The next runtime deletes the registered and orphan Zero SQLite files and
sidecars before opening Zero. This reset works with updates disabled.

One rejects check, fetch, and reload in disabled builds, including debug and
release conformance builds with no update URL. It has no update `channel` or
`isEmergencyLaunch` fields; device logs report no channel and diagnostics omit
those unsupported fields. `getStaged` plus `addStagedListener` replace the former
pending-update hook. Release notes are application-owned, rather than a One API.
