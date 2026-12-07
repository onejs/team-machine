import type { TeamMachineCommands } from '~/features/tm/store'
import { StoppedReplyError } from '~/features/tm/useTeamMachineActions'
import { hideFeedback, showFeedback } from '~/interface/platform/toastFeedback'
import { showBackgroundSendFailure } from './mobile/sendFailureToast'

function chooseStoppedReply(): Promise<'resume' | 'parent' | undefined> {
  return new Promise((resolve) => {
    const choose = (choice: 'resume' | 'parent') => {
      resolve(choice)
      hideFeedback()
    }
    showFeedback('Agent stopped', {
      durationMs: 7000,
      action: { label: 'Resume', dismissOnPress: false, onPress: () => choose('resume') },
      secondaryAction: { label: 'Parent', dismissOnPress: false, onPress: () => choose('parent') },
      onDismiss: () => resolve(undefined),
    })
  })
}

export function deliverReply(commands: TeamMachineCommands, sessionId: string, text: string) {
  // keep the draft until a pending message exists to carry a delivery failure.
  return new Promise<void>((resolve, reject) => {
    let accepted = false
    void commands.sendReply(sessionId, text, chooseStoppedReply, () => {
      accepted = true
      resolve()
    })
      .then(resolve, (error: unknown) => {
        if (error instanceof StoppedReplyError) {
          if (error.message && !showBackgroundSendFailure(sessionId)) showFeedback(error.message)
        } else if (accepted) {
          showBackgroundSendFailure(sessionId)
        }
        reject(error)
      })
  })
}
