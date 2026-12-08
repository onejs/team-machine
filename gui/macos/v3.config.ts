import { homedir } from 'node:os'
import { dirname, join, relative, resolve } from 'node:path'
import { guiRoot, resolveSharedMacAppModule } from './sharedAppModules'

const nativeDependencies = process.env.TM_MAC_V3_NATIVE_DEPENDENCIES
const contrastRoot = resolve(process.env.ONE_V3_ROOT ?? join(homedir(), 'contrast'))
const macHost = join(contrastRoot, 'packages/peach-engine/core-abi/macos')
const macRuntime = join(contrastRoot, 'packages/one-runtime/src/macos')
const nativeRoot = join(guiRoot, 'native')
const desktopHosts = new Set(['TerminalHost/Terminal.swift', 'ScreenShareHost/ScreenShare.swift'])
const ghostty = nativeDependencies && join(nativeDependencies, 'ghostty/macos/GhosttyKit.xcframework/macos-arm64')
const royalVNC = nativeDependencies && join(nativeDependencies, 'royalvnc-build/out/Products/Release')

export default {
  reactNative: false,
  projectRoot: guiRoot,
  macOSSwift: ghostty && royalVNC ? {
    includes: [join(ghostty, 'Headers'), royalVNC],
    staticLibraries: [join(ghostty, 'libghostty-internal-fat.a')],
    dynamicLibraries: [join(royalVNC, 'libRoyalVNCKit.dylib')],
    frameworks: ['Carbon', 'CoreVideo', 'CoreServices', 'UserNotifications', 'UniformTypeIdentifiers', 'LocalAuthentication', 'Security'],
  } : undefined,
  plugins: [
    {
      name: 'team-machine:macos-shared-app',
      resolve(specifier: string, importer: string) {
        if (specifier === '@tm/mac-glass')
          return { kind: 'file', path: join(macHost, 'layout.tsx') }
        if (specifier === '@tm/mac-split')
          return { kind: 'file', path: join(macRuntime, 'split-container.tsx') }
        if (specifier === 'tm-native')
          return { kind: 'file', path: join(guiRoot, 'modules/tm-native/src/index.ios.tsx') }
        if (specifier === 'tm-local-token')
          return { kind: 'file', path: join(import.meta.dirname, 'launchConnection.macos.ts') }
        if (specifier.startsWith('.') && specifier.endsWith('.swift')) {
          const host = relative(nativeRoot, join(dirname(importer), specifier))
          if (desktopHosts.has(host)) {
            return { kind: 'file', path: join(import.meta.dirname, 'native', host) }
          }
        }
        const path = resolveSharedMacAppModule(specifier, importer)
        if (path) return { kind: 'file', path }
      },
    },
  ],
}
