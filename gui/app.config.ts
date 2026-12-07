import { nativeEngine, nativeUpdates } from './native-updates.ts'
import type { NativeAppManifest } from 'one/native'
import { CONFORMANCE_BUNDLE_ID, CONFORMANCE_COMMAND_SCHEME } from './features/tm/fixtures/conformanceCommandLink.ts'
import { iosUrlSchemes, nativeProjectPatches } from './native-project.ts'

const appName = 'Team Machine'
const bundleId = 'dev.tamagui.agentbus'
// PRODUCT_NAME is the INTERNAL Xcode name, not the brand: it names the built
// wrapper (`TeamMachine.app`) and the exported `TeamMachine.ipa`, both of which the
// TestFlight workflow reads by literal path when it verifies CFBundleVersion
// before upload. It is deliberately NOT derived from the display name — deriving
// it renames the wrapper and breaks that step. The home-screen label comes from
// CFBundleDisplayName, which does carry the brand. Moves with the Xcode project
// directory or upload artifact names unexpectedly.
const iosProductName = 'TeamMachine'
export const iosProdProductName = iosProductName
export const iosDevProductName = `${iosProductName} Dev`
export const iosDevBundleId = `${bundleId}.dev`
export const iosDevDisplayName = `${appName} Dev`
const version = '1.0.2'

export const conformanceBuild = Boolean(process.env.ONE_PUBLIC_TM_CONFORMANCE_BUILD ?? process.env.TM_CONFORMANCE_BUILD ?? process.env.EXPO_PUBLIC_TM_CONFORMANCE_BUILD)
const devSimulator = process.env.TM_IOS_DEV_SIMULATOR === '1'
const directInstall = process.env.TM_IOS_DIRECT_INSTALL === '1'
export const iosDirectBundleId = `${bundleId}.v3`
const signingTeam = '399WY8X9HY'
const fleetImportGroup = `${signingTeam}.${bundleId}`
const directKeychainGroup = `${signingTeam}.${iosDirectBundleId}`
const testFlightDiagnostics = process.env.ONE_V3_TESTFLIGHT_DIAGNOSTICS === '1'
const diagnostics = directInstall || testFlightDiagnostics || process.env.ONE_V3_INTERNAL_DIAGNOSTICS === '1'

export const iosBuildIdentity = {
  conformanceUrlScheme: conformanceBuild ? CONFORMANCE_COMMAND_SCHEME : undefined,
  devBundleId: conformanceBuild ? CONFORMANCE_BUNDLE_ID : iosDevBundleId,
  devDisplayName: iosDevDisplayName,
  devIcon: './assets/icon-dev.png',
  devProductName: iosDevProductName,
  devUrlScheme: iosUrlSchemes.dev[0],
  devLegacyUrlScheme: iosUrlSchemes.dev[1],
  prodBundleId: conformanceBuild ? CONFORMANCE_BUNDLE_ID : bundleId,
  prodDisplayName: appName,
  prodProductName: iosProdProductName,
  prodUrlScheme: iosUrlSchemes.prod[0],
  prodLegacyUrlScheme: iosUrlSchemes.prod[1],
}

export default {
  name: iosProductName,
  displayName: directInstall ? 'Team Machine v3' : devSimulator ? iosDevDisplayName : appName,
  scheme: [
    ...(directInstall ? ['team-machine-v3'] : devSimulator ? iosUrlSchemes.dev : iosUrlSchemes.prod),
    ...(conformanceBuild ? [CONFORMANCE_COMMAND_SCHEME] : []),
  ],
  version,
  orientation: 'default',
  userInterfaceStyle: 'automatic',
  icon: { source: devSimulator ? iosBuildIdentity.devIcon : './assets/icon.png', backgroundColor: '#000000' },
  splash: { source: './assets/splash-icon.png', backgroundColor: '#000000', width: 160 },
  // supporters can set the logo on a plain ground.
  alternateIcons: {
    White: { source: './assets/icons/icon-white.png', backgroundColor: '#ffffff' },
    Stone: { source: './assets/icons/icon-stone.png', backgroundColor: '#d9d6d0' },
    Graphite: { source: './assets/icons/icon-graphite.png', backgroundColor: '#3a3d42' },
  },
  notifications: {},
  speech: {
    microphone: 'Team Machine uses the microphone for dictation to your sessions.',
    recognition: 'Team Machine uses Apple Speech to transcribe voice input into your sessions.',
  },
  imagePicker: { camera: 'Allow Team Machine to scan a connection QR code from your machine.' },
  updates: directInstall
    ? { ...nativeUpdates, runtimeVersion: `${nativeUpdates.runtimeVersion}-v3-direct` }
    : nativeUpdates,
  patches: nativeProjectPatches,
  android: { applicationId: `${bundleId}.v3` },
  ios: {
    bundleId: directInstall ? iosDirectBundleId : devSimulator ? iosBuildIdentity.devBundleId : iosBuildIdentity.prodBundleId,
    ...(directInstall && {
      teamId: signingTeam,
      entitlements: { 'keychain-access-groups': [directKeychainGroup, fleetImportGroup] },
    }),
    buildNumber: '62',
    tablet: false,
    deploymentTarget: '17.0',
    screensGamma: true,
    engine: nativeEngine,
    ...(diagnostics && { diagnostics: true }),
    // views outside a scroll view's visible area stay unmounted
    viewCulling: true,
    // the brand logo the shell's bar shows, UIImage(named: "TeamMachineLogo")
    assetCatalog: './assets/ios.xcassets',
    usesNonExemptEncryption: false,
    resources: [
      './assets/PrivacyInfo.xcprivacy',
      './assets/sounds/alert-strong.wav',
      './assets/sounds/alert-subtle.wav',
    ],
    // required for direct HTTP connections to user-hosted daemons on LAN and tailnet (100.x).
    appTransportSecurity: { NSAllowsArbitraryLoads: true },
    infoPlist: {
        ...(directInstall && {
          OneSecureStoreAccessGroup: directKeychainGroup,
          TeamMachineFleetImportAccessGroup: fleetImportGroup,
        }),
        ...(diagnostics && {
          OneV3DiagnosticsMetadata: {
            chatsListRenderer: ['standard', 'one-native'],
            chatHistoryLoad: ['fast', 'more', 'most'],
          },
        }),
        ...(testFlightDiagnostics ? { OneV3DiagnosticsStartupDelayMs: 10_000 } : {}),
        // a machine's screen opens only after face id unlocks its saved mac login.
        NSFaceIDUsageDescription:
          'Team Machine uses Face ID before showing a machine screen and unlocking its saved login.',
        // system speech and on-device dictation record from the mic.
        NSMicrophoneUsageDescription:
          'Team Machine uses the microphone for dictation to your sessions.',
        NSSpeechRecognitionUsageDescription:
          'Team Machine uses Apple Speech to transcribe voice input into your sessions.',
        NSPhotoLibraryUsageDescription:
          'Team Machine uses photo library access to attach images to your messages.',
        NSPhotoLibraryAddUsageDescription:
          'Team Machine saves images and videos you choose to your photo library.',
        NSLocalNetworkUsageDescription:
          'Team Machine connects to the daemon running on your Mac over your local network.',
      },
  },
} satisfies NativeAppManifest
