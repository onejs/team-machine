type LaunchScreenControl = {
  preventAutoHide(): void
  hide(): void
}

let deadline: ReturnType<typeof setTimeout> | undefined
let launch: AbortController | undefined
let activeScreen: LaunchScreenControl | undefined

export function holdLaunchSplash(screen: LaunchScreenControl) {
  screen.preventAutoHide()
  activeScreen = screen
  launch = new AbortController()
  deadline = setTimeout(hideLaunchSplash, 500)
}

export function launchSplashSignal() {
  return launch?.signal
}

export function hideLaunchSplash() {
  if (!launch) return
  clearTimeout(deadline)
  deadline = undefined
  launch.abort()
  launch = undefined
  const screen = activeScreen
  activeScreen = undefined
  screen?.hide()
}
