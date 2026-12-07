# Native mobile alerts without Expo Notifications

Runtime64 replaces Expo Notifications with the local `TeamMachineAlerts` module
in the existing iOS pod. The app still uses its foreground alert chip, haptics
and subtle sound. Background strong alerts use Apple's notification center,
with the sender in the subtitle and `alert-strong.wav` as their sound.

The launch subscriber installs the native delegate before JavaScript starts.
It retains notification taps until `openMobileChat` confirms that Overview
consumed the exact session intent. Live events and mounted initial-response
reads share an in-flight map and a handled set; Fast Refresh replaces its
listener. Notifications from other consumers go to the preceding native
delegate. No remote push registration or notification keychain state is needed.

Only an undetermined permission may prompt, while foregrounded. Denied
permission skips background delivery. Authorized, provisional and ephemeral
permission allow delivery. The sound config plugin copies the existing WAV to
the main app bundle and adds it to Xcode's resource phase.

## Validation

RAN on the standard iPhone16/iOS27 simulator
`FEF077AF-9CC6-4443-9016-6CDBB8D9B76E`, with Team Machine Dev and a
fresh isolated dependency installation at source `d19b9275186bbf28c015980a6f698bcaa99cb02d`:

- Debug native build succeeded; app contains the named WAV at its bundle root.
- Source and app WAV SHA256 both equal
  `13873995d360e251e333ac2083f812b6128c462eff06b44cd76f92f56c394ea8`.
- Normal startup mounted live session rows with undetermined permission.
- The native permission dialog displayed; denying changed status to denied.
- A denied background strong alert returned no notification identifier.
- Enabling notifications in native Settings changed status to authorized.
- A background strong alert produced a native banner with title, sender
  subtitle and body. SpringBoard's ToneLibrary log names `alert-strong.wav`
  and records `completionType: playedToEnd`.
- Native swipe-to-open delivered a warm response, opened session `p57451`
  once, acknowledged it, and ignored the later duplicate callback.

- After terminating the DEV process, native swipe-to-open cold-launched it.
  The native queue already contained the response before the JS listener was
  installed. Concurrent initial/live callbacks shared the pending navigation;
  the exact chat was consumed once and acknowledged.

The assembled preimplementation review was performed by Luna. Typecheck,
app config/native-surface compatibility and the existing three mobile chat
intent tests passed. Temporary runtime probes are removed before landing.
Evidence is under [the native alerts evidence directory](evidence/2026-10-03-native-alerts/).

Native changes require a runtime64 TestFlight binary; the delivery and
availability record belongs in `plans/testflight-builds.md`.

RAN: the embedded Release simulator build succeeded from the same native/client
inputs now landed at `a6f7db901322179b90118e408003539d875c269d`. The
original artifact reports runtime64 with updates enabled. An isolated copy
with DEV identity and updates disabled cold-launched with Metro stopped,
remained alive and rendered live Zero session rows. Embedded Hermes bundle
SHA256: `e6d8ea70c99e2b6d24470ad5196d9c0de0d5355c8a8f3758427ab52cb68453cf`.
[Release screenshot](evidence/2026-10-03-native-alerts/release-startup.jpg) and
[AX tree](evidence/2026-10-03-native-alerts/release-tree.txt). This smoke ran
through the local throttled heavy gate; the existing TestFlight CI workflow
has no simulator smoke step.

TESTED: runtime64 TestFlight build119 is available to Internal testers. Run
37112722702 archived, exported, uploaded and attached successfully. Independent
ASC reads confirm VALID, IN_BETA_TESTING and Internal membership. The exported
IPA reports build119/runtime64 and the validated named WAV hash. See
[release notes](../../plans/testflight-builds.md#build-119) and
[ASC/artifact evidence](evidence/2026-10-03-native-alerts/build119-asc.json).
