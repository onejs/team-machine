import { sessionStatus } from '~/features/tm/sessionView'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { Alert } from '~/interface/platform/alert'

// codex moves a running turn to the new model or effort. the others finish the
// turn first, so a working one asks whether to wait for that or stop it now.
export function confirmLiveChange(session: SessionRow, apply: (interrupt: boolean) => void) {
  if (sessionStatus(session) !== 'working' || session.harness === 'codex') return apply(false)
  Alert.alert('Change it now?', 'The agent is working. The change can start with its next turn, or stop this one and continue with it.', [
    { text: 'Next Turn', onPress: () => apply(false), isPreferred: true },
    { text: 'Stop and Continue', onPress: () => apply(true) },
    { text: 'Cancel', style: 'cancel' },
  ])
}
