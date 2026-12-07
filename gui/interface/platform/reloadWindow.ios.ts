import * as oneExports from 'one'
import { One, router } from 'one'
import { openChat } from '~/interface/tm/mobile/next/openFocusedChat'
import { clearMobileOverviewSelectionForRecovery } from '~/interface/tm/mobile/overviewSelection'
import { clearSavedDeckForRecovery } from '~/interface/tm/pipDeckState'
import { deleteUiStateFile, flushUiState } from '~/interface/tm/uiState'
import { flushPersistedState } from '~/interface/tm/persistLifecycle'

const ONE_WARM_STATE_KEY = '__one_warm_state_v1__'
const ONE_WARM_STATE_RESTORING_KEY = '__one_warm_state_v1__restoring'
const ROUTE_RESET_TIMEOUT_MS = 250

function clearOneWarmState() {
  try {
    const clearWarmState = (oneExports as { clearWarmState?: () => void }).clearWarmState
    clearWarmState?.()
  } catch {}
  try {
    One.Storage.removeItem(ONE_WARM_STATE_KEY)
    One.Storage.removeItem(ONE_WARM_STATE_RESTORING_KEY)
  } catch {}
}

async function resetRouteToRoot() {
  try {
    router.dismissAll()
  } catch {}
  try {
    await Promise.race([
      Promise.resolve(router.replace('/')),
      new Promise<void>((resolve) => setTimeout(resolve, ROUTE_RESET_TIMEOUT_MS)),
    ])
  } catch {}
}

// clear remembered route, compact chat, wide chat selection and the PiP deck
// before reloading so a screen, chat or card render crash cannot trap the app in
// a reload loop.
export function reloadWindow(): boolean {
  openChat.set('')
  clearMobileOverviewSelectionForRecovery()
  clearSavedDeckForRecovery()
  clearOneWarmState()
  const prepared = Promise.all([
    resetRouteToRoot(),
    flushUiState().catch(() => deleteUiStateFile()),
    flushPersistedState(),
  ])
  void prepared.finally(() => {
    clearOneWarmState()
    if (One.Updates.isEnabled) void One.Updates.reload().catch(() => {})
    else One.AppInfo.reload()
  })
  return true
}
