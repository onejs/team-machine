// wire the remaining native integrations before routes load.
import { One } from 'one'
import {
  isLocalDevBundleUrl,
  resolveNativeBundleScriptUrl,
} from './features/tm/connectionDefaultUrl.native'
import { configureConformanceLaunchPhase } from './features/tm/conformanceLaunchPhase'
import { readNativeLaunchSettings } from '~/features/tm/nativeLaunchSettings'
import { isolatedBackendUrl } from '~/features/tm/isolatedBackend'
import { installIsolatedNetworkGuard } from '~/features/tm/isolatedBackendPolicy'
import { prepareIOSZero } from '~/features/tm/zeroClient'

declare const __DEV__: boolean | undefined

const bundleUrl = One.AppInfo.bundleURL
if (isolatedBackendUrl) {
  installIsolatedNetworkGuard(isolatedBackendUrl, isLocalDevBundleUrl(bundleUrl) && bundleUrl ? new URL(bundleUrl).origin : undefined)
}

// hermes in RN 0.83 does not provide the ES2023 non-mutating sort yet. Zero uses
// it when its delayed client-database collector finally finds stale state, so the
// missing method otherwise appears several minutes after a healthy launch.
if (!Array.prototype.toSorted) {
  Object.defineProperty(Array.prototype, 'toSorted', {
    configurable: true,
    writable: true,
    value<T>(this: T[], compareFn?: (a: T, b: T) => number) {
      return Array.from(this).sort(compareFn)
    },
  })
}

const launchSettings = readNativeLaunchSettings()
configureConformanceLaunchPhase(launchSettings.conformanceLaunchPhase)
const nativeBundleScriptUrl = resolveNativeBundleScriptUrl(launchSettings)
if (nativeBundleScriptUrl) {
  (
    globalThis as typeof globalThis & { __TEAM_MACHINE_NATIVE_BUNDLE_URL__?: string }
  ).__TEAM_MACHINE_NATIVE_BUNDLE_URL__ = nativeBundleScriptUrl
}

// hold the native splash until the root layout hides it on first paint. must run
// before any route file loads (One loads routes lazily, so calling from _layout is
// too late for preventAutoHide).
One.LaunchScreen.preventAutoHide()

const IGNORED_NATIVE_DEV_LOGS = [
  'findHostInstance_DEPRECATED is deprecated in StrictMode',
  'findHostInstance_DEPRECATED was passed',
  'findNodeHandle is deprecated in StrictMode',
  'findNodeHandle was passed',
  'AnimatedComponent(Animated(Anonymous)) which is inside StrictMode',
  'AnimatedComponent(Component) which is inside StrictMode',
  'AnimatedComponent(ScrollView) which is inside StrictMode',
  'AnimatedComponent(View) which is inside StrictMode',
  'instance of Wrap which is inside StrictMode',
  'Open debugger to view warnings.',
  "Codegen didn't run for RNSVG",
  'useNavigationState error',
  // RN devtools / inspector (CDP) reconnect spam in a flaky dev environment —
  // logged through the native console with a `clientID=… runLoopCounter=…` /
  // `{"lmid":…,"baseCookie":…}` shape. pure dev tooling, not the app's daemon ws
  // (no app code emits these strings), and it floods LogBox ~1/s when the
  // inspector proxy is down. quiet it so real errors stay visible.
  'WebSocket connection closed abruptly',
  'runLoopCounter',
  // reanimated 4.6 warns whenever a hook is handed a deps array, because deps
  // only apply to its web implementation. the app's native hooks pass them
  // harmlessly; dropping all 36 call sites is its own pass, not this one.
  // the older wording, then the current one.
  'dependencies should only be used in web implementation',
  'Dependencies should only be used on the web',
  'style() was called during render',
  'QueryManager',
  // RN warns this on every launch for a component this app never renders (a
  // dependency imports it). the LogBox notification parks itself over the pinned
  // strip, so on a dev build it hides the chips until you dismiss it by hand.
  'DrawerLayoutAndroid is deprecated',
  'Using both `blurEffect`',
  // the Zero client's prepared-statement rebind, thrown as an unhandled promise
  // rejection and re-toasted every recovery retry. same class as the zero.delete
  // error already filtered below; it is a client-internal retry, not app state.
  'This result is no longer readable because the prepared statement ran again',
]

function isIgnoredNativeDevLog(message: string) {
  return IGNORED_NATIVE_DEV_LOGS.some((fragment) => message.includes(fragment))
}

function installNativeDevLogFilter(method: 'warn' | 'error') {
  const original = console[method].bind(console)
  console[method] = (...args: unknown[]) => {
    const message = args.map(formatLogArg).join(' ')
    if (isIgnoredNativeDevLog(message)) return
    original(...args)
  }
}

function formatLogArg(arg: unknown) {
  if (typeof arg === 'string') return arg
  if (arg instanceof Error) return arg.message
  try {
    return JSON.stringify(arg)
  } catch {
    return String(arg)
  }
}

const nativeDev =
  (typeof __DEV__ !== 'undefined' && __DEV__) ||
  process.env.NODE_ENV === 'development' ||
  isLocalDevBundleUrl(nativeBundleScriptUrl)
if (nativeDev) {
  installNativeDevLogFilter('warn')
  installNativeDevLogFilter('error')
}

if (One.platform === 'ios') prepareIOSZero()
