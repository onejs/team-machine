import { systemColor } from 'one'
import { iOS } from 'one/ios'
import { memo, useCallback, useEffect, useInsertionEffect, useRef, useState } from 'react'
import { Alert } from '~/interface/platform/alert'
import type { PolicyUpdate } from '~/features/tm/fleetPolicy'
import { useOwnerStatusDraft } from '~/features/policy/ownerStatusModel'
import { useVoiceTranscription } from '../useVoiceTranscription.native'
import {
  applyVoiceCaptureManualEdit,
  applyVoiceCaptureTranscript,
  createVoiceCaptureSession,
  type VoiceCaptureSession,
} from '../voiceDraftModel'
import { showMiniToast } from './MiniToast'
import { NativeFormSheet } from '../NativeFormSheet.ios'

const Swift = iOS
const OWNER_STATUS_VOICE_ID = 'owner-status-sheet'

type ConfirmAction = {
  label: string
  disabled: boolean
  testID?: string
  onPress: () => void
}

export const OwnerStatusSheet = memo(function OwnerStatusSheet({
  open,
  onOpenChange,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
}) {
  const [confirm, setConfirm] = useState<ConfirmAction | undefined>()

  return (
    <NativeFormSheet
      open={open}
      onOpenChange={onOpenChange}
      title="Status Notes"
      closeLabel="Done"
      closeTestID="owner-status-close"
      confirm={confirm}
    >
      <OwnerStatusSheetBody
        open={open}
        onConfirmChange={setConfirm}
      />
    </NativeFormSheet>
  )
})

const OwnerStatusSheetBody = memo(function OwnerStatusSheetBody({
  open,
  onConfirmChange,
}: {
  open: boolean
  onConfirmChange: (action: ConfirmAction) => void
}) {
  const {
    policies,
    standing,
    loading,
    editing,
    topic,
    setTopic,
    body,
    bodyRef,
    setBody,
    saving,
    error,
    setError,
    resetDraft,
    save,
    remove,
    canSave: draftReady,
  } = useOwnerStatusDraft()
  const voiceCaptureRef = useRef<VoiceCaptureSession | null>(null)

  const voice = useVoiceTranscription({
    sessionId: OWNER_STATUS_VOICE_ID,
    ownerKey: OWNER_STATUS_VOICE_ID,
    onTranscript: (liveText) => {
      const capture = voiceCaptureRef.current
      if (!capture) return
      setBody(applyVoiceCaptureTranscript(capture, liveText))
    },
    onFinish: (finalText) => {
      const capture = voiceCaptureRef.current
      voiceCaptureRef.current = null
      if (!capture || !finalText) return
      setBody(applyVoiceCaptureTranscript(capture, finalText))
    },
    onError: (message) => {
      voiceCaptureRef.current = null
      setError(message)
    },
  })

  useEffect(() => {
    if (open) {
      resetDraft(undefined)
      return
    }
    voiceCaptureRef.current = null
    void voice.cancel()
  }, [open, resetDraft])

  const handleBodyChange = useCallback((next: string) => {
    setBody(next)
    if (voiceCaptureRef.current) {
      applyVoiceCaptureManualEdit(voiceCaptureRef.current, next)
    }
  }, [setBody])

  const toggleVoice = useCallback(async () => {
    setError('')
    if (voice.isRecording) {
      await voice.stop({ waitForTranscript: true })
      return
    }
    if (voice.isBusy) return
    voiceCaptureRef.current = createVoiceCaptureSession(OWNER_STATUS_VOICE_ID, bodyRef.current)
    await voice.start()
  }, [voice])

  const handleSave = async () => {
    if (voice.isRecording) {
      const finalText = await voice.stop({ waitForTranscript: true })
      if (finalText && voiceCaptureRef.current) {
        setBody(applyVoiceCaptureTranscript(voiceCaptureRef.current, finalText))
        voiceCaptureRef.current = null
      }
    }
    if (await save()) showMiniToast('Status note saved')
  }

  const handleRemove = (update: PolicyUpdate) => {
    Alert.alert('Remove status note?', 'Your agents will see it was cleared on their next turn.', [
      { text: 'Cancel', style: 'cancel' },
      {
        text: 'Remove',
        style: 'destructive',
        onPress: () => void remove(update).then((removed) => {
          if (removed) showMiniToast('Status note removed')
        }),
      },
    ])
  }

  const canSave = draftReady && !voice.isBusy
  const voiceLabel = {
    idle: 'Dictate',
    starting: 'Starting mic…',
    loading: 'Listening · Loading model…',
    recording: 'Stop dictation',
    stopping: 'Transcribing…',
  }[voice.phase]

  const handleSaveRef = useRef(handleSave)
  useInsertionEffect(() => {
    handleSaveRef.current = handleSave
  }, [handleSave])

  const confirmLabel = saving ? 'Saving' : editing ? 'Update' : 'Save'
  const confirmDisabled = !canSave
  useEffect(() => {
    onConfirmChange({
      label: confirmLabel,
      disabled: confirmDisabled,
      testID: 'owner-status-save',
      onPress: () => void handleSaveRef.current(),
    })
  }, [confirmDisabled, confirmLabel, onConfirmChange])

  return (
      <Swift.List testID="owner-status-sheet" listStyle="insetGrouped" style={{ flex: 1 }}>
        <Swift.Section title={editing ? `Editing ${editing.topic}` : 'New standing status'}>
          <Swift.TextField
            testID="owner-status-input"
            text={body}
            onTextChange={handleBodyChange}
            prompt="e.g. Run tests before pushing"
            axis="vertical"
            swiftStyle={{ lineLimitWithClosedRange: { limit: { lower: 2, upper: 8 } } }}
          />
          {!editing ? (
            <Swift.TextField
              testID="owner-status-topic"
              text={topic}
              onTextChange={setTopic}
              prompt="Label (optional)"
            />
          ) : null}
          <Swift.Button
            testID="owner-status-voice"
            label={voiceLabel}
            systemImage={voice.isRecording ? 'stop.circle.fill' : 'mic.fill'}
            buttonRole={voice.isRecording ? 'destructive' : undefined}
            swiftStyle={voice.isBusy ? DISABLED : undefined}
            onPress={() => void toggleVoice()}
          />
          {editing ? (
            <Swift.Button
              testID="owner-status-new"
              label="Add a new note instead"
              systemImage="plus.circle"
              onPress={() => resetDraft(undefined)}
            />
          ) : null}
          {error ? (
            <Swift.Text text={error} swiftStyle={{ foregroundStyle: systemColor.systemRed }} />
          ) : null}
        </Swift.Section>

        <Swift.Section title="Active">
          {!policies ? (
            <Swift.Text
              text={loading ? 'Loading status notes…' : 'Connect to a daemon to edit status notes.'}
              swiftStyle={{ foregroundStyle: systemColor.secondaryLabel }}
            />
          ) : standing.length === 0 ? (
            <Swift.Text
              text="No active standing notes"
              swiftStyle={{ foregroundStyle: systemColor.secondaryLabel }}
            />
          ) : (
            standing.map((item) => {
              const selected = editing?.id === item.id
              return (
                <Swift.SwipeActions key={item.id}>
                  <Swift.Button
                    testID={`owner-status-item-${item.id}`}
                    onPress={() => resetDraft(selected ? undefined : item)}
                    swiftStyle={{ buttonStyle: 'plain' }}
                  >
                    <Swift.HStack spacing={10}>
                      <Swift.VStack alignment="leading" spacing={3}>
                        <Swift.Text
                          text={item.topic}
                          swiftStyle={{ font: 'caption', foregroundStyle: systemColor.secondaryLabel }}
                        />
                        <Swift.Text
                          text={item.text}
                          swiftStyle={{ font: 'body', foregroundStyle: systemColor.label }}
                        />
                      </Swift.VStack>
                      <Swift.Spacer />
                      {selected ? (
                        <Swift.Image
                          systemName="checkmark.circle.fill"
                          swiftStyle={{ foregroundStyle: systemColor.systemBlue }}
                        />
                      ) : null}
                    </Swift.HStack>
                  </Swift.Button>
                  <Swift.SwipeActions.Actions edge="trailing">
                    <Swift.Button
                      label="Remove"
                      systemImage="trash"
                      // the destructive role makes ios delete the row itself, which breaks a section losing its last row
                      swiftStyle={{ tint: systemColor.systemRed }}
                      onPress={() => handleRemove(item)}
                    />
                  </Swift.SwipeActions.Actions>
                </Swift.SwipeActions>
              )
            })
          )}
        </Swift.Section>
      </Swift.List>
  )
})

const DISABLED = { disabled: true } as const
