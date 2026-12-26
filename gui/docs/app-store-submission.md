# App Store Submission Kit

Ready-to-paste metadata, review answers, and pre-submission checklist for **Team Machine** on iOS (App Store Connect ID `6778793243`, bundle `dev.tamagui.agentbus`, team Tamagui LLC `399WY8X9HY`, SKU `team-machine-ios`).

## 1. Cut a fresh App Store build

Select a universal iPhone and iPad build from `main` with the native onboarding flow, Demo Mode, cleaned `Info.plist` usage descriptions and `PrivacyInfo.xcprivacy`. Take the build number from App Store Connect (the next one after the latest uploaded build), never from `app.config.ts`.

- Workflow: **GitHub Actions -> One v3 TestFlight** (`.github/workflows/one-v3-testflight.yml`) with `upload: true`. It needs the `ONE_V3_SOURCE_TOKEN` secret.
- Local (a builder Mac with the App Store Connect key in `~/.appstoreconnect/private_keys` and `APPLE_API_KEY`, `APPLE_API_ISSUER`, `APPLE_API_KEY_FILE` set):
  ```sh
  DEVELOPER_DIR=/Applications/Xcode-27.2.0.app/Contents/Developer ONE_V3_ROOT=<contrast checkout> bun run ios:release:v3 --team-id 399WY8X9HY --build-number <next> --upload --app-store
  ```
  Confirm `xcodebuild -version` reports build `27B52` under that developer directory. Xcode 27.2 ships iOS SDK `24B8118`. Builds from Contrast before `5df63603e7` also carry an automatic `NSUserTrackingUsageDescription`, which App Store Connect treats as tracking; delete that key from the archive's app `Info.plist` before exporting them.
  Without `--app-store` the build is TestFlight internal-only and cannot be attached to an App Store version. The release first runs the phone chat motion guard (`scripts/test-phone-chat.ts`); when an approved chat layout change moves a row, refresh `tests/phoneChat.motion.json` from measured traces.
- App Store builds have no OTA update runtime, so in-app reloads (Explore Demo, Exit Demo, Restart) go through `One.AppInfo.reload`.
- Export compliance: `ITSAppUsesNonExemptEncryption` is set to `false` in `gui/app.config.ts` (`usesNonExemptEncryption: false`).
- Privacy manifest: `gui/assets/PrivacyInfo.xcprivacy` is bundled into the `.app` via `ios.resources`, declaring `NSPrivacyTracking = false`, `NSPrivacyCollectedDataTypes = []`, and required-reason APIs (`UserDefaults`, `SystemBootTime`, `FileTimestamp`, `DiskSpace`).
- App icon: `gui/assets/icon.png` is `1024x1024`, 24-bit RGB, no alpha channel.

## 2. Store Listing Copy

- **What's New**: write it in `gui/whats-new.txt`, one `- ` line per item, before the build. The app shows the same lines after an update.

- **App Name** (30 chars max):
  `Team Machine`
- **Subtitle** (30 chars max, 29 used):
  `Run AI agents across your Macs`
- **Primary Category**: `Developer Tools`
- **Secondary Category**: `Productivity`
- **Support URL**: `https://teammachine.sh/troubleshooting`
- **Marketing URL**: `https://teammachine.sh`
- **Privacy Policy URL**: `https://teammachine.sh/privacy`
- **Copyright**: `2026 Tamagui LLC`

### Promotional Text (170 chars max, 151 used)

> Orchestrate Claude Code, Codex, and Gemini across your Macs and Linux builders. Review live diffs, manage bounded worker slots, and approve decisions from iPhone.

### Description

```text
Team Machine puts your fleet of AI coding agents in your pocket. Connect to the open-source Team Machine daemon running on your computer and supervise Claude Code, Codex, Gemini, and other CLI agents across multiple machines and accounts from one native iOS app.

MULTI-MACHINE & MULTI-ACCOUNT ORCHESTRATION
See every active coding session across your laptops, desktops, and remote Linux builders in one live overview. Track status, branch, model, account, and active time at a glance, then jump into any session to send instructions or answer questions.

SLOTS & LANES
Keep large projects moving without constant babysitting. Group tasks into lanes staffed by bounded worker slots so agents pick up queued work automatically without overwhelming your machines or interrupting you for every step.

LIVE CODE DIFFS & ATTRIBUTION
Inspect the exact files and diffs changed by each session right from your phone. Switch between changes from the current chat, recent commits, and repository files without opening a laptop.

SHARES & DECISIONS
When an agent captures screenshots, previews, or hits a decision that needs your call, review the visual share and reply directly from iOS.

BUILT FOR SPEED AND PRIVACY
- Native iOS interface with interactive terminal, live diffs, and voice dictation.
- Direct connections over local Wi-Fi, Tailscale, Cloudflare Tunnel, or optional end-to-end encrypted Cloud Sync.
- Credentials stay in your iOS Keychain; no third-party analytics or tracking.
- Try interactive Demo Mode right inside the app before pairing a computer.

COMPANION DAEMON
Team Machine pairs with the free, open-source `tm` daemon on macOS and Linux (install guide at teammachine.sh). No subscription or cloud account is required.
```

### Keywords (100 chars max, 96 used)

```text
coding agent,claude code,codex,gemini,developer,terminal,git diff,ai coding,ssh,devops,automation
```

## 3. App Privacy (Nutrition Labels)

- **Do you or your third-party partners collect data from this app?**: **No, we do not collect data from this app** (all session data stays between the user's phone and their own self-hosted daemon; no tracking SDKs; `NSPrivacyCollectedDataTypes` is empty).
- Apple's optional OS-level Crash Reports and Diagnostics are handled by Apple under iOS system settings and do not require declaring developer data collection.

## 4. App Review Information

- **Sign-in required**: **No** (unchecked).
- **Review Notes** (paste into App Store Connect -> App Review Information -> Notes):

```text
Team Machine is a native iOS companion client for the open-source Team Machine daemon (`tm`) that developers run on their own Mac or Linux machines to monitor CLI coding agents (Claude Code, Codex, Gemini).

HOW TO TEST IN DEMO MODE
1. Launch the app. The onboarding flow appears automatically on an unpaired device.
2. Tap "Continue" on the welcome screen.
3. On the "Connect your computer" slide, tap "Explore Demo".
4. The app relaunches into Demo Mode: the full app with sample machines, sessions, worker slots, shares, tasks and commits. Open any chat, the Feed, Dashboard, Tasks and Code tabs, or Settings from the menu. Tap "Exit" in the Demo Workspace banner to return to onboarding.

NETWORKING & PERMISSIONS:
- Local Network & ATS (NSAllowsArbitraryLoads): Users connect directly over HTTP to their own self-hosted daemon on private local networks (192.168.x.x / .local) or private Tailscale tailnets (100.x.x.x) where public CA certificates are not issued.
- Camera: Used only when the user taps "Scan QR Code" to pair with their computer.
- Face ID: Used only to unlock saved local Mac credentials before opening an optional remote screen view.
- Microphone & Speech Recognition: Used only when the user explicitly triggers voice dictation into a session composer.
- Photo Library: Used only when the user attaches an image to a session message or saves shared media.

No account creation, login wall, or external subscription is required to use the app.
```

## 5. App Store Screenshots and Header (6.9" iPhone 1320x2868, Mac 2880x1800, header 3840x1646, search 3840x2560)

Each set is one panorama split into consecutive panels so it reads continuously when swiping: near-black ground with slight per-channel color noise, the launch film's blue, violet and teal light ribbons, and one huge sentence in Ribel Noise (OFL, from resourceboy.com) running across the panels, each fragment readable on its own, with no subtitles. Devices bridging each seam carry the composition across panels. Only real app captures go in; no external purchase mentions.

`bun scripts/appstore/render-promo-3d.ts --panorama all --sources <dir> --out <dir> --font <ttf> [--font-weight <n>]` writes `iphone-01..04.png`, `mac-01..04.png` (24-bit RGB, no alpha, exact sizes) and a `store-preview.png` laid out like the product page for review. Headline fonts stay out of the repo; pass the file with `--font`. `--panorama header` writes the iOS 27 creative assets in the same style: `header.png` (product page header, 21:9) and `search.png` (search results, 3:2), with key art inside Apple's art safe areas. `all` renders every set, and the preview then shows the header above the screenshots. Layout, copy and crops live in the script's `IPHONE`, `MAC`, `HEADER` and `SEARCH` specs. Creative assets are optional and upload under the version's Product Page Information, Header and Search Results tab.

Sources are the launch-film stills, kept ready-named with the Ribel Noise TTF on pro-64 under `/Volumes/CI/.scratch/t-mx81d8r3-appstore/{sources,fonts}` (plus `gui/docs-app/hero/mac-glass-bg.webp` from the repo), copied into the sources dir under these names:

- `iphone-overview.png`, `iphone-chat.png`, `iphone-share.png`, `iphone-info.png`, `iphone-stream.png`, `iphone-code.png`: `iphone-s341300/` `overview-expanded`, `cue`, `pip-expanded`, `info-metadata`, `pip-retake-prep`, `current-screen` (1206x2622).
- `mac-split-display.png`, `mac-dashboard-display.png`, `mac-stream-display.png`: `mac/` `air-chat-frame-34`, `dashboard-live-12`, `clean-stream-34` (display captures; the script crops the window).
- `mac-chats-window.png`: `mac/pro64-dark.png` with the mouse pointer painted out.

Capture the 6.9-inch iPhone set on an iPhone 17 Pro Max simulator and [at least one 13-inch iPad screenshot](https://developer.apple.com/help/app-store-connect/reference/app-information/screenshot-specifications) on an iPad Pro simulator. Use a compiled Dev build with `ONE_PUBLIC_TM_DEMO=1` (no Demo Workspace banner) and `xcrun simctl status_bar <udid> override --time 9:41 --batteryState charged --batteryLevel 100`.

## 6. Pricing & Release Decisions (Owner Only)

- Confirm pricing tier in App Store Connect (paid upfront vs free).
- Confirm Age Rating questionnaire (all None / 4+ developer tool).
