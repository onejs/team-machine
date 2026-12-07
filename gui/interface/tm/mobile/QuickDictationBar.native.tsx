import { One } from 'one'
import { memo, useCallback, useEffect, useRef, useSyncExternalStore } from 'react'
import { useSession } from '~/features/session/useSession'
import { useTeamMachineCommands } from '~/features/tm/store'
import { FloatingVoiceComposer } from '../FloatingVoiceComposer'
import { usePipVoice } from '../usePipVoice.native'

// the one open dictation, held outside the overview so opening and closing it
// re-render only the host, never the board and chat behind it.
type QuickDictation = { sessionIds: readonly string[]; title?: string }
let quickDictation: QuickDictation | undefined
const quickDictationListeners = new Set<() => void>()
function setQuickDictation(next: QuickDictation | undefined) {
  quickDictation = next
  quickDictationListeners.forEach((listener) => listener())
}
function subscribeQuickDictation(listener: () => void) {
  quickDictationListeners.add(listener)
  return () => quickDictationListeners.delete(listener)
}

export function openQuickDictation(sessionId: string, title?: string) {
  openMultipleQuickDictation([sessionId], title)
}

export function openMultipleQuickDictation(sessionIds: readonly string[], title?: string) {
  if (!sessionIds.length) return
  void One.Haptics.impact('soft')
  setQuickDictation({ sessionIds, title })
}

const closeQuickDictation = () => setQuickDictation(undefined)

export function useQuickDictationActive(): boolean {
  return useSyncExternalStore(subscribeQuickDictation, () => quickDictation !== undefined)
}

export const QuickDictationHost = memo(function QuickDictationHost() {
  const current = useSyncExternalStore(subscribeQuickDictation, () => quickDictation)
  if (!current) return null
  return (
    <QuickDictationBar
      key={current.sessionIds.join(':')}
      sessionIds={current.sessionIds}
      title={current.title}
      onClose={closeQuickDictation}
    />
  )
})

// dictate to a session without opening it: a row's mic swipe opens the
// floating voice composer straight into listening.
const QuickDictationBar = memo(function QuickDictationBar({
  sessionIds,
  title,
  onClose,
}: {
  sessionIds: readonly string[]
  title?: string
  onClose: () => void
}) {
  const commands = useTeamMachineCommands()
  const sessionId = sessionIds[0]!
  const remaining = useRef(new Set(sessionIds))
  const { session } = useSession(sessionId)
  const sendToSession = useCallback(
    async (text: string) => {
      const results = await Promise.allSettled(
        [...remaining.current].map(async (id) => {
          await commands.sendMessageToSession(id, text)
          remaining.current.delete(id)
        }),
      )
      const failure = results.find((result) => result.status === 'rejected')
      if (failure?.status === 'rejected') throw failure.reason
    },
    [commands],
  )
  const voice = usePipVoice({ sessionId, onSend: sendToSession })
  const { start } = voice

  // open the mic on the way in: the swipe was the press.
  useEffect(() => {
    start()
  }, [start])

  return <FloatingVoiceComposer voice={voice} session={session} title={title} onClose={onClose} />
})
