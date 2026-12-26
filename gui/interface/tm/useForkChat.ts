import { One } from 'one'
import { useTeamMachineCommands } from '~/features/tm/store'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { Alert } from '~/interface/platform/alert'
import { hideFeedback, showFeedback } from '~/interface/platform/toastFeedback'
import { stashComposerDraft } from './composerDrafts'
import { useStableCallback } from './useStableCallback'

export type ForkChat = (seq: number, text: string, rewind: boolean) => void

// opens a new chat that ends just before one of the person's messages, with that
// message ready to edit. a rewind takes over from the chat it came from, which closes.
// only claude can carry on from an earlier point.
export function useForkChat(session: SessionRow | undefined, onForked: (sessionId: string) => void) {
  const { respawnSession } = useTeamMachineCommands()
  const fork = useStableCallback((...[seq, text, rewind]: Parameters<ForkChat>) => {
    if (!session) return
    void One.Haptics.impact('soft')
    showFeedback(rewind ? 'Rewinding the chat' : 'Forking the chat', { durationMs: 60_000 })
    respawnSession(session, { resume: true, confirmResume: true, forkBefore: seq, keepOriginal: !rewind }).then(
      ({ new_id }) => {
        hideFeedback()
        stashComposerDraft(new_id, { draft: text, attachments: [] })
        onForked(new_id)
      },
      (error) => {
        hideFeedback()
        Alert.alert(rewind ? 'Could not rewind the chat' : 'Could not fork the chat', error instanceof Error ? error.message : String(error))
      },
    )
  })
  return session?.harness === 'claude' ? fork : undefined
}
