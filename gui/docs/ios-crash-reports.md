# TestFlight crash reports

When a tester taps **Share with Developer** after a TestFlight crash, Apple
stores a beta feedback crash submission and its full crash log in App Store
Connect. Team Machine can retrieve both with the existing App Store Connect API
key.

From `gui/`, download the newest submitted crash:

```sh
bun run crash:latest
```

The command prints the submission metadata and writes the crash log to a
mode-600 file under `/tmp`. The output includes the exact path.

List the newest 20 submissions without downloading their logs:

```sh
bun scripts/asc-crashes.ts --list
```

Download a specific submission from that list:

```sh
bun scripts/asc-crashes.ts --submission <submission-id> --out /tmp/team-machine-crash.ips
```

The script resolves the App Store Connect app from the
`<production-bundle-id>` bundle identifier, then uses:

1. `GET /v1/apps?filter[bundleId]=<production-bundle-id>`
2. `GET /v1/apps/{app-id}/betaFeedbackCrashSubmissions`
3. `GET /v1/betaFeedbackCrashSubmissions/{submission-id}/crashLog`

Authentication stays in `scripts/asc-api.ts`. It reads `APPLE_API_KEY` and
`APPLE_API_ISSUER` from the environment or a local `.env` file, then loads the
matching private key from
`~/.appstoreconnect/private_keys/AuthKey_<key-id>.p8`.

Crash submissions can contain tester comments and device metadata. Keep raw
logs in `/tmp` or another private location and do not commit them.

## Reading a report

Start with these fields:

- `Version` identifies the TestFlight build.
- `Date/Time` and `Launch Time` show whether this was a startup crash or a
  long-running session.
- `Exception Type`, `Termination Reason`, and `Triggered by Thread` classify
  the failure.
- The first application-owned frames under the crashed thread identify the
  component that was executing.
- `Binary Images` gives the UUIDs needed if a frame is not already
  symbolicated.

Apple normally returns TestFlight feedback logs with native symbols already
resolved. Preserve the build's archive and dSYM for any remaining addresses.

## Keep animated styles off the shadow tree

`react-native-reanimated` 4.3 crashes on iOS when an animation commits the
shadow tree on every frame while React commits at the same time. `gui/package.json`
sets the reanimated static flag `IOS_SYNCHRONOUSLY_UPDATE_UI_PROPS: true`, so
props on the synchronous list (`transform`, `opacity`, `borderRadius` and
colors) update the native view directly and never touch the shadow tree. Keep
that flag, and prefer those props in `useAnimatedStyle`: animating layout props
such as `height`, `width` or margins still commits the shadow tree. The flag is
compiled in, so changing it needs a new TestFlight build, not an OTA.
