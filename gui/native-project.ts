import { createRequire } from 'node:module'
import type { NativeAppPatch } from 'one/native'

const require = createRequire(import.meta.url)
const { injectIntoPodfile } = require('./plugins/with-ios-pod-swift-packages.cjs')

export const iosUrlSchemes = {
  prod: ['team-machine', 'agentbus'],
  dev: ['team-machine-dev', 'agentbus-dev'],
} as const

export const nativeProjectPatches: NativeAppPatch[] = [
  {
    platform: 'ios',
    file: 'TerminalHost.podspec',
    patch(source) {
      const dependency = "  s.dependency 'TeamMachineTerminal'"
      return source.includes(dependency) ? source : source.replace("  s.dependency 'One'", "  s.dependency 'One'\n" + dependency)
    },
  },
  {
    platform: 'ios',
    file: 'ScreenShareHost.podspec',
    patch(source) {
      if (source.includes('RoyalVNCKit')) return source
      return source.replace("  s.dependency 'One'", `  s.dependency 'One'
  spm_dependency(s,
    url: 'https://github.com/royalapplications/royalvnc.git',
    requirement: { kind: 'revision', revision: '92d4427c73817d8f849bb289ff190aa4b40c44ea' },
    products: ['RoyalVNCKit']
  )
  s.user_target_xcconfig = { 'OTHER_LDFLAGS' => '$(inherited) -framework RoyalVNCKit' }`)
    },
  },
  {
    platform: 'ios',
    file: 'FluidSpeechHost.podspec',
    patch(source) {
      if (source.includes('FluidAudio.git')) return source
      return source.replace("  s.dependency 'One'", `  s.dependency 'One'
  spm_dependency(s,
    url: 'https://github.com/FluidInference/FluidAudio.git',
    requirement: { kind: 'exactVersion', version: '0.18.2' },
    products: ['FluidAudio']
  )`)
    },
  },
  {
    platform: 'ios',
    file: 'Podfile',
    patch(source) {
      const setting = "ENV['RCT_USE_PREBUILT_RNCORE'] = '0'"
      const terminal = "  pod 'TeamMachineTerminal', :path => '../node_modules/tm-native/ios'"
      if (!source.includes(terminal)) source = source.replace("target 'TeamMachine' do", "target 'TeamMachine' do\n" + terminal)
      return injectIntoPodfile(source.includes(setting) ? source : setting + '\n' + source)
    },
  },
  {
    platform: 'ios',
    file: 'Info.plist',
    patch(source) {
      return source
        .replace(/(<key>CFBundleDisplayName<\/key>\s*<string>)[^<]*(<\/string>)/, '$1$(TM_DISPLAY_NAME)$2')
        .replace(`<string>${iosUrlSchemes.prod[0]}</string>`, '<string>$(TM_URL_SCHEME)</string>')
        .replace(`<string>${iosUrlSchemes.prod[1]}</string>`, '<string>$(TM_LEGACY_URL_SCHEME)</string>')
    },
  },
  {
    platform: 'ios',
    file: 'SceneDelegate.swift',
    patch(source) {
      if (source.includes('func sceneWillResignActive')) return source
      const anchor = '  var window: UIWindow?'
      if (!source.includes(anchor)) throw new Error('One SceneDelegate window declaration changed')
      return source.replace(anchor, `${anchor}

  func sceneWillResignActive(_ scene: UIScene) {
    guard let window else { return }
    var views: [UIView] = [window]
    while let view = views.popLast() {
      for recognizer in view.gestureRecognizers ?? [] {
        recognizer.isEnabled = false
        recognizer.isEnabled = true
      }
      views.append(contentsOf: view.subviews)
    }
  }`)
    },
  },
]
