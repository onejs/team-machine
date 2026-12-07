import { uiState } from './uiState'

// whether the new chat dialog's Advanced section was left open
const pref = uiState<boolean>('newChatAdvanced', false, (stored): stored is boolean => typeof stored === 'boolean')

export function writeNewChatAdvancedPref(open: boolean) {
  pref.set(open)
}

export function useNewChatAdvancedPref(): boolean {
  return pref.use()
}
