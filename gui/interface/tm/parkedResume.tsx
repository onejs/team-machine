import { One, style } from 'one'
import * as UI from 'one/ui'
import { useCallback } from 'react'
import { column } from '~/interface/layout'
import { Alert } from '~/interface/platform/alert'
import { useTeamMachineCommands } from '~/features/tm/store'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { PlayGlyph } from './agentPause'

const resumeButton = style(column, { position: 'relative', '--one-hit-slop': 12 })

// the play control on a parked agent's dimmed row: resumes the ended session
// under its own identity without starting a turn. nothing automated nudges it;
// it sits exactly as it was left until the user sends something.
export function ParkedResumeButton({ session, title }: { session: SessionRow; title: string }) {
  const { resumeSession } = useTeamMachineCommands()
  const onPress = useCallback(() => {
    void One.Haptics.impact('soft')
    resumeSession(session).then(
      () => {},
      (error: unknown) => {
        Alert.alert(`Couldn't resume ${title}`, error instanceof Error ? error.message : String(error))
      },
    )
  }, [resumeSession, session, title])
  return (
    <UI.Button
      {...resumeButton}
      data-testid={`overview-parked-resume:${session.id}`}
      aria-label={`Resume ${title}`}
      onClick={onPress}
    >
      <PlayGlyph size={16} color="#34c759" />
    </UI.Button>
  )
}
