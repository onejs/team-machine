import { style } from 'one'
import { memo, useEffect, useRef, useState, type ReactNode } from 'react'
import { listenToComposerFiles } from './composerFiles'
import type { ComposerInputHandle } from './composerInputContract'
import { TEXTAREA_LINE_HEIGHT, type Attachment } from './composerModel'
import { MobileComposerChrome } from './MobileComposerChrome'
import { mobileComposerTextInputBehavior } from './mobileComposerModel'
import { useComposer, type ComposerProps } from './useComposer'
import { ComposerSendButton } from './ComposerChrome'
import { composerError, ComposerMetaButton } from './composerParts'
import { RefreshCw } from '~/interface/icons/lucide'

// the iPhone's pill composer drawn from the composer's state and actions
// (useComposer), docked by the page it sits in: a phone-width browser's chat
const SIDE_INSET = 12

export const PhoneComposer = memo(function PhoneComposer({
  corner,
  trailing,
  controlsLeading,
  onHeight,
  ...props
}: ComposerProps & {
  // the pill's leading controls, as the chat's terminal button is on iPhone
  corner?: ReactNode
  // beside the send button, as the chat's ⋮ menu is on iPhone
  trailing?: ReactNode
  // ahead of the pill's trailing controls
  controlsLeading?: ReactNode
  onHeight?: (height: number) => void
}) {
  const composer = useComposer(props)
  const { session } = props
  const { sessionId, draft, attachments, send, stop, voice } = composer
  const inputRef = useRef<ComposerInputHandle>(null)
  const [focused, setFocused] = useState(false)
  const [singleLine, setSingleLine] = useState(true)
  // the chrome hangs from the bottom of its box, so the box takes the chrome's height
  const [height, setHeight] = useState(0)
  const hasDraft = !!draft.trim()
  const removeAttachments = (removed: readonly Attachment[]) => removed.forEach(composer.attachment.remove)
  const box = useRef<HTMLDivElement>(null)
  const addFiles = composer.attachment.addFiles
  useEffect(() => {
    const element = box.current
    if (element) return listenToComposerFiles(element, addFiles, () => {})
  }, [addFiles])
  return (
    <>
    {composer.error && <div {...errorRow}>
      <span {...composerError} role="status">{composer.error}</span>
      {composer.retry && <ComposerMetaButton icon={RefreshCw} label="Retry" onPress={composer.retry} />}
    </div>}
    <div {...dock} ref={box} style={{ height }}>
    <MobileComposerChrome
      onComposerHeight={(next) => {
        setHeight(next)
        onHeight?.(next)
      }}
      onChromeOverhangChange={() => {}}
      attachments={attachments}
      removeAttachments={removeAttachments}
      openAttachment={() => {}}
      canPreviewAttachment={() => false}
      floatingTargetContent={corner}
      sendLeadingContent={trailing || stop ? <>{trailing}{stop && <ComposerSendButton action={stop} />}</> : undefined}
      controlsLeadingContent={controlsLeading}
      modelSession={session}
      collapsed={!focused && !hasDraft && !attachments.length}
      canAttach
      onAttach={composer.attachment.pickFiles}
      onClearDraft={() => composer.updateDraft('')}
      voiceRecording={voice.recording}
      voiceBusy={voice.busy}
      voiceButtonDisabled={voice.disabled}
      handleVoiceAccessibilityPress={voice.toggle}
      handleVoicePressIn={voice.pressIn}
      handleVoicePressOut={voice.pressOut}
      voiceVisuallyActive={voice.visuallyActive}
      voicePhase={voice.phase}
      onCancelVoice={voice.cancel}
      inputIsSingleLine={singleLine}
      inputRef={inputRef}
      sessionId={sessionId}
      hasDraft={hasDraft}
      mentionQuery={null}
      onCompleteMention={() => {}}
      commandDraft={focused ? draft : null}
      agentCommands={session?.agent_commands}
      onCompleteCommand={composer.commands.complete}
      onInputSelectionChange={() => {}}
      updateDraft={composer.updateDraft}
      handleInputLayout={(height) => setSingleLine(height <= TEXTAREA_LINE_HEIGHT * 1.5)}
      onInputFocus={() => setFocused(true)}
      onInputBlur={() => setFocused(false)}
      onInputTouchStart={() => {}}
      onInputTouchEnd={() => {}}
      onInputTouchCancel={() => {}}
      hasSendTarget={!!session}
      textInputBehavior={mobileComposerTextInputBehavior(session, draft)}
      placeholder={composer.placeholder}
      maxInputLines={4}
      sendMenuPayloadAvailable={false}
      sendMenuTriggerAction="longPress"
      sendButtonActionAvailable={send.enabled}
      sendButtonBg={send.enabled ? 'systemBlue' : 'transparent'}
      sendButtonColor={send.enabled ? 'white' : 'color9'}
      mode={session?.awaiting_answer ? 'Answer' : 'Send'}
      handleSendPress={send.press}
      appearance="glass"
      sideInset={SIDE_INSET}
    />
    </div>
    </>
  )
})

const dock = style({ position: 'relative', flexShrink: 0, width: '100%' })
const errorRow = style({ display: 'flex', flexDirection: 'row', alignItems: 'center', gap: 8, paddingInline: SIDE_INSET })
