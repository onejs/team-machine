import { One } from 'one'
import { UserDefaults } from 'one/ios/Foundation'
import type { NativeLaunchSettings } from './nativeLaunchSettings'

export function readNativeLaunchSettings(): NativeLaunchSettings {
  const defaults = UserDefaults.standard
  return {
    conformanceLaunchPhase: defaults.string('TM_CONFORMANCE_LAUNCH_PHASE') ?? undefined,
    settingsUrl: defaults.string('RCT_jsLocation'),
    sourceUrl: One.AppInfo.bundleURL,
  }
}
