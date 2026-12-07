import type { NativeZeroClient } from 'limesync/zero/native'

const AUTH_RETRY_MIN_MS = 3_000
const AUTH_RETRY_MAX_MS = 30_000

export function manageNativeZeroConnection(
  client: Pick<NativeZeroClient, 'closed' | 'connection' | 'setActive'>,
) {
  const { connection } = client
  let foreground = false
  let authDelay = AUTH_RETRY_MIN_MS
  let authTimer: ReturnType<typeof setTimeout> | undefined

  function clearAuthRetry() {
    clearTimeout(authTimer)
    authTimer = undefined
  }

  function needsAuthRetry() {
    return foreground && !client.closed &&
      connection.state.current.name === 'needs-auth'
  }

  function retryAuth() {
    clearAuthRetry()
    if (needsAuthRetry()) {
      // the provider refreshes changed credentials. connect also resumes with
      // the current credential after a transient rejection.
      void connection.connect().catch(() => {})
      scheduleAuthRetry()
    }
  }

  function scheduleAuthRetry() {
    if (connection.state.current.name === 'connected') authDelay = AUTH_RETRY_MIN_MS
    if (!needsAuthRetry()) {
      clearAuthRetry()
      return
    }
    authTimer ??= setTimeout(() => {
      authDelay = Math.min(authDelay * 2, AUTH_RETRY_MAX_MS)
      retryAuth()
    }, authDelay)
  }

  const unsubscribe = connection.state.subscribe(scheduleAuthRetry)
  return {
    setForeground(active: boolean) {
      if (foreground === active) return
      foreground = active
      client.setActive(active)
      retryAuth()
    },
    reconnect(auth?: string) {
      // a reachable daemon can still have a half-open wake socket on the old path.
      if (foreground) client.setActive(false)
      const connected = connection.connect(auth ? { auth } : undefined)
      if (foreground) client.setActive(true)
      return connected
    },
    stop() {
      unsubscribe()
      clearAuthRetry()
    },
  }
}
