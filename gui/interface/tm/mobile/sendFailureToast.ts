import { getKnownSessionRows } from '~/features/tm/knownSessions'
import { IS_MOBILE } from '~/features/tm/platform'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { showFeedback } from '~/interface/platform/toastFeedback'
import { sessionDisplaySlug } from '../workspaceModel'
import { isFocusedChatVisible } from './next/openFocusedChat'
import { openMobileChat } from './openMobileChat'
import { isPipExpanded } from './pipDismiss'

export function showSendFailureToast(sessionId: string, session?: SessionRow) {
  const target = session ?? getKnownSessionRows<SessionRow>().find((row) => row.id === sessionId)
  showFeedback(`Couldn't send to ${target ? sessionDisplaySlug(target) : 'agent'}`, {
    durationMs: 8000,
    action: { label: 'Open', onPress: () => void openMobileChat(sessionId) },
  })
}

export function showBackgroundSendFailure(sessionId: string) {
  if (!IS_MOBILE || (!isPipExpanded() && isFocusedChatVisible(sessionId))) return false
  showSendFailureToast(sessionId)
  return true
}
