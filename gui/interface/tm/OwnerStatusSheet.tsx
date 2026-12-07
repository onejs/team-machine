import { Check, Mic, Plus, Square, Trash2 } from '~/interface/icons/lucide'
import { memo, useEffect, useRef } from 'react'
import { style, systemColor } from 'one'
import * as UI from 'one/ui'
import { useTeamMachineCommands, useTeamMachineConnection } from '~/features/tm/store'
import { Dialog } from '~/ui/Dialog'
import { DialogField } from '~/ui/DialogField'
import { useOwnerStatusDraft } from '~/features/policy/ownerStatusModel'
import { IS_MACOS } from '~/features/tm/platform'
import { column, fill, row, singleLine, textSize } from '../layout'
import { hairline, useShadowScheme } from './style'
import { useVoiceTranscription } from './useVoiceTranscription'

const OWNER_STATUS_VOICE_ID = 'owner-status-sheet'

const sheet = style(column, { gap: 'var(--c-space-3)' })

const popoverPopup = style(column, {
  boxSizing: 'border-box',
  width: 360,
  padding: 14,
  gap: 'var(--c-space-3)',
  borderRadius: IS_MACOS ? 0 : 12,
  backgroundColor: IS_MACOS ? 'transparent' : 'var(--color2)',
  borderWidth: IS_MACOS ? 0 : 1,
  borderStyle: 'solid',
  borderColor: 'var(--color5)',
  boxShadow: IS_MACOS ? 'none' : '0 10px 30px rgba(0, 0, 0, 0.24)',
  outlineStyle: 'none',
})

const popoverHeader = style(column, {
  gap: 2,
})

const popoverTitle = style(textSize[4], { fontWeight: '600', color: IS_MACOS ? systemColor.label : 'var(--color12)' })
const popoverSubtitle = style(textSize[2], { color: IS_MACOS ? systemColor.secondaryLabel : 'var(--color10)' })

const popoverSave = style(row, {
  alignItems: 'center',
  justifyContent: 'center',
  padding: '5px 14px',
  borderRadius: 'var(--c-radius-4)',
  backgroundColor: { default: 'var(--accent9)', hover: 'var(--accent10)' },
  color: '#ffffff',
  fontSize: 12,
  fontWeight: '600',
  flexShrink: 0,
})

const popoverSaveDisabled = style(row, {
  alignItems: 'center',
  justifyContent: 'center',
  padding: '5px 14px',
  borderRadius: 'var(--c-radius-4)',
  backgroundColor: 'var(--color5)',
  color: 'var(--color9)',
  fontSize: 12,
  fontWeight: '600',
  flexShrink: 0,
})

const field = style({
  boxSizing: 'border-box',
  width: '100%',
  margin: 0,
  borderWidth: 0,
  outlineStyle: 'none',
  backgroundColor: 'transparent',
  fontFamily: 'var(--f-family)',
  color: 'var(--color11)',
})

const topicInput = style(field, fill, { fontSize: 13, padding: '8px 10px' })

const bodyInput = style(field, {
  display: 'block',
  fontSize: 14,
  lineHeight: '20px',
  minHeight: 84,
  maxHeight: 180,
  padding: '10px 10px 6px',
  fieldSizing: 'content',
})

const editingRow = style(row, { alignItems: 'center', gap: 'var(--c-space-2)' })

const editingLabel = style(textSize[2], fill, { fontWeight: '600', color: 'var(--color11)' })

const quietLabel = style(textSize[2], { color: 'var(--color10)' })

const newNote = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-1)',
  padding: 'var(--c-space-1) var(--c-space-2)',
  borderRadius: 'var(--c-radius-3)',
  backgroundColor: { default: 'transparent', hover: 'var(--color3)' },
})

const fieldBody = style(column, fill, { width: '100%' })

const fieldFooter = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2)',
  padding: '0 var(--c-space-2) var(--c-space-2)',
})

const voice = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-1-5)',
  padding: 'var(--c-space-1-5) var(--c-space-2-5)',
  borderRadius: 'var(--c-radius-4)',
  backgroundColor: { default: 'transparent', hover: 'var(--color3)', active: 'var(--color4)' },
})

const voiceUnavailable = style(voice, { color: 'var(--color8)' })

const voiceRecording = style(voice, { backgroundColor: 'var(--red3)' })

const voiceLabel = style(textSize[2], { fontWeight: '500', color: 'var(--color11)' })

const voiceLabelRecording = style(voiceLabel, { color: 'var(--red10)' })

const errorText = style(textSize[2], { color: 'var(--red10)' })

const activeList = style(column, { gap: 'var(--c-space-1-5)' })

const activeTitle = style(textSize[2], { fontWeight: '600', color: IS_MACOS ? systemColor.secondaryLabel : 'var(--color10)' })

const activeEmpty = style(textSize[2], { color: IS_MACOS ? systemColor.secondaryLabel : 'var(--color9)' })

const activeScroll = style(activeList, { maxHeight: 220, overflowY: 'auto' })

const note = style(row, {
  alignItems: 'center',
  gap: 'var(--c-space-2)',
  padding: 'var(--c-space-2) var(--c-space-3)',
  borderRadius: 'var(--c-radius-4)',
  borderWidth: 1,
  borderStyle: 'solid',
  backgroundColor: { default: 'var(--color2)', hover: 'var(--color3)' },
})

const noteSelected = style(note, { borderColor: 'var(--color8)', backgroundColor: 'var(--color3)' })

const noteText = style(column, fill, { gap: 'var(--c-space-0-5)' })

const noteTopic = style(textSize[1], singleLine, { fontWeight: '600', color: 'var(--color10)' })

const noteBody = style(textSize[3], { color: 'var(--color12)' })

const removeNote = style(column, {
  padding: 'var(--c-space-1-5)',
  borderRadius: 'var(--c-radius-3)',
  backgroundColor: { default: 'transparent', hover: 'var(--red3)' },
})

export const OwnerStatusSheet = memo(function OwnerStatusSheet({
  open,
  onOpenChange,
  anchor,
}: {
  open: boolean
  onOpenChange: (open: boolean) => void
  anchor?: HTMLElement | null
}) {
  const scheme = useShadowScheme()
  const commands = useTeamMachineCommands()
  const { connection } = useTeamMachineConnection()
  const connected = connection.status === 'live'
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
  const dictation = useVoiceTranscription({
    sessionId: OWNER_STATUS_VOICE_ID,
    ownerKey: OWNER_STATUS_VOICE_ID,
    transcribe: commands.transcribeVoice,
    onError: setError,
  })
  const voicePhase = dictation.phase
  const inputRef = useRef<HTMLTextAreaElement | null>(null)

  useEffect(() => {
    if (open) {
      resetDraft(undefined)
      setTimeout(() => inputRef.current?.focus(), 20)
      return
    }
    void dictation.cancel()
  }, [open, resetDraft])

  async function toggleVoice() {
    if (dictation.getPhase() === 'recording') {
      setError('')
      const text = await dictation.stop()
      await dictation.cancel()
      if (text) {
        const current = bodyRef.current
        setBody(`${current}${current.trim() ? ' ' : ''}${text}`)
      }
      return
    }
    if (dictation.getPhase() !== 'idle' || !connected || !dictation.available) return
    await dictation.start()
  }

  const canSave = draftReady && voicePhase === 'idle'

  const content = (
    <div {...sheet}>
      {!editing ? (
        <DialogField>
          <input
            className={`${topicInput.className} tm-field`}
            data-testid="owner-status-topic"
            value={topic}
            onChange={(event) => setTopic(event.currentTarget.value)}
            placeholder="Label (optional)"
          />
        </DialogField>
      ) : (
        <div {...editingRow}>
          <span {...editingLabel}>Editing {editing.topic}</span>
          <UI.Button {...newNote} onClick={() => resetDraft(undefined)}>
            <Plus size={13} color="color10" />
            <span {...quietLabel}>New note</span>
          </UI.Button>
        </div>
      )}

      <DialogField>
        <div {...fieldBody}>
          <textarea
            className={`${bodyInput.className} tm-field`}
            ref={inputRef}
            data-testid="owner-status-input"
            value={body}
            onChange={(event) => setBody(event.currentTarget.value)}
            placeholder="e.g. Run tests before pushing"
          />
          <div {...fieldFooter}>
            <UI.Button
              {...(voicePhase === 'recording'
                ? voiceRecording
                : connected && dictation.available
                  ? voice
                  : voiceUnavailable)}
              data-testid="owner-status-voice"
              aria-label={voicePhase === 'recording' ? 'Stop dictation' : 'Dictate status note'}
              onClick={() => void toggleVoice()}
            >
              {voicePhase === 'recording' ? (
                <Square size={13} color="red10" />
              ) : (
                <Mic size={14} color="color11" />
              )}
              <span {...(voicePhase === 'recording' ? voiceLabelRecording : voiceLabel)}>
                {voicePhase === 'recording'
                  ? 'Stop'
                  : voicePhase === 'stopping'
                    ? 'Transcribing…'
                    : voicePhase === 'starting'
                      ? 'Starting…'
                      : 'Dictate'}
              </span>
            </UI.Button>
            <div {...fill} />
            {anchor ? (
              <div
                {...(canSave ? popoverSave : popoverSaveDisabled)}
                role="button"
                aria-disabled={!canSave}
                data-testid="owner-status-save"
                onClick={canSave ? () => void save() : undefined}
              >
                <span>{saving ? 'Saving…' : editing ? 'Update' : 'Save'}</span>
              </div>
            ) : null}
          </div>
        </div>
      </DialogField>

      {error ? (
        <span {...errorText} role="alert">
          {error}
        </span>
      ) : null}

      <div {...activeList}>
        <span {...activeTitle}>Active ({standing.length})</span>
        {!policies ? (
          <span {...activeEmpty}>{loading ? 'Loading status notes…' : 'Status notes unavailable.'}</span>
        ) : standing.length === 0 ? (
          <span {...activeEmpty}>No active standing notes yet.</span>
        ) : (
          <div {...activeScroll}>
            {standing.map((item) => {
              const selected = editing?.id === item.id
              return (
                <div
                  {...(selected ? noteSelected : note)}
                  key={item.id}
                  data-tm-clickable
                  data-testid={`owner-status-item-${item.id}`}
                  style={selected ? undefined : { borderColor: hairline(scheme, 0.08) }}
                  onClick={() => resetDraft(selected ? undefined : item)}
                >
                  <div {...noteText}>
                    <span {...noteTopic}>{item.topic}</span>
                    <span {...noteBody}>{item.text}</span>
                  </div>
                  {selected ? <Check size={14} color="color11" /> : null}
                  <UI.Button
                    {...removeNote}
                    data-testid={`owner-status-remove-${item.id}`}
                    aria-label={`Remove ${item.topic}`}
                    onClick={(event) => {
                      event.stopPropagation()
                      void remove(item)
                    }}
                  >
                    <Trash2 size={14} color="color10" />
                  </UI.Button>
                </div>
              )
            })}
          </div>
        )}
      </div>
    </div>
  )

  if (anchor) {
    return (
      <UI.Popover.Root open={open} onOpenChange={onOpenChange} anchor={anchor}>
        <UI.Popover.Popup {...popoverPopup} side="bottom" align={IS_MACOS ? 'end' : 'start'} sideOffset={6} data-testid="owner-status-popover">
          <div {...popoverHeader}>
            <UI.Popover.Title {...popoverTitle}>Status notes</UI.Popover.Title>
            <span {...popoverSubtitle}>Added to your agents on their next turn.</span>
          </div>
          {content}
        </UI.Popover.Popup>
      </UI.Popover.Root>
    )
  }

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="Status notes"
      subtitle="Added to your agents on their next turn."
      width={520}
      primary={{
        label: saving ? 'Saving…' : editing ? 'Update' : 'Save',
        disabled: !canSave,
        onPress: () => void save(),
      }}
    >
      {content}
    </Dialog>
  )
})
