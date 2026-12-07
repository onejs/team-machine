import { One } from 'one'

// the overview hides the splash after its first row lays out. other routes hide it on mount.
const LAUNCH_SPLASH_HIDDEN = Symbol.for('team-machine.launchSplashHidden')
const LAUNCH_SPLASH_CAP_MS = 2_000
let resolveSplashHidden: () => void
const splashHidden = new Promise<void>((resolve) => { resolveSplashHidden = resolve })
setTimeout(hideLaunchSplash, LAUNCH_SPLASH_CAP_MS)

export function whenLaunchSplashHidden(): Promise<void> {
  return Reflect.get(globalThis, LAUNCH_SPLASH_HIDDEN) === true ? Promise.resolve() : splashHidden
}

export function hideLaunchSplash() {
  if (Reflect.get(globalThis, LAUNCH_SPLASH_HIDDEN) === true) return
  Reflect.set(globalThis, LAUNCH_SPLASH_HIDDEN, true)
  One.LaunchScreen.hide()
  resolveSplashHidden()
}
