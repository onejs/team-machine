import { isolatedBackendUrl } from './isolatedBackend'

export const DEV_DEFAULT_TEAM_MACHINE_URL = 'http://127.0.0.1:7777'

declare const __DEV__: boolean | undefined

type NativeDevDefaultOptions = {
  dev?: boolean
  nodeEnv?: string
  scriptUrl?: string | null
}

type NativeBundleUrlInput = {
  sourceUrl?: string | null
  settingsUrl?: string | null
}

export function platformDefaultTeamMachineUrl() {
  if (isolatedBackendUrl) return isolatedBackendUrl
  return nativeDevDefaultEnabled() ? DEV_DEFAULT_TEAM_MACHINE_URL : ''
}

export function nativeDevDefaultEnabled(options: NativeDevDefaultOptions = {}) {
  const dev = options.dev ?? (typeof __DEV__ !== 'undefined' ? __DEV__ : undefined)
  const nodeEnv =
    options.nodeEnv ?? (typeof process !== 'undefined' ? process.env.NODE_ENV : undefined)
  const scriptUrl = options.scriptUrl ?? nativeBundleScriptUrl()

  return (
    dev === true ||
    nodeEnv === 'development' ||
    isLocalDevBundleUrl(scriptUrl) ||
    isSimulatorBundleUrl(scriptUrl)
  )
}

export function isLocalDevBundleUrl(scriptUrl: string | null | undefined) {
  if (!scriptUrl) return false
  if (/^(localhost|127\.0\.0\.1|\[::1\])(?::|\/|$)/.test(scriptUrl)) return true
  try {
    const parsed = new URL(scriptUrl)
    return parsed.protocol === 'http:' && isLoopbackHost(parsed.hostname)
  } catch {
    return false
  }
}

export function resolveNativeBundleScriptUrl({
  sourceUrl,
  settingsUrl,
}: NativeBundleUrlInput) {
  if (isLocalDevBundleUrl(settingsUrl)) return settingsUrl
  return sourceUrl || settingsUrl || undefined
}

export function isSimulatorBundleUrl(scriptUrl: string | null | undefined) {
  if (!scriptUrl) return false
  return scriptUrl.includes('/CoreSimulator/Devices/') || scriptUrl.includes('-iphonesimulator/')
}

export function nativeBundleScriptUrl() {
  return (globalThis as typeof globalThis & { __TEAM_MACHINE_NATIVE_BUNDLE_URL__?: string })
    .__TEAM_MACHINE_NATIVE_BUNDLE_URL__
}

function isLoopbackHost(hostname: string) {
  return (
    hostname === 'localhost' ||
    hostname === '127.0.0.1' ||
    hostname === '::1' ||
    hostname === '[::1]'
  )
}
