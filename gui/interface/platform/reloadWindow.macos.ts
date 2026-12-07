import * as oneExports from 'one'
import { router } from 'one'

declare global {
  function __peachCall(op: 'reload'): void
}

const ONE_WARM_STATE_KEY = '__one_warm_state_v1__'
const ONE_WARM_STATE_RESTORING_KEY = '__one_warm_state_v1__restoring'
const ROUTE_RESET_TIMEOUT_MS = 250

function clearOneWarmState() {
  try {
    const clearWarmState = (oneExports as { clearWarmState?: () => void }).clearWarmState
    clearWarmState?.()
  } catch {}
  try {
    if (typeof localStorage !== 'undefined') {
      localStorage.removeItem(ONE_WARM_STATE_KEY)
      localStorage.removeItem(ONE_WARM_STATE_RESTORING_KEY)
    }
  } catch {}
}

// clear remembered route before reloading so a screen crash cannot loop.
export function reloadWindow(): boolean {
  clearOneWarmState()
  try {
    router.dismissAll()
  } catch {}
  void Promise.race([
    Promise.resolve().then(() => router.replace('/')),
    new Promise<void>((resolve) => setTimeout(resolve, ROUTE_RESET_TIMEOUT_MS)),
  ])
    .catch(() => {})
    .finally(() => {
      clearOneWarmState()
      __peachCall('reload')
    })
  return true
}
