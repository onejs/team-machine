import { memo, useCallback, useContext, useMemo } from 'react'
import { useSafeAreaInsets } from 'one'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { XIcon } from '~/interface/icons/phosphor/XIcon'
import { finishMobileVoiceRecording, useIsMobileVoiceRecording } from './mobileVoiceActivity'
import { dismissMobileKeyboard } from './mobile/keyboardControl'
import { ShellBottomInset } from './mobile/next/shellListMargin'
import { useSharedMobileComposerSurface } from './SharedMobileComposer'
import type { PipVoice } from './usePipVoice.native'
import './mobile-composer-chrome.css'

const FLOATING_VOICE_SIDE_INSET = 12

// register a temporary owner of the one composer, above both PiP decks. it
// retargets the composer on screen in place (SharedMobileComposer `retarget`);
// the lift below places it cleanly in the bottom accessory slot above the tab
// bar when no composer is on screen.
export const FloatingVoiceComposer = memo(function FloatingVoiceComposer({ voice, session, title, onClose }: {
  voice: PipVoice
  // the session the words go to, when they go to one: a closed one says so
  // before the mic opens.
  session?: SessionRow
  title?: string
  onClose?: () => void
}) {
  const connection = useTeamMachineConnectionValue()
  const insets = useSafeAreaInsets()
  const tabBar = useContext(ShellBottomInset)
  const recording = useIsMobileVoiceRecording(voice.sessionId)
  const closeVoice = voice.close
  const submitVoice = voice.submit
  const close = useCallback(() => {
    dismissMobileKeyboard()
    void finishMobileVoiceRecording(voice.sessionId)
    closeVoice()
    onClose?.()
  }, [closeVoice, onClose, voice.sessionId])
  const submit = useCallback(async (_sessionId: string, text: string) => {
    await submitVoice(text)
    onClose?.()
  }, [onClose, submitVoice])
  const restingLift = tabBar > insets.bottom ? tabBar + 8 : Math.max(insets.bottom + 8, 16)
  const surface = useMemo(() => ({
    active: voice.active,
    priority: 100,
    overlay: true,
    voiceActive: voice.active,
    sessionId: voice.sessionId,
    session,
    connected: connection.status === 'live',
    connectionStatus: connection.status,
    appearance: 'glass' as const,
    idleSingleLine: false,
    maxInputLines: 4,
    restingLift,
    sideInset: FLOATING_VOICE_SIDE_INSET,
    annotateVoice: false,
    hideVoiceCancel: true,
    voiceRequests: voice.requests,
    onVoiceRequestComplete: voice.complete,
    floatingTargetContent: (
      <ComposerVoiceTarget
        title={title}
        recording={recording}
        exitLabel="Save and close dictation"
        onExit={close}
      />
    ),
    onSubmit: submit,
  }), [close, connection.status, recording, restingLift, session, submit, title, voice.active, voice.complete, voice.requests, voice.sessionId])
  useSharedMobileComposerSurface(`voice:${voice.surfaceId}`, surface)
  return null
})

// compact target pill inside the glass floating voice composer's bottom row:
// shows a live recording dot, the recipient name, and a single close button.
const ComposerVoiceTarget = memo(function ComposerVoiceTarget({
  title,
  recording,
  exitLabel,
  onExit,
}: {
  title?: string
  recording: boolean
  exitLabel: string
  onExit: () => void
}) {
  return (
    <div className="tm-composer-voice-target">
      {recording ? <span className="tm-composer-voice-dot" aria-hidden="true" /> : null}
      {title ? <span className="tm-composer-voice-prefix">To</span> : null}
      <span className="tm-composer-voice-label">{title || 'Dictation'}</span>
      <button
        type="button"
        className="tm-composer-voice-exit"
        aria-label={exitLabel}
        data-testid="mobile-composer-exit-draft"
        onClick={onExit}
      >
        <XIcon size={12} color="color10" />
      </button>
    </div>
  )
})
