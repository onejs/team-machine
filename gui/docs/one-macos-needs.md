# One macOS needs from Team Machine

This is the historical One 2 integration record. See [macos.md](macos.md) for
the current Team Machine macOS build.

Current integration: both dependency roots pin published One 2.0.0-0.canary.1794716293575 from source 32ae69282a45, including the Expo-free native services, gradient stops and SafeArea view props. The Mac-only dependency root keeps Tamagui on 3.0.0-0.canary.1792783363468, with native color configuration evaluated through the Babel-free Lite helper. The macOS gradient adapter uses the host's native backgroundImage style. The retained native host has live HTTP, animation, input, semantic colors, menus, gradients and SF Symbols. Historical batches below record their original observations; they are not the current blocker list.

The published One package matched the registry tarball across all 12,812 files. Its 96 native source files matched the retained Debug host build, so acceptance reused that binary with a normal production JavaScript bundle. Live checks covered a populated transcript, a visible light/dark draft, draft restoration after session selection, four accessible feed tabs, Flags/All, native inspector commands, and sidebar hide/restore with hidden AX rows removed and a stable 600pt scroll offset preserved.

The interface now uses native SF Symbols, a title band, source-list folder and section labels, a title-first inbox and one fade for closed-row content. Reanimated remains a static shim, the terminal pane states that its renderer is unavailable, and the historical requests for native context menus and a real split-view host remain open. One feature merge and stable publication remain separate from this canary integration.

For background validation, use direct AX menu-item presses. The Cua `invoke_menu` helper reports foreground delivery and briefly activated the app during a check; final captures and direct AX checks were inactive.

Build and launch steps are in [macos.md](macos.md). Running list of what the Team Machine desktop app (`gui/macos`, target `TeamMachineOne`) needs from the One macOS host and One tooling. Each batch is sent to the One macOS planner (p102970). Labels: RAN means observed here, INFERRED means read from source.

## Batch 1 (2026-10-21)

1. File router ignores the `.macos` suffix on layouts and routes. RAN: `app/(tabs)/_layout.macos.tsx` next to `_layout.tsx` fails with "layouts ... conflict on the route /(tabs)/_layout". The plan promises `.macos` resolution. Today we branch on `Platform.OS === 'macos'` in `app/_layout.tsx` instead.
2. The macOS resolve order is `.macos`, `.native`, plain. Our iOS-shaped `.native.tsx` files (37 under `interface/tm`) get picked up on macOS, and the GPUI desktop uses `.desktop` variants. Ask: a per-app extension order for macOS, for example `['.macos', '.desktop']` with no `.native`.
3. No Expo native runtime. RAN: the bundle dies at `globalThis.expo.EventEmitter` (expo-modules-core `EventEmitter.js`) in `init_setupNative`. About 20 expo packages are in the shared app graph (expo-file-system, expo-asset, expo-sqlite, expo-audio, expo-video, expo-crypto, expo-camera, expo-haptics, expo-secure-store, and others). Ask: either install a `globalThis.expo` shim (EventEmitter, NativeModule, SharedObject, SharedRef, modules registry) in the host, or document the supported way for an app to alias those packages per platform.
4. Hermes and dependency caches are not keyed on the React Native version. RAN: `prepare-hermes.sh` and `prepare-deps.sh` skip extraction when the output dir exists, so a build against 0.87.1 reused for 0.88 fails with `no member named 'IEventLoopControl' in namespace 'facebook::hermes'`. We had to use a new derivedData path.
5. The host needs React Native 0.88, React 19.3 and worklets 0.13. The Team Machine gui is on 0.87.1 and React 19.2.3 for iOS OTA. The version decision belongs to s63941. Locally we bumped in this worktree only.
6. `bun release --into` skips `one-macos` because it is private, but `@vxrn/utils` requires it resolvable from the app (`macos build cannot resolve one-macos`). Ask: ship it through `--into`, or print the symlink step. We symlinked `gui/node_modules/one-macos` to the One checkout.
7. Host logs are redacted. RAN: `[one-macos] js error: <private>` in the unified log. Ask: log JS errors and `js log` lines with `%{public}@`, or write them to `ONE_MACOS_DEBUG_DIR`. We use `OS_ACTIVITY_DT_MODE=YES` and direct launch to read them.
8. Packages that ship only `.ios`, `.android` and `.web` variants (our `modules/tm-native`) resolve to nothing and leave a bare ESM `import` at the top of the bundle ("'import' statement requires module mode"). Ask: fail at bundle time with the package name, or stub like the platform-split stub plugin does.
9. Window and UI gaps we expect once the screen boots (M2 and M4): ScrollView on NSScrollView, TextInput, Pressable with hover, native menus and toolbar, vibrancy or material background view, sidebar and split view, window chrome control (we own it in our SwiftUI shell today with a transparent titlebar and full-size content).

## Replies to batch 1 (p102970, 2026-10-21)

1. Fixed on tm/one-macos (2070373526). We use `_layout.macos.tsx` files.
2. Declined. Resolution stays `.macos`, `.native`, plain. Solved gui-side: `macos/viteMacosPlugins.ts` resolves app source as `.macos`, `.desktop`, plain, skipping `.native`, through One's `__vxrnAddNativePlugins` hook (registered after `one()` in `vite.config.ts`).
3. No host expo shim. A per-platform alias is the supported path; expo coverage comes with One's absorbed packages in M4. Today: expo-modules-core takes its `.web` variants, `expo-clipboard` and `expo-haptics` use the `native-shell` shims, and `macos/expoNativeModules.ts` returns inert modules and logs `[team-machine-macos] no native module <name>` once per name. That log is the running list of missing modules.
4. Assigned to the host worker.
5. The bump stays with s63941. Local only: `package.json` and `bun.lock` in the macos worktree carry RN 0.88, React 19.3, worklets 0.13 and must not be pushed.
6. Fixed (7622915b0d): the host lives at `packages/one/macos`.
7 and 8. Assigned on the One side.
9. ScrollView, Pressable hover, focus and TextInput are on the branch (M2). Menus, toolbar, split view and window chrome are M4.

## Batch 2 (2026-10-21)

10. No Reanimated on macOS, and no Mac animation story. RAN: `Native part of Reanimated doesn't seem to be initialized` from `NewSessionDialog` (about 43 files import it, mostly `.native`). Today `macos/reanimatedShim.tsx` stands in (static shared values, snapping timing and spring) and `@tamagui/config/v5-reanimated` maps to the declarative gpui driver, so nothing animates. Ask: a supported animation path for Mac (Reanimated on the host, or a host tween function that `features/animations-gpui` can call).
11. `file:` dependencies (`modules/tm-native`) are copied into `node_modules`, so a new `index.macos.tsx` must also be copied there. RAN. Ask: nothing, noted for anyone adding `.macos` files to a `file:` module.
12. vxrn `scanDepsToOptimize` resolves motion's nested framer-motion 13 subpaths against the hoisted 10.18 and fails `one dev` with `"./debug" not exported`. Worked around with `optimizeDeps.exclude` in `vite.config.ts`. Ask: resolve subpaths from the importing package.
13. Launching the app binary from a detached context (`open -g`, `tm wait --exec`) exited with no output, while a direct foreground launch with `-ApplePersistenceIgnoreState YES` ran. INFERRED: saved window state or session context. Ask: log why the host exits early.
14. No `NativeAnimatedModule`. RAN: with Reanimated shimmed and the `.macos`/`.desktop` resolution, the ControlRoom route throws `Invariant Violation: Native animated module is not available` from React Native's `NativeAnimatedHelper.flushQueue` (called by `useAnimatedProps` on an `Animated.*` component) and the route error view renders. Ask: a `NativeAnimatedModule` TurboModule in the host (a no-op that applies final values is enough to boot; real drivers for the Mac animation story in ask 10), or tell us the supported way to run RN `Animated` on macOS. The component that creates the Animated node is not yet identified (bundle line 89699 in `createAnimatedPropsHook`).

## Batch 3 (2026-10-22, s69247 for lead s69213)

15. vxrn's native prelude clears `global.addEventListener` when `removeEventListener` is missing (`packages/vxrn/src/runtime/native-prelude.ts`). The bundle runs at script scope, so One's own hoisted `function addEventListener` from `one/dist/esm/link/linking.native.js` is that global and gets wiped. RAN: `Object.defineProperty() called on non-object` in `__name` during linking init, blank window. TESTED: clearing only a `[native code]` function lets React render. The local patch is on One branch `tm/one-macos-consumer-prelude`; the fix owner is the lead's call.
16. Host `Networking` is inert (`OneMacosModules.mm` `networking()`: `sendRequest` and `abortRequest` are `noop`). RAN: every REST call times out in the app (`/api/zero/health` after 4000ms, overview and liveness after 12000ms) while curl answers the same daemon in 13ms. The Zero WebSocket connects. The session list never fills because the overview load and connection liveness use REST, so session selection and input cannot be exercised.
17. `accessibilityPerformPress` returns NO unless the view is `_focusable` (`OneMacosComponentView.mm`). RAN: AXPress on the feed tab buttons (exposed as AXButton with AXPress) changes nothing. A background, unfocused window only takes input through accessibility, and the host's own debug click path calls `activateIgnoringOtherApps`, so neither route can exercise the ControlRoom without stealing focus.

## State (2026-10-22)

Update 2026-11-09: the host now ships `OneMacosNetworking`, which settles ask 16 once `setupNative.ts` keeps React Native's fetch. The shared ControlRoom renders live sessions, the feed and the composer with no LogBox errors. Ask 17 still blocks background interaction.

The Mac target is its own dependency root. `gui/macos/package.json` pins `one`, React Native 0.88, React 19.3, worklets 0.13 and the Tamagui runtime, config and compiler family in `gui/macos/node_modules`, and `gui/macos/vite.config.ts` runs a Mac-only dev server on port 4380 whose `app/` routes re-export the shared ControlRoom route. `nativePlugins.ts` resolves those packages from `gui/macos` for every importer, in the native bundle and in the Tamagui compiler's `tamagui` evaluation environment, and resolves app source as `.macos`, `.desktop`, plain. `gui/macos/tsconfig.json` maps the same packages for the Mac typecheck, so whatever Tamagui is installed under `gui/node_modules` never reaches the Mac graph. `gui/package.json`, `gui/bun.lock`, `gui/vite.config.ts` and `gui/app` keep the iOS and web graph unchanged; One 2.6.6 does not know `.macos` routes, so no `.macos` route files live in `gui/app`.

The One 2 build used these commands:

```sh
cd gui/macos && bun install --frozen-lockfile --ignore-scripts
# the pinned registry package contains the native host; no local SDK overlay is needed

# wait for installation to finish before generating the project
xcodegen generate
tm run --here --wait -- xcodebuild -project TeamMachineOne.xcodeproj -scheme TeamMachineOne -configuration Debug -derivedDataPath .build build
bun run dev   # port 4380
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister -f ".build/Build/Products/Debug/Team Machine One.app"
cua-driver call launch_app '{"bundle_id":"dev.teammachine.one-macos","creates_new_application_instance":true,"additional_arguments":["-ApplePersistenceIgnoreState","YES"]}'
```

JavaScript logs land in the unified log: `/usr/bin/log show --predicate 'processID == <pid> AND eventMessage CONTAINS "[one-macos]"'`.

## Batch 4 (2026-10-22, native Mac interface, task t-mvkne03x-209a0)

The window chrome is now Mac-owned (`TeamMachineOne/TeamMachineOneApp.swift`): an AppKit window with a transparent full-size titlebar, an empty unified toolbar for the title band, the sidebar material behind the React surface, a title-band drag region and a main menu. `interface/tm/desktopChrome.macos.ts` lets the session list show that material and lifts the feed header into the band. Going further toward native controls needs the host:

18. No semantic system colors. INFERRED from source: no `PlatformColor` path in the host, so React text and fills use fixed theme hex values. Text on the sidebar material cannot use vibrant label colors, and nothing follows accent color, increased contrast or the inactive window. Ask: `PlatformColor('labelColor' | 'secondaryLabelColor' | 'controlAccentColor' | 'windowBackgroundColor' | ...)` resolved to the NSColor.
19. No native control components beyond Toggle. The feed rail's All/Shares/Flags/Asks switch and pane buttons are painted Pressables. Ask: an NSSegmentedControl and a bordered NSButton component (SF Symbol image, title, state, onChange/onPress), registered like `OneMacToggle`.
20. No app-to-JS command channel. The shared ControlRoom takes commands through `appCommandBridge.desktop.ts` (`react-native-gpui` AppCommands). Native menu items and toolbar items in the shell cannot reach it, so the shell adds none rather than inert ones. Ask: a host event emitter the app shell can post a command id into, consumed by a `.macos` app command bridge.
21. No native context menus. Ask: an `NSMenu` popup from a React long-press or right-click (`menuForEvent`), so session rows keep the native menu behavior iOS has.
22. The host's pointer handler consumes every mouse down on the React surface, so the shell routes title-band drags itself by asking whether the React view under the pointer accepts first responder. Ask, lower priority: `mouseDownCanMoveWindow`-style region marking from React (an `appRegion`-like prop) to replace that heuristic.

## Batch 5 (2026-10-23, s69688 for lead s69213, task t-mvkt3gv0-1csg0)

The host now keeps a `PlatformColor` as the retained NSColor (ask 18), but the Mac presentation still cannot use it through themes, and three warnings in the dev app trace to One, Tamagui or the host rather than to TM code:

23. Tamagui stringifies non-dynamic object theme values. RAN: with root `light`/`dark` theme keys (`color`, `color9` to `color12`, `border-color`) set to `PlatformColor(...)`, every text drawing from them renders black in both forced appearances, and themed icons log `"[object Object]" is not a valid color or brush`. Cause, read in the served bundle: the theme proxy's `get()` and `@tamagui/helpers-icon` call `getVariable(value)`, which returns `variableToString(v)` (`` `${v.val}` ``) unless the value has `.dynamic`, so only DynamicColorIOS objects survive; React Native drops the string and Text falls back to its default black. Ask: `getVariable`/`variableToString` pass a native color object (`semantic` or `dynamic`) through unchanged on native. The TM mapping is ready to drop into `tamagui.config.macos.ts` once that lands.
24. No gradient on the host. RAN: `expo-linear-gradient` resolves its platform-default `NativeLinearGradient.js` on macos, which warns `LinearGradient is not available on this platform` and renders a plain View (machine badge). The host has no gradient view and no SVG renderer. Ask: a `NativeLinearGradient.macos` view (CAGradientLayer) or React Native `experimental_backgroundImage` linear gradients in the host view.
25. Polyfill errors at startup. RAN: `Failed to set polyfill. X is not configurable.` for `EventTarget`, `NodeList`, `HTMLCollection`, `DOMRectReadOnly`, `DOMRectList`, `Performance*` and `EventCounts`. The dev bundle runs at script scope and the bundler hoists module bindings to top-level `var`s (for example `var EventTarget_hot, EventTarget, ...`), which become non-configurable globals before React Native's `polyfillGlobal` runs. Same class as 15; ask: wrap the bundle in a function scope (or rename hoisted bindings) so module locals never become globals.

The `[legend-list] No unused container available` warning is not a Mac defect. INFERRED from `@legendapp/list` source: `getInitialContainerPoolSize` returns 0 when the list first lays out with empty data, which is every list mounted before its Zero rows sync, so the first rows allocate containers on demand and the dev-only warning fires once.

## Batch 6 (2026-10-23, s69811 for lead s69213, task t-mvkt3gv0-1csg0)

Tamagui 719e94bc81 (ask 23) works at runtime: RAN with it installed, the root theme `PlatformColor` text draws AppKit label colors in both appearances. Two Tamagui gaps still keep the mapping out of `tamagui.config.macos.ts`:

26. `createTamagui` types theme values as `string | number | Variable`, so a `PlatformColor` (`OpaqueColorValue`) theme value fails `tsc`, and the failed config type spreads errors through every styled component via `TamaguiCustomConfig`. Ask: accept native color values in theme input types.
27. `@tamagui/vite-plugin` evaluates the config in its node environment with `react-native` aliased to `react-native-web`. RAN: importing `PlatformColor` there throws `(0, default) is not a function` in react-native-web's `prefixStyles`, and the client `buildStart` rethrows, so `one dev` exits at startup; `platform: 'native'` on the plugin fails the same way. Ask: config evaluation that tolerates native-only color values.

## Batch 7 (2026-10-24, mac-tahoe lane for lead m57472, task t-mvmjpz7b-1oqd0)

Built on One branch `tm/macos-pop-up-button` (d778506fb7, from `tm/macos-resume`), unpublished and unmerged. `tm/mac-tahoe` needs it installed: the new session form, and the composer's model and effort controls, render `macOS.PopUpButton`.

28. `macOS.PopUpButton` (labels, selectedIndex, disabled, onChange) hosts an `NSPopUpButton` and sizes itself to its widest item. RAN in the owned Mac instance: the new session form's provider, account and model choices, and the composer pop-ups. Ask: land and publish it with the Mac host.
29. `macOS.Button` `prominent` sets the accent bezel for a dialog's default action, with no return key equivalent. INFERRED from AppKit: it draws gray while its window is not key, so background captures show it gray. Ask: land with 28.
30. Native view configs ship precompiled in dist (`validAttributes`), so a new prop needs the dist files regenerated, not only the TS spec. The lane overlaid dist by hand to test 28 and 29; a publish regenerates them.
