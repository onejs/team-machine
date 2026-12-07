import { createSelectionStore, useActiveSelectionId } from '../selectionStore'
import { uiState } from '../uiState'
import { recordChatVisit } from './mobileChatHistory'

const lastChat = uiState('mobileLastChat', '', (stored): stored is string => typeof stored === 'string')
// set when a crash recovery cleared the chat, so the wide shell opens none
// until the reader picks one.
const skipWideAutoSelect = uiState('skipWideAutoSelect', false, (stored): stored is boolean => typeof stored === 'boolean')
const overviewSelection = createSelectionStore(lastChat.get())
// the chat a launch reopened, until the reader picks another.
let restoringSessionId = lastChat.get() || undefined

export function isRestoringMobileOverviewSession(sessionId: string) {
  return restoringSessionId === sessionId
}

export function clearMobileOverviewSelectionForRecovery() {
  restoringSessionId = undefined
  overviewSelection.setActiveId('')
  lastChat.set('')
  skipWideAutoSelect.set(true)
}

export const useSkipWideAutoSelect = skipWideAutoSelect.use

export function setMobileOverviewSelectedSessionId(sessionId?: string) {
  restoringSessionId = undefined
  overviewSelection.setActiveId(sessionId ?? '')
  if (sessionId) {
    recordChatVisit(sessionId)
    skipWideAutoSelect.set(false)
  }
  lastChat.set(sessionId ?? '')
}

export function getMobileOverviewSelectedSessionId() {
  return overviewSelection.getActiveId() || undefined
}

export function useMobileOverviewSelectedSessionId() {
  return useActiveSelectionId(overviewSelection) || undefined
}
