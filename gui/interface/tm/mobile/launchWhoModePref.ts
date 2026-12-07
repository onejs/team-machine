import { uiState } from '../uiState'
import type { WhoMode } from '~/features/tm/launchWho'
import { MOBILE_CREATE_SHEET } from '../createSheetPresentation'

const VALID_MODES = new Set<WhoMode>(['group', 'model'])

// remembers the last-used Launch Sheet Who mode per device. web and the Mac start on
// Model until a person picks another; the phone keeps its Group default.
const pref = uiState<WhoMode>(
  'launchWhoMode',
  MOBILE_CREATE_SHEET ? 'group' : 'model',
  (stored): stored is WhoMode => typeof stored === 'string' && VALID_MODES.has(stored as WhoMode),
)

export function writeLaunchWhoModePref(mode: WhoMode) {
  if (pref.get() === mode) return
  pref.set(mode)
}

export function useLaunchWhoModePref(): WhoMode {
  return pref.use()
}
