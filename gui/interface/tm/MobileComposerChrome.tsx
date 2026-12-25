import { One, type MotionStyle, systemColor, useSystemScheme } from 'one'
import { Gestures, useGesture } from 'one/gestures'
import { Values, useValue } from 'one/values'
import { Skinned } from 'one/skin'
import { createContext, memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode, type Ref, type RefObject } from 'react'
import { useAppSkinId, useDeviceTiltValues, useIsHardwareSkin, type AppSkinId } from '~/interface/skins/skinPref'
import { RETRO_BAR_TEXT, RETRO_INPUT_TEXT } from '~/interface/skins/skinTokens'
import { IS_MACOS } from '~/features/tm/platform'
import { HardwareKeycap } from '~/interface/skins/HardwareKeycap'
import '~/theme/one-ui.css'
import './mobile-composer-chrome.css'
import { generatedThemes } from '~/theme/generatedThemes'
import { ComposerActionMenu } from '~/one-ui/ComposerActionMenu'
import type { VoicePhase } from './voiceCaptureTypes'
import type { MenuAction } from './menuActions'
import { ComposerReactionsMenu } from '~/one-ui/ComposerReactionsMenu'
import { ComposerModelChip } from './ComposerModelChip'
import { useSession } from '~/features/session/useSession'
import { useVoiceMode } from '~/features/voice/voiceMode'
import { showFeedback } from '~/interface/platform/toastFeedback'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { SkinnedGlass } from '~/interface/SkinnedGlass'
import { ComposerTextInput } from './ComposerTextInput'
import { Chip, ChipStrip } from './ChipStrip'
import { useSessionMentionRows } from '~/features/tm/store'
import type { ComposerInputHandle } from './composerInputContract'
import { settle } from './ease'
import { TEXTAREA_FONT_SIZE, TEXTAREA_LINE_HEIGHT, attachmentMarker, slashCommandMatches, type AgentCommand, type Attachment } from './composerModel'
import { ComposerSlashCommands } from './ComposerSlashCommands'
import type { ComposerReactions } from './composerReactions'
import { useDraftMenu, useRecentMessages } from './draftLibrary'
import { RotateCcw } from '~/interface/icons/lucide/icons/RotateCcw'
import { Image as MediaIcon } from '~/interface/icons/lucide'
import { useSize } from '~/interface/useSize'
import { OverflowStrip } from '~/interface/OverflowStrip'
import { useLatestRef } from './useStableCallback'
import { RETRO_CONTROL_SIZE, RetroBarTitle, retroBarButton } from './RetroTimelineChrome'
import { dismissMobileKeyboard } from './mobile/keyboardControl'
import {
  COMPOSER_INPUT_NATIVE_ID,
  MOBILE_TEXTAREA_GLASS_PADDING,
  MOBILE_TEXTAREA_MIN_HEIGHT,
  MOBILE_TEXTAREA_MAX_LINES,
  MOBILE_TEXTAREA_PADDING_TOP,
  MOBILE_TEXTAREA_SINGLE_BOTTOM_PADDING,
  plusMenuNewSessionTarget,
  type AttachSource,
  type MobileComposerGesture,
} from './mobileComposerModel'

// left and right corner capsules share one hang and one height so their
// vertical centers match.
const HAS_GLASS = One.platform !== 'android'
export const COMPOSER_CORNER_GLASS_HEIGHT = 30
export const COMPOSER_CORNER_GLASS_TOP = -27
// the composer's staged-attachments button, handed to whatever owns the left
// glass (the overview's back/terminal pill) so it sits there as a third button.
export const ComposerAttachmentSlot = createContext<ReactNode>(null)
const CONTROL_WIDTH = 38
const CONTROL_HEIGHT = COMPOSER_CORNER_GLASS_HEIGHT
const SEND_SIZE = 34
// the sticky content's top padding, which the card sits under
const CONTENT_TOP = 6
const CONTENT_SIDE = 10
const GLASS_BODY_TOP = 5
const GLASS_BODY_SIDE = 6
const GLASS_BODY_BOTTOM = 5
const GLASS_HARDWARE_BODY_BOTTOM = 7
const GLASS_INPUT_MIN_HEIGHT = 38 + GLASS_BODY_TOP
const GLASS_CONTROLS_ROW = SEND_SIZE + 4
const GLASS_HARDWARE_CONTROLS_ROW = 43
const GLASS_HARDWARE_CARD_PADDING_BOTTOM = 2
const RETRO_REPLY_CONTROLS_HEIGHT = RETRO_CONTROL_SIZE + 12
const GLASS_TOP_FADE_MASK = `linear-gradient(to bottom, transparent 0px, black ${TEXTAREA_LINE_HEIGHT}px)`
const GLASS_OPAQUE_MASK = 'linear-gradient(black, black)'
const GLASS_MORPH_MS = 320
const GLASS_MORPH_EASING = [0.42, 0, 0.58, 1] as const
const MENTION_HEIGHT = { height: 44 }
const MENTION_FADE = 16
const COMMAND_INSET = 18
// the native submenu offers the full sheet after these recent drafts.
const RECENT_DRAFT_LIMIT = 5

export function restingGlassComposerHeight(skin: AppSkinId) {
  if (skin === 'retro') return CONTENT_TOP + GLASS_INPUT_MIN_HEIGHT + RETRO_REPLY_CONTROLS_HEIGHT
  return CONTENT_TOP + GLASS_INPUT_MIN_HEIGHT + (
    skin === 'hardware' || skin === 'chrome' ? GLASS_HARDWARE_BODY_BOTTOM : GLASS_BODY_BOTTOM
  )
}

type RampColor = 'color1' | 'color3' | 'color8' | 'color9' | 'color10' | 'color11' | 'color12'

type SendMenuItem = {
  id: string
  title: string
  subtitle?: string
  disabled?: boolean
  children?: SendMenuItem[]
  childrenTitle?: string
  payload?: 'required' | 'optional'
}

type SendMenu = {
  label?: string
  items: SendMenuItem[]
  newSession?: { title: string; items: SendMenuItem[] }
}

type WorkflowMenu = {
  items: { id: string; title: string; subtitle?: string; disabled?: boolean }[]
}

type TextInputBehavior = {
  autoCapitalize: 'none' | 'sentences' | 'words' | 'characters'
  autoCorrect: boolean
  spellCheck: boolean
}

export const MobileComposerChrome = memo(function MobileComposerChrome({
  composerMotion,
  sendSwipeMotion,
  composerDragGesture,
  onComposerHeight,
  onRestingLayout,
  onChromeOverhangChange,
  attachments,
  heldMailNotice,
  removeAttachments,
  openAttachment,
  canPreviewAttachment,
  floatingTargetContent,
  floatingCenterContent,
  sendLeadingContent,
  controlsLeadingContent,
  collapsed,
  canAttach,
  onAttach,
  draftLabel,
  onExitDraft,
  onClearDraft,
  onUndoClearDraft,
  onReopenDraft,
  onStartDraft,
  onOpenDraft,
  onShowAllDrafts,
  onOpenRecentMessage,
  voiceRecording,
  voiceBusy,
  voiceButtonDisabled,
  handleVoiceAccessibilityPress,
  handleVoicePressIn,
  handleVoicePressOut,
  voiceVisuallyActive,
  inputIsSingleLine,
  conformanceInputState,
  inputRef,
  sessionId,
  hasDraft,
  updateDraft,
  mentionQuery,
  onCompleteMention,
  commandDraft,
  agentCommands,
  onCompleteCommand,
  onInputSelectionChange,
  handleInputLayout,
  onInputFocus,
  onInputBlur,
  onInputTouchStart,
  onInputTouchEnd,
  onInputTouchCancel,
  hasSendTarget,
  textInputBehavior,
  placeholder,
  maxInputLines = MOBILE_TEXTAREA_MAX_LINES,
  sendSwipeGesture,
  sendMenu,
  sendMenuPayloadAvailable,
  sendMenuTriggerAction,
  onSendMenuSelect,
  workflowMenu,
  onWorkflowSelect,
  sendButtonActionAvailable,
  sendButtonBg,
  sendButtonColor,
  showSendWhenCollapsed = false,
  onCreateSession,
  mode,
  handleSendPress,
  voicePhase,
  onCancelVoice,
  hideVoiceCancel = false,
  appearance = 'default',
  reactions,
  modelSession,
  sideInset,
  restActions,
}: {
  // the native dock's keyboard and swipe motion; a page-docked composer has none
  composerMotion?: MotionStyle
  sendSwipeMotion?: MotionStyle
  composerDragGesture?: MobileComposerGesture
  // the sticky content's height: the card plus its top padding
  onComposerHeight: (height: number) => void
  onRestingLayout?: () => void
  // how far the corner chrome reaches above the sticky content
  onChromeOverhangChange: (overhang: number) => void
  attachments: Attachment[]
  heldMailNotice?: { count: number; onSend: () => void; onClear: () => void }
  removeAttachments: (attachments: readonly Attachment[]) => void
  openAttachment: (attachment: Attachment) => void
  canPreviewAttachment: (attachment: Attachment) => boolean
  floatingTargetContent?: ReactNode
  floatingCenterContent?: ReactNode
  sendLeadingContent?: ReactNode
  // ahead of the trailing controls, as the Mac's chat chips are
  controlsLeadingContent?: ReactNode
  collapsed: boolean
  canAttach: boolean
  onAttach: (source: AttachSource) => void
  // when set, the composer is editing a saved draft: the left corner shows this
  // "Draft N" chip in place of the target, and its × runs onExitDraft.
  draftLabel?: string
  onExitDraft?: () => void
  onClearDraft: () => void
  // set right after a clear, until typing resumes: the clear button turns into undo.
  onUndoClearDraft?: () => void
  onReopenDraft?: () => void
  // the draft library, where a draft editor exists to open
  onStartDraft?: () => void
  onOpenDraft?: (id: string) => void
  onShowAllDrafts?: () => void
  onOpenRecentMessage?: (id: string) => void
  voiceRecording: boolean
  voiceBusy: boolean
  voiceButtonDisabled: boolean
  handleVoiceAccessibilityPress: () => void
  handleVoicePressIn: () => void
  handleVoicePressOut: (heldMs: number) => void
  voiceVisuallyActive: boolean
  inputIsSingleLine: boolean
  conformanceInputState?: 'voice-transcript-review' | 'multiline-cap'
  inputRef: RefObject<ComposerInputHandle | null>
  sessionId: string
  hasDraft: boolean
  mentionQuery: string | null
  onCompleteMention: (name: string) => void
  commandDraft: string | null
  agentCommands?: readonly AgentCommand[] | null
  onCompleteCommand: (name: string) => void
  onInputSelectionChange: (selection: { start: number; end: number }) => void
  updateDraft: (text: string) => void
  handleInputLayout: (height: number) => void
  onInputFocus: () => void
  onInputBlur: () => void
  onInputTouchStart: () => void
  onInputTouchEnd: () => void
  onInputTouchCancel: () => void
  hasSendTarget: boolean
  textInputBehavior: TextInputBehavior
  placeholder: string
  maxInputLines?: number
  sendSwipeGesture?: MobileComposerGesture
  sendMenu?: SendMenu
  sendMenuPayloadAvailable: boolean
  sendMenuTriggerAction: 'press' | 'longPress'
  onSendMenuSelect?: (id: string) => void
  workflowMenu?: WorkflowMenu
  onWorkflowSelect?: (id: string) => void
  sendButtonActionAvailable: boolean
  sendButtonBg: 'transparent' | 'systemBlue' | RampColor
  sendButtonColor: 'white' | RampColor
  showSendWhenCollapsed?: boolean
  onCreateSession?: () => void
  mode: string
  handleSendPress: () => void
  voicePhase: VoicePhase
  onCancelVoice: () => void
  hideVoiceCancel?: boolean
  appearance?: 'default' | 'glass'
  reactions?: ComposerReactions
  // the chat whose model chip takes the leading slot when there are no reactions
  modelSession?: SessionRow
  sideInset?: number
  restActions?: { write: ReactNode; content: ReactNode }
}) {
  const scheme = useSystemScheme()
  const talking = !!useVoiceMode()
  const glass = appearance === 'glass'
  const skinId = useAppSkinId()
  const hardwareSkin = skinId === 'hardware' || skinId === 'chrome'
  const retro = skinId === 'retro'
  // retro and hardware compose on one solid piece with the dock under it, edge to edge
  const flush = (retro || skinId === 'hardware') && glass
  // static studio angle on composer chrome so only the chat header drives live gyro redraws.
  const composerTilt = useDeviceTiltValues(false)
  const app = generatedThemes[scheme]
  // the default card is the app's INVERSE: a dark card on a light app, a light
  // card on a dark one. black and white are absolute ramps, so naming the
  // opposite one gives the card a complete theme. glass and hardware skin take the app's own.
  const card: Record<RampColor, string> = glass || hardwareSkin || One.platform === 'android'
    ? app
    : generatedThemes[scheme === 'dark' ? 'light_white' : 'light_black']
  const composerDragRef = useGesture(composerDragGesture)
  const sendSwipeRef = useGesture(sendSwipeGesture)
  const expanded = glass && !collapsed ? 1 : 0
  const hasComposerContent = hasDraft || attachments.length > 0
  const isCreateSession = !hasComposerContent && !!onCreateSession
  const retroReply = retro && glass && !isCreateSession
  const retroReplySheet = retroReply && !collapsed
  const iconBar = restActions !== undefined && glass && collapsed && !hasComposerContent && !retro && !hardwareSkin && !voiceVisuallyActive && !voiceRecording
  // the glass input's shell opens to the field's height on the chat's spring: a
  // new line waits under its clip while the card and glass grow around it. the
  // chrome reports the height it is settling to, so the feed moves once.
  const controlsRowHeight = hardwareSkin ? GLASS_HARDWARE_CONTROLS_ROW : GLASS_CONTROLS_ROW
  const heightInset = CONTENT_TOP + (retroReply ? RETRO_REPLY_CONTROLS_HEIGHT : expanded * controlsRowHeight)
  const bodyHeight = useRef(0)
  const heightInsetRef = useLatestRef(heightInset)
  const onComposerHeightRef = useLatestRef(onComposerHeight)
  const inputShellHeight = useValue(GLASS_INPUT_MIN_HEIGHT)
  const inputFieldHeight = useRef(0)
  const inputHeightSnapping = useRef(false)
  const prevSessionId = useRef(sessionId)
  useLayoutEffect(() => {
    if (prevSessionId.current === sessionId) return
    prevSessionId.current = sessionId
    inputHeightSnapping.current = true
    const frame = requestAnimationFrame(() => {
      inputHeightSnapping.current = false
    })
    return () => cancelAnimationFrame(frame)
  }, [sessionId])
  const reportComposerHeight = useCallback(
    (height: number) => {
      const shell = glass && inputFieldHeight.current > 0 ? Math.max(38, inputShellHeight.get()) : undefined
      onComposerHeightRef.current(
        height + heightInsetRef.current + (shell === undefined ? 0 : inputFieldHeight.current - shell),
      )
    },
    [glass, heightInsetRef, inputShellHeight, onComposerHeightRef],
  )
  const inputFieldRef = useSize((_, height) => {
    const settled =
      inputFieldHeight.current === 0 ||
      inputHeightSnapping.current ||
      matchMedia('(prefers-reduced-motion: reduce)').matches
    inputHeightSnapping.current = false
    inputFieldHeight.current = height
    if (bodyHeight.current) reportComposerHeight(bodyHeight.current)
    if (settled) inputShellHeight.set(height)
    else void inputShellHeight.setSource(settle(height, inputShellHeight.velocity()))
  })
  const bodyRef = useSize((_, height) => {
    bodyHeight.current = height
    reportComposerHeight(height)
  })
  // report the resting geometry once; the card's animated padding is outside the measured body.
  useLayoutEffect(() => {
    if (bodyHeight.current) reportComposerHeight(bodyHeight.current)
  }, [heightInset, reportComposerHeight])
  // the resting input's margins clear the controls beside it. they are measured
  // only at rest, so opening keeps the last resting widths.
  const [glassLeftWidth, setGlassLeftWidth] = useState(0)
  const [glassRightWidth, setGlassRightWidth] = useState(0)
  const measuredLeftWidth = useRef(0)
  const measuredRightWidth = useRef(0)
  const glassLeftRef = useSize((width) => {
    const next = Math.ceil(width)
    if (next === measuredLeftWidth.current || (!collapsed && measuredLeftWidth.current !== 0)) return
    measuredLeftWidth.current = next
    setGlassLeftWidth(next)
  })
  const glassRightRef = useSize((width) => {
    const next = Math.ceil(width)
    if (next === measuredRightWidth.current || (!collapsed && measuredRightWidth.current !== 0)) return
    measuredRightWidth.current = next
    setGlassRightWidth(next)
  })
  useLayoutEffect(() => {
    if (glass && glassLeftWidth > 0 && glassRightWidth > 0) onRestingLayout?.()
  }, [glass, glassLeftWidth, glassRightWidth, onRestingLayout])
  useEffect(() => {
    onChromeOverhangChange(glass ? 0 : -(CONTENT_TOP + COMPOSER_CORNER_GLASS_TOP))
  }, [glass, onChromeOverhangChange])

  const steadyInput = expanded === 1
  const glassTopInset = glass ? GLASS_BODY_TOP : 0
  // uitextview draws its line lower than the other text fields.
  const restingTextTop = One.platform === 'web' || IS_MACOS
    ? MOBILE_TEXTAREA_GLASS_PADDING
    : MOBILE_TEXTAREA_PADDING_TOP + (glass && One.platform === 'android' ? 2.5 : 0)
  const inputPaddingTop = (steadyInput ? MOBILE_TEXTAREA_GLASS_PADDING : restingTextTop) + glassTopInset
  const inputPaddingBottom = steadyInput ? MOBILE_TEXTAREA_GLASS_PADDING : MOBILE_TEXTAREA_SINGLE_BOTTOM_PADDING
  const inputMaxHeight = TEXTAREA_LINE_HEIGHT * Math.max(1, maxInputLines) + inputPaddingTop + inputPaddingBottom
  const [inputAtMaxHeight, setInputAtMaxHeight] = useState(false)
  const onMeasuredInputHeight = useCallback(
    (height: number) => {
      setInputAtMaxHeight(height >= inputMaxHeight - 1)
      handleInputLayout(height)
    },
    [handleInputLayout, inputMaxHeight],
  )
  const showTopFadeMask = glass && steadyInput && hasDraft && inputAtMaxHeight
  const glassExpansion = useValue(expanded)
  const [expandedPlaceholder, setExpandedPlaceholder] = useState(!collapsed)
  useLayoutEffect(() => {
    if (!glass || hasDraft || matchMedia('(prefers-reduced-motion: reduce)').matches) {
      glassExpansion.set(expanded)
      setExpandedPlaceholder(expanded === 1)
      return
    }
    if (!expanded) setExpandedPlaceholder(false)
    let active = true
    // start the clock on a display frame, after keyboard focus finishes synchronously.
    const frame = requestAnimationFrame(() => {
      void glassExpansion
        .setSource(Values.timing(expanded, { duration: GLASS_MORPH_MS, easing: GLASS_MORPH_EASING }))
        .then((settled) => {
          if (active && settled && expanded === 1) setExpandedPlaceholder(true)
        })
    })
    return () => {
      active = false
      cancelAnimationFrame(frame)
    }
  }, [expanded, glass, glassExpansion, hasDraft])
  const glassMotion = useMemo(() => {
    if (!glass) return
    const { add, interpolate, multiply } = Values
    const rowHeight = multiply(glassExpansion, controlsRowHeight)
    const side = flush || sideInset === undefined ? undefined : interpolate(glassExpansion, [0, 1], [sideInset, CONTENT_SIDE])
    const controlSide = hardwareSkin
      ? undefined
      : interpolate(glassExpansion, [0, 1], [CONTENT_SIDE, CONTENT_SIDE + GLASS_BODY_SIDE])
    return {
      content: side === undefined ? undefined : { marginLeft: side, marginRight: side },
      card: retroReply ? undefined : { paddingBottom: hardwareSkin ? add(GLASS_HARDWARE_CARD_PADDING_BOTTOM, rowHeight) : rowHeight },
      controls: retroReply || controlSide === undefined ? undefined : { left: controlSide, right: controlSide },
    }
  }, [controlsRowHeight, flush, glass, glassExpansion, hardwareSkin, retroReply, sideInset])
  const glassInputMotion = useMemo(() => {
    if (!glass) return
    if (retroReply) return { height: inputShellHeight }
    const { interpolate } = Values
    return {
      height: inputShellHeight,
      marginLeft: interpolate(glassExpansion, [0, 1], [glassLeftWidth + 4, 0]),
      // keep the right side clear until its controls are below the input.
      marginRight: interpolate(glassExpansion, [0, 0.7, 1], [glassRightWidth, glassRightWidth, 0]),
    }
  }, [glass, glassExpansion, glassLeftWidth, glassRightWidth, inputShellHeight, retroReply])
  const raised = retro ? RETRO_BAR_TEXT : app.color12
  const raisedDisabled = retro ? '#9aaabc' : app.color8

  const undoClearButton = onUndoClearDraft ? (
    <button
      type="button"
      className="tm-composer-icon-button tm-composer-undo"
      aria-label="Undo clear"
      data-testid="mobile-composer-undo-clear"
      onClick={onUndoClearDraft}
    >
      <RotateCcw size={13} color={raised} />
      <span className="tm-composer-undo-label" style={{ color: raised }}>Undo</span>
    </button>
  ) : null
  const controlStripButtons = (
    <>
      {iconBar ? null : <ComposerPlusMenu
        canAttach={canAttach}
        onAttach={onAttach}
        onStartDraft={onStartDraft}
        onOpenDraft={onOpenDraft}
        onShowAllDrafts={onShowAllDrafts}
        onOpenRecentMessage={onOpenRecentMessage}
        onClearDraft={hasDraft ? onClearDraft : undefined}
        sendMenu={sendMenu}
        onSendMenuSelect={onSendMenuSelect}
        onCreateSession={onCreateSession}
        workflowMenu={workflowMenu}
        onWorkflowSelect={onWorkflowSelect}
        sessionId={sessionId}
        onAttachSkill={(name) => updateDraft(`/${name} `)}
        color={raised}
      />}
      {glass ? null : undoClearButton}
      {/* a spoken conversation has the microphone */}
      {talking ? null : <VoiceButton
        label={voicePhase === 'loading' ? 'Loading speech model. Stop voice input' : voiceRecording ? 'Stop voice input' : voiceBusy ? 'Cancel voice input' : 'Start voice input'}
        active={voiceVisuallyActive || voiceRecording}
        disabled={voiceButtonDisabled}
        onPress={handleVoiceAccessibilityPress}
        onPressIn={handleVoicePressIn}
        onPressOut={handleVoicePressOut}
      >
        <span className="tm-composer-mic">
          {voicePhase === 'stopping' || voicePhase === 'loading' ? (
            <progress aria-label="Voice input working" style={{ color: raised }} />
          ) : (
            // busy phases still take a press (one while starting stops once recording lands), so
            // the mic paints the disabled ink only when it really cannot act.
            <MicrophoneIcon size={hardwareSkin ? 16 : 18} color={voiceVisuallyActive ? app.red10 : voiceButtonDisabled ? raisedDisabled : raised} />
          )}
          {voiceVisuallyActive ? <span className="tm-composer-mic-dot" /> : null}
        </span>
      </VoiceButton>}
      {voiceRecording && !hideVoiceCancel ? (
        <button
          type="button"
          className="tm-composer-icon-button"
          aria-label="Cancel push-to-talk"
          data-testid="mobile-composer-cancel-voice"
          onClick={onCancelVoice}
        >
          <span className="tm-composer-cancel-icon">
            <PlusIcon size={22} color={app.red10} />
          </span>
        </button>
      ) : null}
    </>
  )

  // the staged files and images: a paperclip with the count, opening a native
  // menu with Preview and Remove per attachment.
  const attachmentsButton = attachments.length ? (
    <ComposerActionMenu
      label={`${attachments.length} attachments`}
      testID="mobile-composer-attachments"
      // authored bottom-up: clear all sits nearest the thumb.
      actions={[
        {
          kind: 'section',
          id: 'attachments',
          title: 'Attachments',
          items: [
            { id: 'clear-all', title: 'Clear All', icon: 'xmark.circle', destructive: true, onSelect: () => removeAttachments(attachments) },
            ...attachments.map((attachment, index): MenuAction => ({
              kind: 'submenu',
              id: `attachment-${index}`,
              title: attachmentLabel(attachment),
              subtitle: attachmentMarker(attachment, index),
              items: [
                ...(canPreviewAttachment(attachment)
                  ? [{ id: `preview-${index}`, title: 'Preview', onSelect: () => openAttachment(attachment) }]
                  : []),
                { id: `remove-${index}`, title: 'Remove', destructive: true, onSelect: () => removeAttachments([attachment]) },
              ],
            })),
          ],
        },
      ]}
    >
      <button type="button" className="tm-composer-icon-button" style={{ position: 'relative', width: 40 }}>
        <PaperclipIcon size={18} color={raised} />
        <span className="tm-composer-badge">{attachments.length}</span>
      </button>
    </ComposerActionMenu>
  ) : null

  // the leading slot: quick replies where a surface offers them (the pip), else
  // the chat's model, effort and speed.
  const leadingSize = {
    width: hardwareSkin || retroReply ? RETRO_CONTROL_SIZE : CONTROL_WIDTH,
    height: retroReply ? RETRO_CONTROL_SIZE : hardwareSkin ? 32 : CONTROL_HEIGHT,
  }
  const reactionsMenu = reactions ? (
    <ComposerReactionsMenu {...leadingSize} reactions={reactions} color={raised} />
  ) : modelSession ? (
    <ComposerModelChip session={modelSession} logo={leadingSize} color={raised} onError={showFeedback} />
  ) : null
  const targetNode = draftLabel ? (
    <ComposerTargetChip label={draftLabel} onExit={onExitDraft} onReopen={onReopenDraft} />
  ) : floatingTargetContent ? (
    <ComposerAttachmentSlot.Provider value={attachmentsButton}>{floatingTargetContent}</ComposerAttachmentSlot.Provider>
  ) : null
  const draftTarget = draftLabel && floatingTargetContent ? (
    <ComposerAttachmentSlot.Provider value={attachmentsButton}>{floatingTargetContent}</ComposerAttachmentSlot.Provider>
  ) : null

  const inputField = (
    <Skinned
      skin="composer.input"
      ref={glass ? inputFieldRef : undefined}
      className="tm-composer-input-field"
      style={{
        minHeight: glass ? GLASS_INPUT_MIN_HEIGHT : undefined,
        alignItems: steadyInput || !inputIsSingleLine ? 'stretch' : 'center',
      }}
    >
      <ComposerTextInput
        ref={inputRef}
        sessionId={sessionId}
        conformanceInputState={conformanceInputState}
        nativeID={COMPOSER_INPUT_NATIVE_ID}
        accessibilityLabel="Message this agent"
        onChangeText={updateDraft}
        onSelectionChange={onInputSelectionChange}
        onHeightChange={onMeasuredInputHeight}
        onFocus={onInputFocus}
        onBlur={onInputBlur}
        onTouchStart={onInputTouchStart}
        onTouchEnd={onInputTouchEnd}
        onTouchCancel={onInputTouchCancel}
        editable={hasSendTarget}
        autoCapitalize={textInputBehavior.autoCapitalize}
        autoCorrect={textInputBehavior.autoCorrect}
        spellCheck={textInputBehavior.spellCheck}
        placeholder={voicePhase === 'loading' ? 'Listening · Loading model…' : collapsed ? 'Message' : voiceRecording ? 'Listening…' : glass && !expandedPlaceholder ? 'Message' : placeholder}
        placeholderTextColor={retro ? '#596b7d' : card.color9}
        hitSlop={inputIsSingleLine ? { top: 6, bottom: 6 } : undefined}
        style={{
          flex: 1,
          minHeight: MOBILE_TEXTAREA_MIN_HEIGHT,
          maxHeight: inputMaxHeight,
          color: retro ? RETRO_INPUT_TEXT : card.color11,
          fontSize: TEXTAREA_FONT_SIZE,
          lineHeight: TEXTAREA_LINE_HEIGHT,
          paddingTop: inputPaddingTop,
          paddingBottom: inputPaddingBottom,
        }}
      />
    </Skinned>
  )

  const sendControl = (
    <div
      ref={sendSwipeRef}
      motion={sendSwipeMotion}
      className="tm-composer-send-slot"
      style={retroReply ? { width: RETRO_REPLY_BUTTON_WIDTH, height: collapsed ? GLASS_INPUT_MIN_HEIGHT : RETRO_CONTROL_SIZE, marginLeft: 0 } : hardwareSkin ? { width: 38, height: 28, marginLeft: 0 } : undefined}
    >
      {retroReply && collapsed ? (
        <SendButton label="Reply" text="Reply" actionAvailable={hasSendTarget} bg="transparent" color={RETRO_BAR_TEXT} onPress={() => inputRef.current?.focus()} />
      ) : <SendControl
        isCreateSession={isCreateSession}
        text={retroReplySheet ? mode === 'Command' ? 'Run' : mode === 'Answer' ? 'Answer' : 'Post' : undefined}
        mode={mode}
        sendMenu={sendMenu}
        tapOpensMenu={sendMenuTriggerAction === 'press'}
        payloadAvailable={sendMenuPayloadAvailable}
        workflowMenu={workflowMenu}
        onSendMenuSelect={onSendMenuSelect}
        onWorkflowSelect={onWorkflowSelect}
        actionAvailable={sendButtonActionAvailable}
        bg={
          sendButtonBg === 'transparent'
            ? 'transparent'
            : sendButtonBg === 'systemBlue'
              ? One.platform === 'android' ? 'var(--accent9)' : systemColor.systemBlue
              : card[sendButtonBg]
        }
        color={sendButtonColor === 'white' ? '#ffffff' : card[sendButtonColor]}
        onCreateSession={onCreateSession}
        onPress={handleSendPress}
      />}
    </div>
  )

  const glassInputShell = (
    <div
      className="tm-composer-input-shell"
      data-glass
      motion={glassInputMotion}
      // keep the mask mounted so growing to the line cap preserves focus.
      style={{
        overflow: collapsed ? undefined : 'hidden',
        opacity: iconBar ? 0 : 1,
        pointerEvents: iconBar ? 'none' : undefined,
        maskImage: showTopFadeMask ? GLASS_TOP_FADE_MASK : GLASS_OPAQUE_MASK,
      }}
    >
      {inputField}
    </div>
  )

  return (
    <div className="tm-composer" data-one-id="mobile-composer">
      <div motion={composerMotion}>
        <Skinned
          skin="composer.content"
          render={
            <div
              ref={glass ? composerDragRef : undefined}
              className="tm-composer-content"
              data-glass={glass || undefined}
              motion={glassMotion?.content}
              style={flush ? { marginInline: 0 } : !glass && sideInset !== undefined ? { paddingInline: sideInset } : undefined}
            />
          }
        >
          <Skinned
            skin="composer.card"
            state={{ glass, focused: !collapsed, recording: voiceVisuallyActive }}
            render={
              <div
                ref={glass ? undefined : composerDragRef}
                className="tm-composer-card"
                data-testid="mobile-composer-card"
                data-glass={glass || undefined}
                data-retro-reply={retroReply || undefined}
                motion={glassMotion?.card}
                // the reply's tools sit under its text, resting or editing
                style={retroReply ? { paddingBottom: RETRO_REPLY_CONTROLS_HEIGHT } : undefined}
              />
            }
          >
            <Skinned
              skin={retro ? 'retro.bar' : 'composer.surface'}
              state={{ glass, focused: !collapsed, recording: voiceVisuallyActive }}
              className="tm-composer-background"
              data-glass={glass || undefined}
              style={retro || flush ? { borderRadius: 0 } : undefined}
            >
              {retro || glass ? null : (
                <Skinned
                  skin="composer.fill"
                  className="tm-composer-fill"
                  style={{ background: HAS_GLASS ? card.color1 : 'var(--pageBg)' }}
                />
              )}
              {/* the fill sits under a clear glass rather than replacing the
                  material, so the specular edge and blur survive. */}
              {(glass || HAS_GLASS) && !retro ? (
                <SkinnedGlass
                  radius={28}
                  variant={glass ? 'regular' : 'clear'}
                  skin="composer.glass"
                  skinState={{
                    dark: scheme === 'dark' ? 1 : 0,
                    focused: !collapsed ? 1 : 0,
                    flush,
                    recording: voiceVisuallyActive ? 1 : 0,
                    dpr: globalThis.devicePixelRatio || 3,
                    tiltX: composerTilt.tiltX,
                    tiltY: composerTilt.tiltY,
                  }}
                />
              ) : null}
            </Skinned>
            {glass ? null : (
              // two slots hang off the card's top edge: identity on the left
              // (the overview's pill, or the chat's model and effort pills),
              // the control strip on the right, and the center between them.
              <div className="tm-composer-corners">
                {reactionsMenu || targetNode ? (
                  <div className="tm-composer-row">
                    {reactionsMenu}
                    {targetNode}
                    {draftTarget}
                  </div>
                ) : null}
                <div className="tm-composer-corner-center" style={reactionsMenu || targetNode ? undefined : { marginLeft: 44 }}>
                  {draftLabel ? null : floatingCenterContent}
                </div>
                <CornerPill>{controlStripButtons}</CornerPill>
              </div>
            )}
            <div ref={bodyRef} className="tm-composer-body" style={hardwareSkin ? { paddingLeft: 11, paddingRight: 11 } : undefined}>
              <ComposerMentionSuggestions query={mentionQuery} color={card.color12} onSelect={onCompleteMention} />
              {commandDraft === null ? null : (
                <ComposerSlashCommands matches={slashCommandMatches(commandDraft, agentCommands)} inset={COMMAND_INSET} onSelect={onCompleteCommand} />
              )}
              {heldMailNotice ? (
                <div className="tm-composer-notice" data-testid="mobile-composer-held-mail" style={{ color: card.color11 }}>
                  <span>
                    {heldMailNotice.count === 1
                      ? '1 message arrived while paused'
                      : `${heldMailNotice.count} messages arrived while paused`}
                  </span>
                  <button type="button" className="tm-composer-text-button" aria-label="Send held messages" style={{ color: card.color12 }} onClick={heldMailNotice.onSend}>
                    Send
                  </button>
                  <button type="button" className="tm-composer-text-button" aria-label="Clear held messages" style={{ color: card.color10 }} onClick={heldMailNotice.onClear}>
                    Clear
                  </button>
                </div>
              ) : null}
              {glass ? (
                // one piece of glass: at rest the corner content, input and
                // controls share a line; focus or a draft gives the input the
                // full width and drops the buttons to a row under it. the input
                // keeps its place in the tree either way, so focus survives.
                <div
                  className="tm-composer-glass-body"
                  style={hardwareSkin
                    ? { paddingLeft: 0, paddingRight: 0, paddingBottom: GLASS_HARDWARE_BODY_BOTTOM }
                    : { paddingBottom: retroReply ? 0 : GLASS_BODY_BOTTOM }}
                >
                  {retroReplySheet ? (
                    <div className="tm-composer-retro-header" data-testid="retro-reply-bar">
                      <Skinned as="button" type="button" skin="retro.bar.button" {...retroBarButton} style={retroReplyButtonStyle} onClick={dismissMobileKeyboard}>
                        {hasDraft ? 'Done' : 'Cancel'}
                      </Skinned>
                      <div style={{ flex: 1 }}><RetroBarTitle>Reply</RetroBarTitle></div>
                      {sendControl}
                    </div>
                  ) : null}
                  {retroReply ? (
                    <div className="tm-composer-retro-input-row">
                      {glassInputShell}
                      {collapsed ? sendControl : null}
                    </div>
                  ) : glassInputShell}
                </div>
              ) : (
                <div className="tm-composer-input-row">
                  <div className="tm-composer-input-shell">{inputField}</div>
                  {/* send stays centred on the row as the input grows */}
                  <div className="tm-composer-row" style={{ gap: 2 }}>
                    {sendLeadingContent}
                    {sendControl}
                  </div>
                </div>
              )}
            </div>
          </Skinned>
          {glass ? (
            <div
              className="tm-composer-glass-controls"
              data-testid="mobile-composer-controls"
              data-retro-reply={retroReply || undefined}
              motion={glassMotion?.controls}
              style={hardwareSkin ? { height: 37, bottom: 9, left: 11, right: 11 } : undefined}
            >
              <div ref={glassLeftRef} className="tm-composer-row" data-even={iconBar || undefined} style={iconBar ? { flex: 2 } : undefined}>
                {hardwareSkin ? (
                  <Skinned skin="composer.keywell">
                    {reactions ? <HardwareKeycap as="div">{reactionsMenu}</HardwareKeycap> : reactionsMenu}
                    {targetNode ? <HardwareKeycap as="div">{targetNode}</HardwareKeycap> : null}
                    {draftTarget}
                    {collapsed ? null : attachmentsButton ? <HardwareKeycap as="div">{attachmentsButton}</HardwareKeycap> : null}
                    {undoClearButton ? <HardwareKeycap as="div">{undoClearButton}</HardwareKeycap> : null}
                  </Skinned>
                ) : (
                  <>
                    {reactionsMenu}
                    {targetNode}
                    {draftTarget}
                    {collapsed ? null : attachmentsButton}
                    {undoClearButton}
                    {iconBar && restActions ? (
                      <button type="button" className="tm-composer-icon-button" aria-label="Write a reply" data-testid="mobile-composer-write" onClick={() => inputRef.current?.focus()}>
                        {restActions.write}
                      </button>
                    ) : null}
                  </>
                )}
              </div>
              {iconBar && restActions ? <div className="tm-composer-rest-actions">{restActions.content}</div> : <div className="tm-composer-spacer" />}
              <div ref={glassRightRef} className="tm-composer-row" data-even={iconBar || undefined} style={iconBar ? { flex: 1 } : undefined}>
                {hardwareSkin ? (
                  <Skinned skin="composer.keywell">
                    {controlsLeadingContent}
                    {controlStripButtons}
                    {sendLeadingContent ? <HardwareKeycap as="div">{sendLeadingContent}</HardwareKeycap> : null}
                    {collapsed && !showSendWhenCollapsed ? null : sendControl}
                  </Skinned>
                ) : (
                  <>
                    {controlsLeadingContent}
                    {controlStripButtons}
                    {sendLeadingContent}
                    {retroReply || (collapsed && !showSendWhenCollapsed) ? null : sendControl}
                  </>
                )}
              </div>
            </div>
          ) : null}
        </Skinned>
      </div>
    </div>
  )
})

const ComposerMentionSuggestions = memo(function ComposerMentionSuggestions({ query, color, onSelect }: { query: string | null; color: string; onSelect: (name: string) => void }) {
  // subscribe to fleet mention rows only while the user is actively completing an @mention.
  const rows = useSessionMentionRows(query !== null)
  const suggestions = new Map<string, string>()
  if (query !== null) {
    for (const session of rows ?? []) {
      if (!session.live) continue
      const name = session.slug || session.id
      const key = name.toLowerCase()
      if (key === query || (!key.startsWith(query) && !session.id.startsWith(query))) continue
      if (!suggestions.has(key)) suggestions.set(key, name)
      if (suggestions.size === 5) break
    }
  }
  return (
    <div className="tm-composer-mentions" data-open={suggestions.size ? '' : undefined}>
      {suggestions.size ? (
        <OverflowStrip fade={MENTION_FADE} style={MENTION_HEIGHT}>
          <ChipStrip leading={16} trailing={16}>
            {[...suggestions.values()].map((name) => (
              <Chip key={name} label={`@${name}`} tone="tinted" color={color} maxWidth={192} onPress={() => onSelect(name)} />
            ))}
          </ChipStrip>
        </OverflowStrip>
      ) : null}
    </div>
  )
})

function sendMenuItemDisabled(item: SendMenuItem, payloadAvailable: boolean) {
  return !!item.disabled || (item.payload === 'required' && !payloadAvailable)
}

function sendMenuActions(
  items: readonly SendMenuItem[],
  payloadAvailable: boolean,
  trigger: 'tap' | 'long-press',
  onSelect: (id: string) => void,
  parentDisabled = false,
): MenuAction[] {
  return (trigger === 'tap' ? [...items].reverse() : items).map((item): MenuAction => {
    const disabled = parentDisabled || sendMenuItemDisabled(item, payloadAvailable)
    if (item.children?.length) {
      const children = sendMenuActions(item.children, payloadAvailable, trigger, onSelect, disabled)
      return {
        kind: 'submenu',
        id: `send-group-${item.id}`,
        title: item.title,
        items: item.childrenTitle ? [{ kind: 'section', id: `send-section-${item.id}`, title: item.childrenTitle, items: children }] : children,
      }
    }
    return {
      id: `send-${item.id}`,
      title: item.title,
      subtitle: trigger === 'tap' ? item.subtitle : undefined,
      disabled,
      onSelect: () => onSelect(item.id),
    }
  })
}

function workflowActions(menu: WorkflowMenu, reversed: boolean, onSelect: (id: string) => void, title = 'Workflows'): MenuAction {
  return {
    kind: 'submenu',
    id: 'workflows',
    title,
    items: (reversed ? [...menu.items].reverse() : menu.items).map((workflow) => ({
      id: `workflow-${workflow.id}`,
      title: workflow.title,
      subtitle: workflow.subtitle,
      disabled: workflow.disabled,
      onSelect: () => onSelect(workflow.id),
    })),
  }
}

function SendControl({
  isCreateSession,
  text,
  mode,
  sendMenu,
  tapOpensMenu,
  payloadAvailable,
  workflowMenu,
  onSendMenuSelect,
  onWorkflowSelect,
  actionAvailable,
  bg,
  color,
  onCreateSession,
  onPress,
}: {
  isCreateSession: boolean
  text?: string
  mode: string
  sendMenu?: SendMenu
  tapOpensMenu: boolean
  payloadAvailable: boolean
  workflowMenu?: WorkflowMenu
  onSendMenuSelect?: (id: string) => void
  onWorkflowSelect?: (id: string) => void
  actionAvailable: boolean
  bg: string
  color: string
  onCreateSession?: () => void
  onPress: () => void
}) {
  const hardwareSkin = useIsHardwareSkin()
  if (isCreateSession)
    return (
      <SendButton label="New session" actionAvailable bg={bg} color={color} onPress={onCreateSession}>
        <PlusIcon size={20} color={color} />
      </SendButton>
    )
  const menuItems = sendMenu?.items ?? []
  const newSession = sendMenu?.newSession?.items.length ? sendMenu.newSession : undefined
  const selectSend = (id: string) => onSendMenuSelect?.(id)
  const selectWorkflow = (id: string) => onWorkflowSelect?.(id)
  const workflows = workflowMenu?.items.length ? workflowMenu : undefined
  if (!menuItems.length && !newSession)
    return <SendButton label={sendLabel(mode)} text={text} actionAvailable={actionAvailable} bg={bg} color={color} onPress={onPress} />
  if (tapOpensMenu) {
    // tapping send on an empty composer asks for a new session, so its targets
    // sit at the top, past the session actions the + already carries.
    const actions: MenuAction[] = []
    if (menuItems.length || workflows) {
      const targets: MenuAction[] = []
      if (workflows) targets.push(workflowActions(workflows, true, selectWorkflow))
      targets.push(...sendMenuActions(menuItems, payloadAvailable, 'tap', selectSend))
      actions.push({ kind: 'section', id: 'send-to', title: 'Send To', items: targets })
    }
    if (newSession)
      actions.push({ kind: 'section', id: 'new-session', title: newSession.title, items: sendMenuActions(newSession.items, payloadAvailable, 'tap', selectSend) })
    return (
      <ComposerActionMenu
        label={menuItems.length ? 'Open current session and new session actions' : 'Open new session actions'}
        testID="mobile-composer-send"
        actions={actions}
      >
        {hardwareSkin ? (
          <HardwareKeycap variant="send" ready={false} type="button" className="tm-composer-send">
            <ArrowUpIcon size={16} color={color} />
          </HardwareKeycap>
        ) : (
          <Skinned
            as="button"
            skin="composer.send"
            state={{ ready: false }}
            className="tm-composer-send"
            style={text ? retroReplyButtonStyle : { background: bg }}
          >
            {text ?? <ArrowUpIcon size={18} color={color} />}
          </Skinned>
        )}
      </ComposerActionMenu>
    )
  }
  const actions = sendMenuActions(menuItems, payloadAvailable, 'long-press', selectSend)
  if (workflows) actions.push(workflowActions(workflows, false, selectWorkflow))
  if (newSession) {
    actions.push({
      kind: 'submenu',
      id: 'new-session',
      title: newSession.title,
      items: sendMenuActions(newSession.items, payloadAvailable, 'long-press', selectSend),
    })
  }
  return (
    <ComposerActionMenu trigger="long-press" actions={actions.reverse()}>
      <SendButton label={sendLabel(mode)} text={text} actionAvailable={actionAvailable} bg={bg} color={color} onPress={onPress} />
    </ComposerActionMenu>
  )
}

function SendButton({
  label,
  text,
  actionAvailable,
  bg,
  color,
  onPress,
  children,
}: {
  label: string
  text?: string
  actionAvailable: boolean
  bg: string
  color: string
  onPress?: () => void
  children?: ReactNode
}) {
  const skinId = useAppSkinId()
  const hardwareSkin = skinId === 'hardware' || skinId === 'chrome'
  const [pressed, setPressed] = useState(false)
  if (hardwareSkin) {
    return (
      <HardwareKeycap
        variant="send"
        ready={actionAvailable}
        type="button"
        className="tm-composer-send"
        data-testid="mobile-composer-send"
        data-active={actionAvailable || undefined}
        aria-label={label}
        aria-disabled={!actionAvailable}
        onClick={onPress}
      >
        {children ?? <ArrowUpIcon size={16} color={actionAvailable ? (skinId === 'chrome' ? '#0b1405' : '#fff6f0') : color} />}
      </HardwareKeycap>
    )
  }
  return (
    <Skinned
      as="button"
      skin="composer.send"
      state={{ ready: actionAvailable, pressed }}
      type="button"
      className="tm-composer-send"
      data-testid="mobile-composer-send"
      data-active={actionAvailable || undefined}
      aria-label={label}
      aria-disabled={!actionAvailable}
      style={text === 'Reply' ? retroRestingButtonStyle : text ? retroReplyButtonStyle : skinId === 'retro' ? undefined : { background: bg }}
      onPointerDown={() => setPressed(true)}
      onPointerUp={() => setPressed(false)}
      onPointerCancel={() => setPressed(false)}
      onClick={onPress}
    >
      {children ?? text ?? <ArrowUpIcon size={18} color={color} />}
    </Skinned>
  )
}

const RETRO_REPLY_BUTTON_WIDTH = 68
const retroReplyButtonStyle = { width: RETRO_REPLY_BUTTON_WIDTH, height: RETRO_CONTROL_SIZE, fontSize: 14, fontWeight: '700' } as const
const retroRestingButtonStyle = { ...retroReplyButtonStyle, height: GLASS_INPUT_MIN_HEIGHT }

function sendLabel(mode: string) {
  if (mode === 'Answer') return 'Send answer'
  if (mode === 'Command') return 'Run command'
  return 'Send message'
}

// the "+" button: one native menu with new session, recent messages, drafts,
// workflows and attach.
function ComposerPlusMenu({
  canAttach,
  onAttach,
  onStartDraft,
  onOpenDraft,
  onShowAllDrafts,
  onOpenRecentMessage,
  onClearDraft,
  sendMenu,
  onSendMenuSelect,
  onCreateSession,
  workflowMenu,
  onWorkflowSelect,
  sessionId,
  onAttachSkill,
  color,
}: {
  canAttach: boolean
  onAttach: (source: AttachSource) => void
  onStartDraft?: () => void
  onOpenDraft?: (id: string) => void
  onShowAllDrafts?: () => void
  onOpenRecentMessage?: (id: string) => void
  onClearDraft?: () => void
  sendMenu?: SendMenu
  onSendMenuSelect?: (id: string) => void
  onCreateSession?: () => void
  workflowMenu?: WorkflowMenu
  onWorkflowSelect?: (id: string) => void
  sessionId?: string
  onAttachSkill: (name: string) => void
  color: string
}) {
  const skills = useSession(sessionId).session?.skills ?? []
  const { items: libraryDrafts, hasMore: hasMoreDrafts } = useDraftMenu(RECENT_DRAFT_LIMIT)
  const recentMessages = useRecentMessages()
  // new session always opens the full create sheet when one is available
  const newSessionTarget = plusMenuNewSessionTarget(!!onCreateSession, sendMenu?.newSession?.items)
  const recent = recentMessages.map((message): MenuAction => {
    // the title shows 72 characters, so collapse only the head of a long message
    const line = message.body.trimStart().slice(0, 400).replace(/\s+/g, ' ').trimEnd()
    return {
      id: `recent-${message.id}`,
      title: line.length > 72 ? `${line.slice(0, 71)}…` : line,
      subtitle: message.sessionSlug,
      onSelect: () => onOpenRecentMessage?.(message.id),
    }
  })
  const drafts = libraryDrafts.map((item): MenuAction => ({ id: `draft-${item.id}`, title: item.title, onSelect: () => onOpenDraft?.(item.id) }))
  const startDraft = () => onStartDraft?.()
  // authored bottom-up like every native menu here: new session sits nearest
  // the thumb, while destructive clear sits separated at the far top edge.
  const actionItems: MenuAction[] = [
    ...(newSessionTarget
      ? [{
          id: 'new-session',
          title: 'New Session',
          onSelect: () => {
            if (newSessionTarget.kind === 'sheet') onCreateSession?.()
            else onSendMenuSelect?.(newSessionTarget.id)
          },
        }]
      : []),
    ...(onStartDraft ? [
      ...(recent.length ? [{ kind: 'submenu' as const, id: 'recent', title: 'Recent', items: recent.reverse() }] : []),
      drafts.length
        ? {
            kind: 'submenu' as const,
            id: 'drafts',
            title: 'Drafts',
            items: [
              ...(hasMoreDrafts ? [{ id: 'all-drafts', title: 'Show All…', onSelect: () => onShowAllDrafts?.() }] : []),
              ...drafts.reverse(),
              { id: 'new-draft', title: 'New Draft', onSelect: startDraft },
            ],
          }
        : { id: 'new-draft', title: 'Draft', onSelect: startDraft },
    ] : []),
    ...(skills.length
      ? [{
          kind: 'submenu' as const,
          id: 'skills',
          title: 'Skills',
          items: skills.map(({ name, description }) => ({
            id: `skill-${name}`,
            title: name,
            subtitle: description ?? undefined,
            onSelect: () => onAttachSkill(name),
          })),
        }]
      : []),
    ...(workflowMenu?.items.length ? [workflowActions(workflowMenu, true, (id) => onWorkflowSelect?.(id), 'Workflow')] : []),
    { id: 'attach-files', title: 'Attach File', disabled: !canAttach, onSelect: () => onAttach('files') },
    { id: 'attach-photos', title: 'Attach Media', disabled: !canAttach, onSelect: () => onAttach('photos') },
  ]
  const actions: MenuAction[] = [{ kind: 'section', id: 'actions', items: actionItems }]
  if (onClearDraft) {
    actions.push({
      kind: 'section',
      id: 'draft',
      items: [{ id: 'clear-message', title: 'Clear Message', destructive: true, onSelect: onClearDraft }],
    })
  }
  const skinId = useAppSkinId()
  const hardwareSkin = skinId === 'hardware' || skinId === 'chrome'
  return (
    <ComposerActionMenu
      label="Attach, workflow, drafts, or recent"
      testID="mobile-composer-plus"
      actions={actions}
    >
      {hardwareSkin ? (
        <HardwareKeycap type="button" className="tm-composer-icon-button">
          <PlusIcon size={16} color={color} />
        </HardwareKeycap>
      ) : (
        <Skinned as="button" skin="composer.key" className="tm-composer-icon-button">
          {skinId === 'retro' ? <MediaIcon size={17} color={RETRO_BAR_TEXT} /> : <PlusIcon size={20} color={color} />}
        </Skinned>
      )}
    </ComposerActionMenu>
  )
}

// hold to talk: the long press reports the native press duration, which a js
// timer racing the release cannot get right on a busy thread.
function VoiceButton({
  label,
  active,
  disabled,
  onPress,
  onPressIn,
  onPressOut,
  children,
}: {
  label: string
  active: boolean
  disabled: boolean
  onPress: () => void
  onPressIn: () => void
  onPressOut: (heldMs: number) => void
  children: ReactNode
}) {
  const hardwareSkin = useIsHardwareSkin()
  const [voicePressed, setVoicePressed] = useState(false)
  const effectiveDisabled = disabled && !active
  const press = useGesture(
    Gestures.longPress({
      onBegin: () => {
        setVoicePressed(true)
        if (!effectiveDisabled) onPressIn()
      },
      onFinalize: (event) => {
        setVoicePressed(false)
        if (!effectiveDisabled) onPressOut(event.durationMs)
      },
    }),
  )
  if (hardwareSkin) {
    return (
      <HardwareKeycap
        ref={press as unknown as Ref<HTMLElement>}
        externalPressed={voicePressed}
        silent
        type="button"
        className="tm-composer-voice-button"
        aria-label={label}
        data-testid="mobile-composer-voice"
        data-voice-active={active ? '' : undefined}
        disabled={effectiveDisabled}
        onClick={onPress}
      >
        {children}
      </HardwareKeycap>
    )
  }
  return (
    <Skinned
      as="button"
      skin="composer.key"
      ref={press}
      type="button"
      className="tm-composer-voice-button"
      aria-label={label}
      data-testid="mobile-composer-voice"
      data-voice-active={active ? '' : undefined}
      disabled={effectiveDisabled}
      onClick={onPress}
    >
      {children}
    </Skinned>
  )
}

// the glass pill the corner controls (plus and mic) sit in.
function CornerPill({ children }: { children: ReactNode }) {
  return (
    <div className="tm-composer-pill" style={HAS_GLASS ? undefined : { background: 'var(--color2)' }}>
      {HAS_GLASS ? <SkinnedGlass radius={CONTROL_HEIGHT / 2} variant="regular" interactive /> : null}
      {children}
    </div>
  )
}

// a temporary target riding the composer's chip slot: draft mode. tapping the
// label reopens the editor; its × leaves draft mode and keeps the draft saved.
function ComposerTargetChip({ label, onExit, onReopen }: { label: string; onExit?: () => void; onReopen?: () => void }) {
  return (
    <div className="tm-composer-target-chip">
      <button
        type="button"
        aria-label={`Edit ${label}`}
        data-testid="mobile-composer-reopen-draft"
        disabled={!onReopen}
        onClick={onReopen}
      >
        <span>{label}</span>
      </button>
      {onExit ? (
        <button type="button" aria-label={`Close ${label}`} data-testid="mobile-composer-exit-draft" onClick={onExit}>
          <XIcon size={16} color="var(--color10)" />
        </button>
      ) : null}
    </div>
  )
}

function attachmentLabel(attachment: Attachment) {
  return attachment.name || attachment.path
}

function PhosphorIcon({ size, color, d }: { size: number; color: string; d: string }) {
  return (
    <svg aria-hidden="true" width={size} height={size} viewBox="0 0 256 256" fill={color}>
      <path d={d} />
    </svg>
  )
}

function ArrowUpIcon(props: { size: number; color: string }) {
  return <PhosphorIcon {...props} d="M205.66,117.66a8,8,0,0,1-11.32,0L136,59.31V216a8,8,0,0,1-16,0V59.31L61.66,117.66a8,8,0,0,1-11.32-11.32l72-72a8,8,0,0,1,11.32,0l72,72A8,8,0,0,1,205.66,117.66Z" />
}

function PlusIcon(props: { size: number; color: string }) {
  return <PhosphorIcon {...props} d="M224,128a8,8,0,0,1-8,8H136v80a8,8,0,0,1-16,0V136H40a8,8,0,0,1,0-16h80V40a8,8,0,0,1,16,0v80h80A8,8,0,0,1,224,128Z" />
}

function XIcon(props: { size: number; color: string }) {
  return <PhosphorIcon {...props} d="M205.66,194.34a8,8,0,0,1-11.32,11.32L128,139.31,61.66,205.66a8,8,0,0,1-11.32-11.32L116.69,128,50.34,61.66A8,8,0,0,1,61.66,50.34L128,116.69l66.34-66.35a8,8,0,0,1,11.32,11.32L139.31,128Z" />
}

function MicrophoneIcon(props: { size: number; color: string }) {
  return <PhosphorIcon {...props} d="M128,176a48.05,48.05,0,0,0,48-48V64a48,48,0,0,0-96,0v64A48.05,48.05,0,0,0,128,176ZM96,64a32,32,0,0,1,64,0v64a32,32,0,0,1-64,0Zm40,143.6V240a8,8,0,0,1-16,0V207.6A80.11,80.11,0,0,1,48,128a8,8,0,0,1,16,0,64,64,0,0,0,128,0,8,8,0,0,1,16,0A80.11,80.11,0,0,1,136,207.6Z" />
}

function PaperclipIcon({ size, color }: { size: number; color: string }) {
  return (
    <svg aria-hidden="true" width={size} height={size} viewBox="0 0 24 24" fill="none" stroke={color} strokeWidth={2} strokeLinecap="round" strokeLinejoin="round">
      <path d="M13.234 20.252 21 12.3" />
      <path d="m16 6-8.414 8.586a2 2 0 0 0 0 2.828 2 2 0 0 0 2.828 0l8.414-8.586a4 4 0 0 0 0-5.656 4 4 0 0 0-5.656 0l-8.415 8.585a6 6 0 1 0 8.486 8.486" />
    </svg>
  )
}
