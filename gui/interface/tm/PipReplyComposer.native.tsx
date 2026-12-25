import { memo, useCallback, useId, useMemo, type ReactNode } from 'react'
import type { Value } from 'one'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import { sfSymbolIcon } from '~/interface/icons/sfSymbolIcon'
import type { SessionRow } from '~/features/tm/zeroSchema'
import type { MobileVoiceRequest } from './useComposerVoice'
import { useSharedMobileComposerSurface } from './SharedMobileComposer'

const WriteIcon = sfSymbolIcon('keyboard')

// the deck places the chat's own glass composer inside the card. drafts and
// dictation keep the shared logic.
// the recipient is already named in the external title.
export const PipReplyComposer = memo(function PipReplyComposer({
  active,
  host,
  hidden,
  lift,
  sideInset,
  frameLeftInset,
  frameRightInset,
  sessionId,
  session,
  replyReady,
  onSend,
  onApprove,
  onReject,
  onDone,
  onYouDoIt,
  onStopHere,
  morphProgress,
  restActions,
  voiceRequest,
}: {
  active: boolean
  host?: string
  // the presented card takes no reply (a screen, a share with no chat): draw nothing over it.
  hidden: boolean
  // distance from the screen bottom up to the composer, and its side inset: the
  // deck puts it inside the card's frame.
  lift: number
  sideInset: number
  frameLeftInset: number
  frameRightInset: number
  // the chat session replies go to; a card that routes its own replies has none.
  sessionId?: string
  session?: SessionRow
  replyReady?: boolean
  onSend: (text: string) => Promise<void> | void
  onApprove?: () => void
  onReject?: () => void
  onDone?: () => void
  onYouDoIt?: () => void
  onStopHere?: () => void
  morphProgress?: Value<number>
  restActions?: ReactNode
  // starts dictating as the bar arrives
  voiceRequest?: MobileVoiceRequest
}) {
  const surfaceId = useId()
  const connection = useTeamMachineConnectionValue()
  const resolvedSessionId = sessionId || `pip-reply:${surfaceId}`
  const submit = useCallback(async (_sessionId: string, text: string) => {
    await onSend(text)
  }, [onSend])
  const reactions = useMemo(() => ({ onApprove, onReject, onDone, onYouDoIt, onStopHere }), [onApprove, onDone, onReject, onStopHere, onYouDoIt])
  const surface = useMemo(() => ({
    active,
    host,
    hidden,
    priority: 100,
    overlay: true,
    placed: true,
    morphProgress,
    // drafts and dictation key on the owner, so each sender keeps its own.
    sessionId: resolvedSessionId,
    session,
    connected: connection.status === 'live',
    connectionStatus: connection.status,
    restingLift: lift,
    sideInset,
    frameLeftInset,
    frameRightInset,
    maxInputLines: 4,
    appearance: 'glass' as const,
    idleSingleLine: true,
    externalPayloadReady: replyReady,
    reactions,
    restActions: restActions ? { write: <WriteIcon size={20} />, content: restActions } : undefined,
    voiceRequest,
    onSubmit: submit,
  }), [voiceRequest, restActions, active, host, hidden, connection.status, reactions, replyReady, frameLeftInset, frameRightInset, lift, morphProgress, resolvedSessionId, session, submit, sideInset])
  useSharedMobileComposerSurface(`pip-reply:${surfaceId}`, surface)
  return null
})
