import { One } from 'one'

export type NativeLaunchSettings = {
  conformanceLaunchPhase?: string
  settingsUrl?: string | null
  sourceUrl?: string | null
}

export function readNativeLaunchSettings(): NativeLaunchSettings {
  return { sourceUrl: One.AppInfo.bundleURL }
}
