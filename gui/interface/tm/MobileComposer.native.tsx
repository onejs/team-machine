import { scheduleWhenIdle } from '~/interface/platform/scheduleWhenIdle'
import { One, type Href, routerStore, useRouter, useKeyboardValues } from 'one'
import { Values, useValue } from 'one/values'
import { Gestures } from 'one/gestures'
import { ease } from './ease'
import { memo, useCallback, useEffect, useInsertionEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import { useLatestRef, useStableCallback } from './useStableCallback'
import { finishMobileVoiceRecording } from './mobileVoiceActivity'
import { hideToast, showToast } from '~/interface/platform/toast'
import { Alert } from '~/interface/platform/alert'
import type { ComposerInputHandle } from './composerInputContract'
import { stageComposerAttachment, sendComposerMessage } from './composerAttachmentQueue'
import { randomID } from '~/features/tm/encryption/random'
import { resolvedPendingSessionId } from '~/features/tm/pendingSessionLaunch'
import { sessionTitle } from '~/features/tm/sessionView'
import { recordDiagnosticEvent } from '~/features/tm/diagnostics'
import { useConformanceScenario } from '~/features/tm/conformanceScenarioContext'
import { useTeamMachineCommands, useTeamMachineSpeechConfig, useTeamMachineConnectionValue } from '~/features/tm/store'
import type { ConnectionStatus } from '~/features/tm/types'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { StoppedReplyError } from '~/features/tm/useTeamMachineActions'
import { sendLaterMinutes, useSendLaterMinutes } from './mobile/sendLaterPref'
import { sendDeliveryChoices } from './sendDeliveries'
import { useRecentChats } from './mobile/mobileChatHistory'
import { showMiniToast } from './mobile/MiniToast'
import { isPipExpanded } from './mobile/pipDismiss'
import { showSendFailureToast } from './mobile/sendFailureToast'
import { type WorkspaceMenuItem } from './WorkspaceMenu'
import {
  appendVoiceDictationNote,
  assignAttachmentMarkers,
  attachmentKey,
  composerTextEdit,
  PASTED_TEXT_ATTACHMENT_THRESHOLD,
  removeAttachmentMarker,
  type Attachment,
} from './composerModel'
import { useSessionShares } from '~/features/share/useShare'
import { cloudConnectionMode, fetchActiveCloudResource } from '~/features/tm/cloud/cloudConnectionRuntime'
import { setShareFileViewer } from './shareStore'
import { shareFileViewUrl } from './shareUrls'
import { settleComposerFocus, useComposerFocusRequest } from './composerFocus'
import { dismissMobileKeyboard, mobileComposerKeyboardLift, refocusMobileKeyboard } from '~/interface/tm/mobile/keyboardControl'
import { openMobileChat } from './mobile/openMobileChat'
import { type ComposerDraft, getComposerDraft, settleComposerSend, stashComposerDraft, subscribeComposerDraft, useComposerDraftControls } from './composerDrafts'
import {
  createLibraryDraft,
  deleteLibraryDraft,
  getRecentMessage,
  rememberRecentMessage,
  updateLibraryDraftBody,
  useLibraryDraftSequence,
} from './draftLibrary'
import { sessionDisplaySlug } from './workspaceModel'
import { DraftsSheet } from './mobile/DraftsSheet.native'
import { useStableValue } from './mobile/useStableMenuActions'
import { removeVoiceTranscript } from './voiceDraftModel'
import {
  MOBILE_COMPOSER_BACK_VISUAL_RESISTANCE,
  MOBILE_SEND_SWIPE_MAX_PULL,
  MOBILE_SEND_SWIPE_VISUAL_RESISTANCE,
  MOBILE_TEXTAREA_SINGLE_LINE_MAX_HEIGHT,
  mobileComposerBlockedSendReason,
  mobileComposerSendSwipeReleaseAction,
  mobileComposerControlAvailable,
  mobileComposerMode,
  mobileComposerPlaceholder,
  mobileComposerTextInputBehavior,
  type AttachSource,
} from './mobileComposerModel'
import { normalizeSttEngine } from './sttTypes'
import { MobileComposerChrome } from './MobileComposerChrome'
import { mentionAtCaret } from './sessionMentions'
import {
  useComposerVoice,
  type MobileVoiceRequest,
} from './useComposerVoice'
import type { ComposerReactions } from './composerReactions'
import {
  type RecentSendTargetItem,
  EMPTY_RECENT_SEND_TARGETS,
  EMPTY_SESSION_ROWS,
  sameRecentSendTargets,
  RecentSendTargetsBridge,
} from './MobileComposerRecentTargets.native'
import {
  KEYBOARD_DRAG_VISUAL_RESISTANCE,
  keyboardIsVisiblyOpen,
  createKeyboardDragGesture,
  createComposerBackGesture,
  createSendSwipeGesture,
} from './mobileComposerGestures'
// initial reserve below the last chat message until the composer reports its real
// height (onHeightChange). a single-line composer measures ~110-140; over-reserve
// slightly so the last message is never hidden on the first frame.
export const MOBILE_COMPOSER_RESERVED_HEIGHT = 118
export const MOBILE_COMPOSER_LIST_GAP = 8

// per-session signature of the quick replies already consumed by a send. once
// the user sends anything, the current summary's suggestions are stale (they were
// for the state BEFORE the reply), so we hide them until the SUGGESTIONS
// THEMSELVES change — otherwise clearing the draft on send makes the just-used
// chips flash back and stay tappable. keyed by the reply contents (not the
// summary seq/ts): heartbeat coalescing (chunks.rs append_or_coalesce) keeps the
// seq but swaps in fresh replies and bumps ts_ms, so a seq key would wrongly
// suppress genuinely-new replies and a ts key would re-show identical ones every
// tick. module-scoped so it survives the single shared composer re-rendering
// across session switches.
const COMPOSER_ERROR_TOAST_ID = 'composer-error'
let composerErrorShown = false
const consumedQuickReplyKey = new Map<string, string>()

// stable signature of a reply set. options are short plain text, so a rare
// control-char join is a cheap, collision-safe key.
function quickReplySignature(replies: string[] | undefined): string {
  return replies && replies.length ? replies.join('') : ''
}

const SEND_TO_PREFIX = '__send-to:'
const SEND_REFOCUS_RETRY_DELAYS_MS = [0, 32, 80, 160, 300, 650] as const
const EMPTY_QUICK_REPLIES: string[] = []
export type { MobileVoiceRequest }

export type MobileComposerSendMenuItem = WorkspaceMenuItem & {
  children?: MobileComposerSendMenuItem[]
  childrenTitle?: string
  payload?: 'required' | 'optional'
  clearComposerOnSelect?: boolean
}

export type MobileComposerSendMenu = {
  label?: string
  items: MobileComposerSendMenuItem[]
  newSession?: {
    title: string
    items: MobileComposerSendMenuItem[]
  }
}

export type MobileComposerWorkflowMenuItem = {
  id: string
  title: string
  subtitle?: string
  disabled?: boolean
}

export type MobileComposerWorkflowMenu = {
  items: MobileComposerWorkflowMenuItem[]
}

export type MobileComposerProps = {
  session?: SessionRow
  sessionId?: string
  connected: boolean
  connectionStatus: ConnectionStatus
  // keep the input editable while a target is being prepared, but block submit
  // with a useful status instead of sending to a temporary presentation id.
  submissionUnavailableReason?: string
  // when set, the composer renders a single idle line (quiet target + one-line
  // input + send) while it is unfocused and empty, and expands to the full
  // two-row layout on focus or as soon as there is content. only the overview
  // opts in; the session screen always shows the full composer.
  idleSingleLine?: boolean
  // the identity pill hanging off the composer's top-left edge (the overview
  // passes its read-only glass pill, the session screen its launch pills).
  floatingTargetContent?: ReactNode
  // sits between the left and right glass capsules, above the composer card.
  floatingCenterContent?: ReactNode
  sendLeadingContent?: ReactNode
  externalPayloadReady?: boolean
  // optional per-surface cap. the session composer keeps the shared eight-line
  // default while the overview stays compact around its draggable divider.
  maxInputLines?: number
  // a flat light-gray field for compact surfaces, sharing the same input logic.
  // glass floats the card as plain native glass in the app's own ink.
  appearance?: 'default' | 'glass'
  // one-tap replies in the leading slot, as the pip offers them.
  reactions?: ComposerReactions
  // a chat leads with its model chip where a surface has no reactions
  modelControl?: boolean
  // at rest the bar shows these icons instead of its input, until someone writes
  restActions?: { write: ReactNode; content: ReactNode }
  // left and right inset of the floating composer from the screen edges. a
  // surface drawn inside a narrower frame (the pip card) passes that frame's.
  sideInset?: number
  // distance from the screen bottom (the docked anchor) up to the composer's
  // bottom edge when the keyboard is HIDDEN — i.e. how far to float it above the
  // native tab bar / home indicator at rest. animated so a
  // change (e.g. the native tab-bar safe-area frame collapsing as the keyboard
  // appears) glides instead of snapping.
  restingLift: number
  // gap left between the composer and the top of the keyboard when it's open.
  keyboardGap?: number
  // the shared native composer is mounted above the navigator, so route focus
  // comes from the screen that registered the current composer surface.
  focused: boolean
  // focus the native input once when this surface becomes active. used for
  // newly-created chats only; existing chats should open without stealing focus.
  autoFocusOnMount?: boolean
  // summarizer-proposed quick replies for this session (latest summary chunk's
  // `suggested_replies`). rendered as tappable chips above an empty input; a tap
  // sends the selected reply through the normal guarded send path.
  suggestedReplies?: string[]
  onHeightChange?: (height: number) => void
  onRestingLayout?: () => void
  // the height the composer stack actually occupies on screen: the measured card
  // plus whatever the shortcut row and corner chrome hang above it. onHeightChange
  // stays the CARD alone because the split seam centers the card on the divider,
  // and folding the overhang into that would slide the card down when the
  // shortcut row opens.
  onOccupiedHeightChange?: (height: number) => void
  onEngagementChange?: (engagement: MobileComposerEngagement) => void
  onCollapsedChange?: (collapsed: boolean) => void
  onSubmit: (sessionId: string, text: string) => Promise<void> | void
  onCreateSession?: () => void
  // native send menu for alternate actions. long-press opens it during normal
  // composing, and tap opens it when the composer is empty.
  // actions may opt into an optional payload so an empty composer can still run them.
  sendMenu?: MobileComposerSendMenu
  onSendMenuSelect?: (id: string, sessionId: string, text: string) => Promise<void> | void
  workflowMenu?: MobileComposerWorkflowMenu
  onWorkflowSelect?: (id: string, sessionId: string, text: string) => Promise<void> | void
  // swipe-left on the send button runs the screen-specific focus action instead
  // of sending: overview opens the selected session, session switches chat/terminal.
  onSwipeSend?: () => void
  // an empty chat composer can be pulled right as one surface: return to the
  // overview or step back through visited chats. this is separate from the
  // send-button gesture above.
  onSwipeBack?: () => void
  // the mirror pull: composer dragged left steps forward through visited chats.
  onSwipeForward?: () => void
  // focused overview chat keeps its draft while the whole surface swipes back.
  swipeBackWithContent?: boolean
  // overview dictation is a quick action and must not open the keyboard/chat.
  annotateVoice?: boolean
  // floating dictation already carries a close button on its target pill.
  hideVoiceCancel?: boolean
  voiceOwnerKey?: string
  // overview row mic quick-action: retargets the composer, then commands the
  // same inline voice recorder used by the composer's own mic.
  voiceRequest?: MobileVoiceRequest
  voiceRequests?: readonly MobileVoiceRequest[]
  onVoiceRequestComplete?: (request: MobileVoiceRequest) => void
}

export type MobileComposerEngagement = {
  sessionId: string
  hasDraft: boolean
  hasContent: boolean
  voiceActive: boolean
  engaged: boolean
  quickReplies: string[]
  pickQuickReply?: (text: string) => void
}

// every send-menu item by id, nested children included. built on a menu pick
// rather than per render: picks are rare, and a self-recursive closure inside
// the composer cannot be memoized by the compiler anyway.
function indexSendMenuItems(sendMenu: MobileComposerSendMenu | undefined) {
  const byId = new Map<string, MobileComposerSendMenuItem>()
  const visit = (items: readonly MobileComposerSendMenuItem[]) => {
    for (const item of items) {
      byId.set(item.id, item)
      if (item.children?.length) visit(item.children)
    }
  }
  visit(sendMenu?.items ?? [])
  visit(sendMenu?.newSession?.items ?? [])
  return byId
}

export const MobileComposer = memo(function MobileComposer({
  session,
  sessionId: explicitSessionId,
  connected,
  connectionStatus,
  submissionUnavailableReason,
  idleSingleLine = false,
  floatingTargetContent,
  floatingCenterContent,
  sendLeadingContent,
  externalPayloadReady = false,
  maxInputLines,
  appearance = 'default',
  reactions,
  modelControl = false,
  restActions,
  sideInset,
  restingLift,
  keyboardGap,
  focused,
  autoFocusOnMount,
  suggestedReplies,
  onHeightChange,
  onRestingLayout,
  onOccupiedHeightChange,
  onEngagementChange,
  onCollapsedChange,
  onSubmit,
  onCreateSession,
  sendMenu: sendMenuProp,
  onSendMenuSelect,
  workflowMenu,
  onWorkflowSelect,
  onSwipeSend,
  onSwipeBack,
  onSwipeForward,
  swipeBackWithContent = false,
  annotateVoice = true,
  hideVoiceCancel = false,
  voiceOwnerKey,
  voiceRequest,
  voiceRequests,
  onVoiceRequestComplete,
}: MobileComposerProps) {
  const conformanceScenario = useConformanceScenario()
  const speechConfig = useTeamMachineSpeechConfig()
  const sttEngine = normalizeSttEngine(speechConfig.stt_engine)
  const customDictionary = speechConfig.custom_dictionary
  const sessionId = explicitSessionId ?? session?.id ?? ''
  const router = useRouter()
  const { prefix: draftPrefix, attachments, libraryDraftId } = useComposerDraftControls(sessionId)
  const connection = useTeamMachineConnectionValue()
  const commands = useTeamMachineCommands()
  const recentChats = useRecentChats()
  const recentSendTargetRowsRef = useRef<readonly SessionRow[]>(EMPTY_SESSION_ROWS)
  const [recentSendTargetsState, setRecentSendTargetsState] = useState<readonly RecentSendTargetItem[]>(EMPTY_RECENT_SEND_TARGETS)
  const recentSendTargetsRef = useRef<readonly RecentSendTargetItem[]>(EMPTY_RECENT_SEND_TARGETS)
  const handleRecentSendTargets = useCallback((next: readonly RecentSendTargetItem[]) => {
    if (sameRecentSendTargets(recentSendTargetsRef.current, next)) return
    recentSendTargetsRef.current = next
    setRecentSendTargetsState(next)
  }, [])
  const { items: sessionShares } = useSessionShares(attachments.length > 0 ? sessionId || undefined : undefined)
  const inputSelection = useRef({ start: 0, end: 0 })
  const [mentionQuery, setMentionQuery] = useState<string | null>(null)
  // the draft while it is only a leading `/word`, which the command list completes.
  const [commandDraft, setCommandDraft] = useState<string | null>(null)
  const attachmentUploads = useRef(new Map<Promise<boolean>, string>())
  const pendingPastes = useRef<{ sessionId: string; start: number; end: number; text: string; valid: boolean }[]>([])
  const libraryDraftSequence = useLibraryDraftSequence(libraryDraftId)
  const [draftsSheetOpen, setDraftsSheetOpen] = useState(false)
  const [sending, setSending] = useState(false)
  const [attachmentTargets, setAttachmentTargets] = useState<readonly string[]>([])
  const attaching = attachmentTargets.some((target) => resolvedPendingSessionId(target) === sessionId)
  // composer errors surface as a toast over the screen, never as a line under
  // the composer that shifts its layout. one id: a newer error replaces the last,
  // and clearing dismisses it.
  const setControlError = useCallback((message: string) => {
    if (message) {
      composerErrorShown = true
      showToast(message, { type: 'error', id: COMPOSER_ERROR_TOAST_ID })
    } else if (composerErrorShown) {
      // every dismiss hands each toaster a new list, which makes react walk the
      // whole app for its readers, and this clears on each session switch
      composerErrorShown = false
      hideToast(COMPOSER_ERROR_TOAST_ID)
    }
  }, [])
  // mail held while the session was paused arrives here once it resumes with a
  // backlog: each message becomes an attachment, and the notice offers Send or Clear.
  const [heldNotice, setHeldNotice] = useState<{ sessionId: string; attachments: Attachment[] } | null>(null)
  const takingHeldMail = useRef(false)
  const heldMailCount = session && session.id === sessionId && !session.paused ? (session.held_mail ?? 0) : 0
  const [inputIsSingleLine, setInputIsSingleLine] = useState(true)
  const inputRef = useRef<ComposerInputHandle>(null)
  const inputFocusedRef = useRef(false)
  // Reactive mirror of inputFocusedRef so composer engagement recomputes on
  // focus/blur — an auto-share must not pop over a focused composer even when it
  // is empty (content-based signals alone miss a focused-but-empty input, and a
  // dictation whose text hasn't landed yet).
  const [inputFocused, setInputFocused] = useState(false)
  const autoFocusedSessionRef = useRef('')
  const draftRef = useRef('')
  const attachmentsRef = useRef<Attachment[]>(attachments)
  const draftDictatedViaVoiceRef = useRef(false)
  const libraryDraftIdRef = useRef(libraryDraftId)
  const sessionRef = useRef(session)
  const sessionIdRef = useRef(sessionId)
  const suggestedRepliesSigRef = useRef('')
  const sendingRef = useRef(false)
  const measuredHeightRef = useRef(0)
  const inputTouchRepairPendingRef = useRef<{ sessionId: string; wasFocused: boolean } | null>(null)
  const scheduledInputFocusTokenRef = useRef(0)
  const focusTokenSessionIdRef = useRef(sessionId)
  const notifyVoiceManualEditRef = useRef<((text: string) => void) | null>(null)
  const hasDraft = draftPrefix !== ''
  const suggestedRepliesSig = quickReplySignature(suggestedReplies)
  const syncDraftRefs = useCallback((next: ComposerDraft) => {
    draftRef.current = next.draft
    attachmentsRef.current = next.attachments
    draftDictatedViaVoiceRef.current = !!next.dictatedViaVoice
    libraryDraftIdRef.current = next.libraryDraftId
  }, [])
  // the mirrors land in an insertion effect, not the render body: a ref write
  // during render bails the whole composer out of the React Compiler. insertion
  // effects run first in the commit, before any layout effect and before a
  // parent passive effect can deliver a focus request for the new target, so
  // the imperative paths (updateDraft, submit) still read the current binding.
  // no deps on purpose: like the render write it replaces, every commit
  // re-asserts the props over any imperative write.
  useInsertionEffect(() => {
    sessionRef.current = session
    sessionIdRef.current = sessionId
    syncDraftRefs(getComposerDraft(sessionId))
    suggestedRepliesSigRef.current = suggestedRepliesSig
    if (focusTokenSessionIdRef.current !== sessionId) {
      // invalidate focus work before a parent passive effect can deliver a
      // request for the newly committed target. doing this in the session-id
      // passive effect races that delivery and can cancel the new request.
      focusTokenSessionIdRef.current = sessionId
      scheduledInputFocusTokenRef.current += 1
      inputSelection.current = { start: 0, end: 0 }
    }
  })
  useLayoutEffect(() => {
    const sync = () => {
      if (sessionIdRef.current === sessionId) syncDraftRefs(getComposerDraft(sessionId))
    }
    const unsubscribe = subscribeComposerDraft(sessionId, sync)
    sync()
    return unsubscribe
  }, [sessionId, syncDraftRefs])

  useEffect(() => {
    setControlError('')
    setMentionQuery(null)
    setCommandDraft(null)
  }, [sessionId])

  const heldMailNoticeCount =
    heldNotice && heldNotice.sessionId === sessionId
      ? heldNotice.attachments.filter((item) => attachments.some((a) => attachmentKey(a) === attachmentKey(item))).length
      : 0

  const mode = mobileComposerMode(session, draftPrefix)
  const textControlAvailable = mobileComposerControlAvailable(session, mode)
  const hasSendTarget = !!session || !!sessionId
  const canAttach = hasSendTarget && connected && !sending && !attaching
  const textInputBehavior = useStableValue(mobileComposerTextInputBehavior(session, draftPrefix))
  const composerPlaceholder = submissionUnavailableReason ?? mobileComposerPlaceholder({
    connectionStatus,
    hasSendTarget,
    session,
    textControlAvailable,
    mode,
  })

  // the docked composer is absolutely anchored to the screen bottom; one derived
  // y moves it between its resting lift (above the tab bar / home indicator) and
  // the keyboard top, following the live keyboard height every frame. restLift
  // eases so the rest target glides when the tab-bar safe area collapses.
  // only the live composer, on the top page, follows the keyboard; the ones on
  // pages under it rest in place.
  const shouldAutoFocusInput = !!autoFocusOnMount && focused && !!sessionId
  const { height: keyboardHeight, visible: keyboardVisible } = useKeyboardValues()
  const focusInputOnce = useCallback((targetSessionId: string) => {
    if (!targetSessionId || sessionIdRef.current !== targetSessionId || !inputRef.current) {
      return false
    }
    autoFocusedSessionRef.current = targetSessionId
    inputRef.current.focus()
    settleComposerFocus(targetSessionId)
    return true
  }, [])
  const scheduleInputRefocus = useCallback((targetSessionId: string) => {
    const token = ++scheduledInputFocusTokenRef.current
    const focusMountedInput = () => {
      if (scheduledInputFocusTokenRef.current !== token || !focusInputOnce(targetSessionId)) return
      scheduledInputFocusTokenRef.current += 1
    }
    focusMountedInput()
    // a request can precede the commit that replaces terminal controls with the input.
    if (scheduledInputFocusTokenRef.current === token) {
      for (const delay of SEND_REFOCUS_RETRY_DELAYS_MS) setTimeout(focusMountedInput, delay)
    }
  }, [focusInputOnce])
  const focusedRef = useRef(focused)
  useInsertionEffect(() => {
    focusedRef.current = focused
    return () => { focusedRef.current = false }
  }, [focused])
  useComposerFocusRequest((targetSessionId) => {
    if (focusedRef.current) scheduleInputRefocus(targetSessionId)
  })
  const restLift = useValue(restingLift)
  const focusProgress = useValue(focused ? 1 : 0)
  // drag-to-minimize state (see KEYBOARD_DRAG_* above). dragDismissY pushes the card
  // down with the finger; dragGrab is the subtle press-scale that stands in for the
  // native glass highlight (the composer's Glass is a pointerEvents:none backdrop, so
  // GlassView's isInteractive can't receive these touches).
  const dragDismissY = useValue(0)
  const dragDismissTranslationY = useValue(0)
  const dragGrab = useValue(0)
  const composerBackX = useValue(0)
  const composerBackTranslationX = useValue(0)
  // a new surface is a new page whose composer already rests in place as the
  // page slides in; only one surface's own lift change glides.
  const restSurface = useRef(voiceOwnerKey)
  useEffect(() => {
    const moved = restSurface.current !== voiceOwnerKey
    restSurface.current = voiceOwnerKey
    if (moved) restLift.set(restingLift)
    else restLift.setSource(ease(restingLift, 220))
  }, [restLift, restingLift, voiceOwnerKey])
  useEffect(() => {
    // focus snaps to 1 so the card rides the keyboard's own curve; a timed blend
    // lags the rising keyboard and lets it cover the card. blur eases out for the
    // case where the keyboard stays up for another input.
    if (focused) focusProgress.set(1)
    else focusProgress.setSource(ease(0, 200))
  }, [focusProgress, focused])
  useEffect(() => {
    if (!shouldAutoFocusInput) return
    if (autoFocusedSessionRef.current === sessionId) return

    scheduleInputRefocus(sessionId)
    return () => { scheduledInputFocusTokenRef.current += 1 }
  }, [scheduleInputRefocus, sessionId, shouldAutoFocusInput])
  const sendSwipeX = useValue(0)
  const sendSwipeTranslationX = useValue(0)
  const sendSwipeOffset = useMemo(() => {
    const { exp, min, multiply, subtract } = Values
    const pull = exp(multiply(min(0, sendSwipeTranslationX), 1 / MOBILE_SEND_SWIPE_MAX_PULL))
    return multiply(subtract(pull, 1), MOBILE_SEND_SWIPE_MAX_PULL / MOBILE_SEND_SWIPE_VISUAL_RESISTANCE)
  }, [sendSwipeTranslationX])
  const sendSwipeMotion = useMemo(() => ({ x: sendSwipeX }), [sendSwipeX])

  // --- drag the composer down to minimize the keyboard ---
  // the composer pulls give one soft tap when the pull takes
  // hold and nothing after it, no beats along the way and none at the threshold.
  const dragSoftHaptic = useCallback(() => {
    void One.Haptics.impact('soft')
  }, [])
  // a stable callback, not useCallback: the keyboard drag gesture calls it, and a
  // ref touched from a gesture builder reads as render-time access to the compiler.
  const dismissKeyboardFromDrag = useStableCallback(() => {
    scheduledInputFocusTokenRef.current += 1
    inputTouchRepairPendingRef.current = null
    dismissMobileKeyboard()
  })
  const readSessionId = useStableCallback(() => sessionIdRef.current)
  const keyboardDragGesture = useMemo(
    () =>
      createKeyboardDragGesture({
        keyboardHeight,
        dragDismissY,
        dragDismissTranslationY,
        dragGrab,
        dragSoftHaptic,
        dismissKeyboardFromDrag,
        readSessionId,
      }),
    [dismissKeyboardFromDrag, dragDismissTranslationY, dragDismissY, dragGrab, dragSoftHaptic, keyboardHeight, readSessionId]
  )

  // how far the corner chrome hangs above the card, which the feed reserves too
  const chromeOverhangRef = useRef(0)
  const reportOccupiedHeight = useCallback(() => {
    const card = measuredHeightRef.current
    if (!card) return
    onOccupiedHeightChange?.(card + chromeOverhangRef.current)
  }, [onOccupiedHeightChange])
  const handleComposerHeight = useCallback(
    (measured: number) => {
      const height = Math.ceil(measured)
      if (!height || measuredHeightRef.current === height) return
      measuredHeightRef.current = height
      onHeightChange?.(height)
      reportOccupiedHeight()
    },
    [onHeightChange, reportOccupiedHeight]
  )
  // a page's composer that becomes live again reports the height it kept while
  // it rested under another page.
  const wasFocusedRef = useRef(focused)
  useEffect(() => {
    const regained = focused && !wasFocusedRef.current
    wasFocusedRef.current = focused
    if (!regained || !measuredHeightRef.current) return
    onHeightChange?.(measuredHeightRef.current)
    reportOccupiedHeight()
  }, [focused, onHeightChange, reportOccupiedHeight])
  const handleChromeOverhangChange = useCallback(
    (overhang: number) => {
      if (overhang === chromeOverhangRef.current) return
      chromeOverhangRef.current = overhang
      reportOccupiedHeight()
    },
    [reportOccupiedHeight]
  )

  function updateDraft(text: string, dictatedViaVoiceArg?: boolean) {
    const dictatedViaVoice = dictatedViaVoiceArg ?? draftDictatedViaVoiceRef.current
    // iOS can emit the first command letter before the post-slash keyboard
    // traits disarm Shift. Slash command names are lowercase, so normalize only
    // that leading token and preserve normal sentence capitalization elsewhere.
    const nextText = text.startsWith('/')
      ? text.replace(/^\/\S*/, (command) => command.toLowerCase())
      : text
    const nextDictatedViaVoice = !!dictatedViaVoice && !!nextText.trim()
    draftRef.current = nextText
    draftDictatedViaVoiceRef.current = nextDictatedViaVoice
    const libraryId = libraryDraftIdRef.current
    // height is native-driven (multiline auto-size); nothing to compute here. no
    // char-width estimate — proportional fonts make any estimate wrong — and no
    // onContentSizeChange round-trip either, which on Fabric never grew the box.
    stashComposerDraft(sessionIdRef.current, {
      draft: nextText,
      attachments: attachmentsRef.current,
      dictatedViaVoice: nextDictatedViaVoice,
      libraryDraftId: libraryId,
    })
    // in draft mode, mirror the text into the saved library draft (recomputes its
    // slug from the first four words). this is the "saves automatically" path.
    if (libraryId) updateLibraryDraftBody(libraryId, nextText)
  }

  function updateAttachments(nextAttachments: Attachment[], nextDraftArg?: string) {
    const nextDraft = nextDraftArg ?? draftRef.current
    const nextDictatedViaVoice = draftDictatedViaVoiceRef.current && !!nextDraft.trim()
    draftRef.current = nextDraft
    attachmentsRef.current = nextAttachments
    draftDictatedViaVoiceRef.current = nextDictatedViaVoice
    // height is native-driven; attachments don't change the TextInput's content,
    // so there is nothing height-related to do here.
    stashComposerDraft(sessionIdRef.current, {
      draft: nextDraft,
      attachments: nextAttachments,
      dictatedViaVoice: nextDictatedViaVoice,
      libraryDraftId: libraryDraftIdRef.current,
    })
  }

  useEffect(() => {
    if (!focused || !heldMailCount || takingHeldMail.current) return
    takingHeldMail.current = true
    const targetId = sessionId
    commands
      .pauseSession(targetId, 'take')
      .then(async ({ held = [] }) => {
        const staged = assignAttachmentMarkers(
          await Promise.all(
            held.map((mail, index) =>
              stageComposerAttachment({
                sessionId: targetId,
                text: mail.body,
                type: 'text/plain',
                name: `${mail.from_slug ?? mail.from} ${index + 1}.txt`,
              }),
            ),
          ),
        )
        if (!staged.length) return
        const current = getComposerDraft(targetId)
        const attachments = assignAttachmentMarkers([...current.attachments, ...staged])
        const markers = attachments.slice(current.attachments.length).map((item) => item.marker).join(' ')
        const draft = current.draft ? `${current.draft} ${markers}` : markers
        if (sessionIdRef.current === targetId) {
          inputRef.current?.replaceDraft(draft)
          updateAttachments(attachments, draft)
        } else {
          stashComposerDraft(targetId, { ...current, draft, attachments })
        }
        setHeldNotice({ sessionId: targetId, attachments: attachments.slice(current.attachments.length) })
      })
      .catch((error: unknown) => {
        setControlError(error instanceof Error ? error.message : "Couldn't open the messages held while paused")
      })
      .finally(() => {
        takingHeldMail.current = false
      })
  }, [commands, focused, heldMailCount, sessionId, setControlError])

  function updateInputDraft(text: string) {
    const previous = draftRef.current
    const edit = composerTextEdit(previous, text)
    for (const paste of pendingPastes.current) {
      if (paste.sessionId !== sessionIdRef.current || !paste.valid) continue
      if (edit.end <= paste.start) {
        const shift = edit.inserted.length - (edit.end - edit.start)
        paste.start += shift
        paste.end += shift
      } else if (edit.start < paste.end) paste.valid = false
    }
    updateDraft(text)
    setCommandDraft(/^\/\S*$/.test(text) ? text : null)
    notifyVoiceManualEditRef.current?.(text)
    if (edit.inserted.length <= PASTED_TEXT_ATTACHMENT_THRESHOLD) return
    const paste = { sessionId: sessionIdRef.current, start: edit.start, end: edit.start + edit.inserted.length, text: edit.inserted, valid: true }
    if (!paste.sessionId) return
    pendingPastes.current.push(paste)
    // a promise chain rather than try/catch: optional chains inside a try block
    // make the React Compiler bail on the whole composer. the catch covers the
    // upload and the splice alike, as the try it replaces did.
    const upload = stageComposerAttachment({ sessionId: paste.sessionId, text: paste.text, type: 'text/plain', name: 'pasted-text.txt' })
      .then((uploaded) => {
        if (!paste.valid) return true
        const targetId = resolvedPendingSessionId(paste.sessionId)
        const current = getComposerDraft(targetId)
        const body = current.draft
        if (body.slice(paste.start, paste.end) !== paste.text) return true
        const nextAttachments = assignAttachmentMarkers([...current.attachments, uploaded])
        const attachment = nextAttachments[nextAttachments.length - 1]!
        const marker = attachment.marker!
        const nextDraft = body.slice(0, paste.start) + marker + body.slice(paste.end)
        const shift = marker.length - paste.text.length
        for (const other of pendingPastes.current) {
          if (other !== paste && other.sessionId === paste.sessionId && other.start >= paste.end) {
            other.start += shift
            other.end += shift
          }
        }
        if (sessionIdRef.current === targetId) {
          // keep the native input mounted while its controlled value changes.
          const moveCaret = (offset: number) => offset <= paste.start ? offset : offset >= paste.end ? offset + shift : paste.start + marker.length
          const selection = { start: moveCaret(inputSelection.current.start), end: moveCaret(inputSelection.current.end) }
          inputRef.current?.replaceDraft(nextDraft, selection)
          inputSelection.current = selection
          updateAttachments(nextAttachments, nextDraft)
        } else {
          stashComposerDraft(targetId, { ...current, draft: nextDraft, attachments: nextAttachments })
        }
        return true
      })
      .catch((error: unknown) => {
        recordDiagnosticEvent('composer.paste_attachment_failed', {
          sessionId: paste.sessionId,
          error: error instanceof Error ? error.message : String(error),
        })
        if (sessionIdRef.current === paste.sessionId) setControlError("Couldn't attach the paste; it stays as text")
        return false
      })
      .then((attached) => {
        pendingPastes.current = pendingPastes.current.filter((item) => item !== paste)
        return attached
      })
    attachmentUploads.current.set(upload, paste.sessionId)
    void upload.finally(() => attachmentUploads.current.delete(upload))
  }

  function attachmentShare(attachment: Attachment, source: SessionRow | undefined, sourceId: string) {
    return sessionShares.find((share) => share.id === attachment.shareId || share.path === attachment.path) ??
      (attachment.shareId ? {
        id: attachment.shareId,
        kind: 'file' as const,
        title: attachment.name ?? attachment.path,
        path: attachment.path,
        mimeType: attachment.mimeType,
        machineId: source?.machine_id ?? undefined,
        sessionId: resolvedPendingSessionId(sourceId),
        createdAtMs: 0,
      } : undefined)
  }

  function openAttachment(attachment: Attachment) {
    const item = attachmentShare(attachment, sessionRef.current, sessionId)
    if (!item) return
    setShareFileViewer({
      item,
      viewUrl: cloudConnectionMode() === 'edge'
        ? undefined
        : shareFileViewUrl(connection, item),
    })
    router.push('/share/file-viewer')
  }

  async function copyAttachment(attachment: Attachment, source: SessionRow | undefined, sourceId: string, targetId: string) {
    if (attachment.pendingUpload) {
      const uploaded = await stageComposerAttachment({ ...attachment.pendingUpload, sessionId: targetId })
      return { ...uploaded, marker: attachment.marker }
    }
    const item = attachmentShare(attachment, source, sourceId)
    if (!item) throw new Error('Attachment is unavailable. Add it again and resend.')
    let bytes: Uint8Array
    if (cloudConnectionMode() === 'edge') {
      if (!item.machineId) throw new Error('The attachment’s machine is unavailable')
      const response = await fetchActiveCloudResource({
        machineID: item.machineId,
        resourceKind: 'share',
        resourceID: item.id,
        path: `/api/share/item/${encodeURIComponent(item.id)}/view`,
      })
      if (response.prelude.status < 200 || response.prelude.status >= 300) {
        throw new Error(`Couldn’t read ${item.title}`)
      }
      bytes = response.body
    } else {
      const url = shareFileViewUrl(connection, item)
      if (!url) throw new Error('Attachment is unavailable. Add it again and resend.')
      const response = await fetch(url)
      if (!response.ok) throw new Error(`Couldn’t read ${item.title}`)
      bytes = new Uint8Array(await response.arrayBuffer())
    }
    const temporary = new One.FileSystem.File(One.FileSystem.Paths.cache, `composer-send-${randomID()}`)
    let uploaded: Attachment | undefined
    let copyFailure: { error: unknown } | undefined
    try {
      await temporary.write(bytes)
      uploaded = await stageComposerAttachment({
        sessionId: targetId,
        uri: temporary.uri,
        name: attachment.name ?? item.title,
        type: attachment.mimeType,
      })
    } catch (error) {
      copyFailure = { error }
    }
    await One.FileSystem.delete(temporary.uri).catch(() => {})
    if (copyFailure) throw copyFailure.error
    return { ...uploaded!, marker: attachment.marker }
  }

  function removeAttachments(removed: readonly Attachment[]) {
    const keys = new Set(removed.map(attachmentKey))
    const nextAttachments = attachmentsRef.current.filter((item) => !keys.has(attachmentKey(item)))
    updateAttachments(nextAttachments, removed.reduce((text, item) => removeAttachmentMarker(text, item.marker), draftRef.current))
  }

  // a shell takes explicit terminal commands only: say so before the mic opens
  // or a send goes out.
  function refuseShellTarget() {
    if (sessionRef.current?.harness !== 'shell') return false
    setControlError('Shell sessions accept explicit terminal commands.')
    return true
  }

  async function submitText(
    text: string,
    attachments: Attachment[],
    clearComposer: boolean,
    submitter: (sessionId: string, text: string) => Promise<void> | void = onSubmit,
    destination?: SessionRow,
  ) {
    const activeSessionId = sessionIdRef.current
    const sendPath = routerStore.routeInfo?.pathname
    const uploads = [...attachmentUploads.current].filter(([, target]) => target === activeSessionId).map(([upload]) => upload)
    if (uploads.length) {
      const uploaded = await Promise.all(uploads)
      if (sessionIdRef.current !== activeSessionId || uploaded.some((ok) => !ok)) return
      text = draftRef.current
      attachments = attachmentsRef.current
    }
    const previousDraft = getComposerDraft(activeSessionId)
    const activeSession = sessionRef.current
    function reportSendFailure(error: unknown) {
      if (!destination && focusedRef.current && sessionIdRef.current === activeSessionId
        && routerStore.routeInfo?.pathname === sendPath && !(activeSession && isPipExpanded())) {
        setControlError(error instanceof Error ? error.message : String(error))
        return
      }
      showSendFailureToast(destination?.id ?? activeSessionId, destination ?? activeSession)
    }
    const trimmedText = text.trim()
    const textDictatedViaVoice = draftDictatedViaVoiceRef.current && !!trimmedText
    const payloadMode = mobileComposerMode(activeSession, trimmedText)
    const payloadControlAvailable = mobileComposerControlAvailable(activeSession, payloadMode)
    if (
      !activeSessionId ||
      sendingRef.current ||
      connectionStatus === 'fixture' ||
      (!trimmedText && attachments.length === 0 && !hasExternalPayloadRef.current)
    ) {
      return
    }
    if (refuseShellTarget()) return
    if (activeSession?.exited_at_ms != null && payloadMode !== 'Send' && submitter === onSubmit) {
      sendingRef.current = true
      setSending(true)
      let result
      try {
        result = await commands.resumeSession(activeSession)
      } catch (error) {
        sendingRef.current = false
        setSending(false)
        reportSendFailure(error)
        return
      }
      sendingRef.current = false
      setSending(false)
      if (!result) return
      if (result.new_id !== activeSession.id) void openMobileChat(result.new_id, { waitForSession: true })
      submitter = (_sessionId, payload) => onSubmit(result.new_id, payload)
    }

    // still gate on control availability when we HAVE a session object
    // (otherwise the coordinator targeting path works without one). voice/menu
    // submissions reach here directly (not via submitSendPress), so surface the
    // block instead of silently discarding a payload the user already produced.
    if (activeSession && !payloadControlAvailable) {
      setControlError(
        mobileComposerBlockedSendReason({
          hasContent: true,
          hasSendTarget: true,
          connectionStatus,
          sending: false,
          textControlAvailable: false,
          mode: payloadMode,
        }) ?? 'Message not sent'
      )
      void One.Haptics.selection()
      return
    }

    sendingRef.current = true
    const payloadText = textDictatedViaVoice && annotateVoice ? appendVoiceDictationNote(trimmedText) : trimmedText
    rememberRecentMessage(trimmedText, { sessionSlug: sessionRef.current && sessionDisplaySlug(sessionRef.current) })
    // sending is a reply to the current suggestions, so they are now stale — mark
    // this exact reply set consumed so the chips don't flash back when the draft
    // clears below. they return only when the SUGGESTIONS change (new content),
    // which correctly covers heartbeat coalescing that swaps replies at one seq.
    const consumedSuggestionSignature = destination ? undefined : suggestedRepliesSigRef.current
    if (consumedSuggestionSignature) {
      consumedQuickReplyKey.set(activeSessionId, consumedSuggestionSignature)
    }
    setSending(true)
    setControlError('')
    let cleared: { sessionId: string; draft: ComposerDraft; placeholder: ComposerDraft } | undefined
    const clearBeforeSubmit = (targetId: string, expectedAttachments: Attachment[]) => {
      const draftId = resolvedPendingSessionId(targetId)
      const current = getComposerDraft(draftId)
      const sameDraft = draftId === activeSessionId
        ? current === previousDraft
        : current.draft === previousDraft.draft && current.attachments === expectedAttachments &&
          current.libraryDraftId === previousDraft.libraryDraftId
      if (!sameDraft) return
      stashComposerDraft(draftId, { draft: '', attachments: [] })
      if (sessionIdRef.current === draftId) syncDraftRefs(getComposerDraft(draftId))
      cleared = { sessionId: draftId, draft: current, placeholder: getComposerDraft(draftId) }
    }
    // only the delivery sits in the try. the bookkeeping after it carries
    // conditions and optional chains, which inside a try block make the React
    // Compiler bail on the whole composer; none of it throws.
    let failure: { error: unknown } | undefined
    try {
      if (destination && attachments.length) {
        // staged files belong to the chat that uploaded them.
        const copied: Attachment[] = []
        for (const attachment of attachments) {
          copied.push(await copyAttachment(attachment, activeSession, activeSessionId, destination.id))
        }
        attachments = copied
      }
      await sendComposerMessage(
        activeSessionId, payloadText, attachments, previousDraft.attachments, submitter,
        clearComposer ? clearBeforeSubmit : undefined,
      )
    } catch (error) {
      failure = { error }
    }
    const deliveredSessionId = resolvedPendingSessionId(activeSessionId)
    if (cleared) {
      settleComposerSend(cleared.sessionId, cleared.draft, cleared.placeholder, !failure)
      if (sessionIdRef.current === cleared.sessionId) syncDraftRefs(getComposerDraft(cleared.sessionId))
    }
    if (!failure) {
      // keep send feedback to the single light selection tick
      // fired on press instead of a second impact buzz on delivery.
      if (destination) showMiniToast(`Sent to ${sessionTitle(destination)}`, { durationMs: 2500 })
    } else {
      const err = failure.error
      if (
        consumedSuggestionSignature &&
        consumedQuickReplyKey.get(deliveredSessionId) === consumedSuggestionSignature
      ) {
        consumedQuickReplyKey.delete(deliveredSessionId)
      }
      if (!(err instanceof StoppedReplyError)) reportSendFailure(err)
    }
    sendingRef.current = false
    setSending(false)
  }

  async function finishVoiceForSubmit() {
    const activeSessionId = sessionIdRef.current
    await finishMobileVoiceRecording(activeSessionId)
    if (sessionIdRef.current !== activeSessionId) return
    const current = getComposerDraft(activeSessionId)
    syncDraftRefs(current)
    return current
  }

  async function submit() {
    const current = await finishVoiceForSubmit()
    if (!current) return
    await submitText(current.draft, current.attachments, true)
  }

  async function submitSendMenuItem(id: string) {
    if (id.startsWith(SEND_TO_PREFIX)) {
      const destination = recentSendTargetRowsRef.current.find((target) => `${SEND_TO_PREFIX}${target.id}` === id)
      if (!destination || destination.id === sessionIdRef.current) return
      const current = await finishVoiceForSubmit()
      if (!current) return
      await submitText(current.draft, current.attachments, true, (_sourceId, payload) =>
        commands.sendMessageToSession(destination.id, payload, undefined, {
          confirmDelivery: true,
          machineId: destination.machine_id ?? undefined,
        }), destination)
      return
    }
    const options = sendDeliveryChoices(sendLaterMinutes()).find((choice) => choice.id === id)?.delivery()
    if (options) {
      const current = await finishVoiceForSubmit()
      if (!current) return
      await submitText(current.draft, current.attachments, true, (activeSessionId, payload) =>
        commands.sendToSession(activeSessionId, payload, options)
      )
      return
    }
    if (!onSendMenuSelect) return
    const current = await finishVoiceForSubmit()
    if (!current) return
    await submitText(
      current.draft,
      current.attachments,
      indexSendMenuItems(sendMenu).get(id)?.clearComposerOnSelect !== false,
      (activeSessionId, payload) => onSendMenuSelect(id, activeSessionId, payload)
    )
  }

  const handleInputLayout = useCallback((height: number) => {
    setInputIsSingleLine(height < MOBILE_TEXTAREA_SINGLE_LINE_MAX_HEIGHT)
  }, [])

  const handleInputFocus = useCallback(() => {
    inputFocusedRef.current = true
    setInputFocused(true)
  }, [])

  const handleInputBlur = useCallback(() => {
    inputFocusedRef.current = false
    setInputFocused(false)
    setMentionQuery(null)
  }, [])

  const handleInputSelectionChange = useCallback((selection: { start: number; end: number }) => {
    inputSelection.current = selection
    if (!inputFocusedRef.current) return
    setMentionQuery(selection.start === selection.end
      ? mentionAtCaret(draftRef.current, selection.end)?.query ?? null
      : null)
  }, [])

  function completeMention(name: string) {
    const { start, end } = inputSelection.current
    if (!inputFocusedRef.current || start !== end) return
    const text = draftRef.current
    const mention = mentionAtCaret(text, start)
    if (!mention || mention.query !== mentionQuery) return
    const tail = text.slice(mention.end)
    const replacement = `@${name}${tail ? '' : ' '}`
    const next = text.slice(0, mention.start) + replacement + tail
    const caret = mention.start + replacement.length
    const selection = { start: caret, end: caret }
    inputSelection.current = selection
    inputRef.current?.replaceDraft(next, selection)
    updateInputDraft(next)
    setMentionQuery(null)
  }

  function completeCommand(name: string) {
    const next = `/${name} `
    const selection = { start: next.length, end: next.length }
    inputSelection.current = selection
    inputRef.current?.replaceDraft(next, selection)
    updateInputDraft(next)
  }

  // a tap on the input while the keyboard is down must reopen it. after a drag
  // dismiss the TextInput can still be the native first responder (keyboard
  // hidden), so the first tap does not re-present the keyboard on its own.
  // record the input touch early, then run the current-input repair after the
  // native tap has finished.
  const handleInputTouchStart = useCallback(() => {
    const activeSessionId = sessionIdRef.current
    if (!activeSessionId) return
    if (keyboardIsVisiblyOpen(keyboardHeight.get())) {
      return
    }
    inputTouchRepairPendingRef.current = { sessionId: activeSessionId, wasFocused: inputFocusedRef.current }
  }, [keyboardHeight])

  const handleInputTouchEnd = useCallback(() => {
    const touch = inputTouchRepairPendingRef.current
    inputTouchRepairPendingRef.current = null
    if (!touch || touch.sessionId !== sessionIdRef.current) return
    if (touch.wasFocused && inputFocusedRef.current) refocusMobileKeyboard()
    else focusInputOnce(touch.sessionId)
  }, [focusInputOnce])

  const handleInputTouchCancel = useCallback(() => {
    inputTouchRepairPendingRef.current = null
  }, [])

  // --- draft library (the "+" menu: Attach / Draft / Drafts) ---
  // every draft is edited in the full-screen zen editor (`app/draft/[id]`), never
  // inline in this box. pushing it makes this composer's shared surface inactive,
  // so there is exactly one writing surface on screen; the editor hands the text
  // back through the per-session composer draft when it closes.
  const openDraftEditor = useCallback(
    (id: string) => {
      setDraftsSheetOpen(false)
      router.push(
        `/draft/${encodeURIComponent(id)}?session=${encodeURIComponent(sessionIdRef.current)}` as Href
      )
    },
    [router, setDraftsSheetOpen]
  )

  // "Draft": move whatever is in the composer into a new saved draft and open it
  // in the editor. already holding a draft → just reopen that one rather than
  // forking a duplicate copy of the same text.
  const startDraft = useCallback(() => {
    void One.Haptics.selection()
    const existing = libraryDraftIdRef.current
    if (existing) {
      openDraftEditor(existing)
      return
    }
    const created = createLibraryDraft(draftRef.current)
    // the TEXT lives in the draft now, so the composer lets go of it — but the
    // staged attachments stay right here. a LibraryDraft holds a body and nothing
    // else, so moving them into it would destroy them, and the zen editor is a
    // writing surface with nowhere to show a picture anyway.
    draftRef.current = ''
    draftDictatedViaVoiceRef.current = false
    stashComposerDraft(sessionIdRef.current, {
      draft: '',
      attachments: attachmentsRef.current,
      dictatedViaVoice: false,
    })
    openDraftEditor(created.id)
  }, [openDraftEditor])

  // open a saved draft — from the "+ → Drafts" submenu, the drafts sheet, or the
  // composer's own "Draft N" chip.
  const openDraft = useCallback(
    (id: string) => {
      void One.Haptics.selection()
      openDraftEditor(id)
    },
    [openDraftEditor]
  )

  const [clearedDraft, setClearedDraft] = useState<{
    sessionId: string
    text: string
    libraryDraftId?: string
    dictatedViaVoice: boolean
  }>()
  const clearDraftText = useStableCallback(() => {
    const text = draftRef.current
    if (!text.trim()) return
    void One.Haptics.selection()
    rememberRecentMessage(text, {
      preserveWhitespace: true,
      sessionSlug: sessionRef.current && sessionDisplaySlug(sessionRef.current),
    })
    setClearedDraft({
      sessionId: sessionIdRef.current,
      text,
      libraryDraftId: libraryDraftIdRef.current,
      dictatedViaVoice: draftDictatedViaVoiceRef.current,
    })
    libraryDraftIdRef.current = undefined
    updateInputDraft('')
  })
  const undoClearDraft = useStableCallback(() => {
    if (clearedDraft?.sessionId !== sessionIdRef.current || draftRef.current.trim()) return
    void One.Haptics.selection()
    libraryDraftIdRef.current = clearedDraft.libraryDraftId
    updateDraft(clearedDraft.text, clearedDraft.dictatedViaVoice)
    setClearedDraft(undefined)
  })

  // "×" on the Draft chip: leave draft mode and clear the composer. the draft stays
  // saved in the library (it was autosaved as you typed) and can be reopened.
  const exitDraft = useCallback(() => {
    void One.Haptics.selection()
    libraryDraftIdRef.current = undefined
    draftRef.current = ''
    attachmentsRef.current = []
    draftDictatedViaVoiceRef.current = false
    stashComposerDraft(sessionIdRef.current, { draft: '', attachments: [], dictatedViaVoice: false })
  }, [])

  const openDraftsSheet = useCallback(() => {
    void One.Haptics.selection()
    setDraftsSheetOpen(true)
  }, [setDraftsSheetOpen])

  const deleteDraft = useCallback((id: string) => {
    // if the open draft is the one being deleted, leave draft mode first (clears
    // the composer + unbinds), then always remove it from the library.
    if (libraryDraftIdRef.current === id) exitDraft()
    deleteLibraryDraft(id)
  }, [exitDraft])

  const openRecentMessage = useCallback((id: string) => {
    const message = getRecentMessage(id)
    if (!message) return
    void One.Haptics.selection()
    setClearedDraft(undefined)
    libraryDraftIdRef.current = undefined
    draftRef.current = message.body
    draftDictatedViaVoiceRef.current = false
    stashComposerDraft(sessionIdRef.current, {
      draft: message.body,
      attachments: attachmentsRef.current,
      dictatedViaVoice: false,
    })
  }, [])
  // the "Draft N" number is read live from the library by id, so the hydration
  // renumber (which fixes monotonicity for drafts created before disk loaded) is
  // reflected here without any stale denormalized copy.
  const draftLabel = libraryDraftSequence == null ? undefined : `Draft ${libraryDraftSequence}`

  const {
    voicePhase,
    voiceBusy,
    voiceRecording,
    voiceVisuallyActive,
    voiceSendReady,
    voiceButtonDisabled,
    handleVoiceAccessibilityPress,
    handleVoicePressIn,
    handleVoicePressOut,
    stopVoiceForConfirmation,
    notifyVoiceManualEdit,
  } = useComposerVoice({
    sessionId,
    hasSendTarget,
    // recording only fills the draft, so it is gated on the recorder being free
    // and nothing else. tying it to hasSendTarget/textControlAvailable meant a
    // composer that had not connected yet refused to record at all, losing the
    // message the user wanted to have waiting the moment it did connect. send
    // stays gated on its own; a blocked send still reports its reason.
    canOpenVoiceBase: true,
    refuseVoiceStart: refuseShellTarget,
    sttEngine,
    customDictionary: customDictionary ?? [],
    draftRef,
    draftDictatedViaVoiceRef,
    attachmentsRef,
    sessionIdRef,
    inputRef,
    updateDraft,
    submitText,
    setControlError,
    voiceRequest,
    voiceRequests,
    onVoiceRequestComplete,
    voiceOwnerKey,
    conformanceTranscript: conformanceScenario
      ? 'Review the deterministic voice transcript'
      : undefined,
  })
  useInsertionEffect(() => {
    notifyVoiceManualEditRef.current = notifyVoiceManualEdit
  })

  // the overview's idle affordance: one line while there is genuinely nothing in
  // flight. anything the user has started — focus, typed text, an attachment, a
  // named draft, voice, or a staged image — expands to the full two-row composer,
  // so the collapse can never hide state the user needs to see.
  //
  // this gated on `inputFocused` alone for a while, to keep dictation from
  // reflowing the chrome. But collapsed is not a chrome detail here: it holds the
  // glass capsules down over the input row, keeps the input inset between them
  // instead of taking the band, and renders the send button at opacity 0 with
  // `pointerEvents: none`. So dictating — the one path that fills the draft
  // WITHOUT focusing the input — produced text you could not send and a send
  // button you could not even see. Content has to reopen the band.
  //
  // note: `focused` comes from the active surface and is true whenever the
  // overview is on screen, so it cannot gate this. keyboard focus on the input
  // is `inputFocused`.
  // derived outside the memo: the provider and every engagement reader only
  // care whether there is a draft, so a keystroke must not publish a new object.
  const hasExternalPayload = Boolean(externalPayloadReady)
  const hasExternalPayloadRef = useLatestRef(hasExternalPayload)
  useEffect(() => {
    if (hasDraft) setClearedDraft(undefined)
  }, [hasDraft])
  const canUndoClear = !hasDraft && clearedDraft?.sessionId === sessionId
  const collapsed =
    idleSingleLine &&
    !inputFocused &&
    !hasDraft &&
    !canUndoClear &&
    attachments.length === 0 &&
    // `attaching` covers the picker + upload window, during which the image is
    // not in `attachments` yet. without it the composer collapses mid-upload.
    !attaching &&
    !draftLabel &&
    !voiceVisuallyActive
  useEffect(() => {
    onCollapsedChange?.(collapsed)
  }, [collapsed, onCollapsedChange])
  const composerSwipeIdle =
    swipeBackWithContent || voiceVisuallyActive || (
      !hasDraft &&
      attachments.length === 0 &&
      !attaching &&
      !draftLabel &&
      !sending
    )
  const canSwipeComposerBack = !!onSwipeBack && composerSwipeIdle
  const canSwipeComposerForward = !!onSwipeForward && composerSwipeIdle
  // the composer holds its rest until the keyboard's top passes it, then rides
  // the keyboard. following the keyboard from its first point dropped the card
  // behind the rising keyboard and snapped it back up at the end of a dismiss.
  const composerMotion = useMemo(() => {
    const { add, subtract, multiply, max, min } = Values
    const lift = multiply(
      focusProgress,
      mobileComposerKeyboardLift(restLift, keyboardHeight, keyboardVisible, keyboardGap),
    )
    const pull = multiply(max(0, dragDismissY), KEYBOARD_DRAG_VISUAL_RESISTANCE)
    const forward = canSwipeComposerForward ? composerBackX : max(0, composerBackX)
    const back = canSwipeComposerBack ? forward : min(0, forward)
    return {
      x: multiply(back, MOBILE_COMPOSER_BACK_VISUAL_RESISTANCE),
      y: subtract(pull, add(restLift, lift)),
      scale: subtract(1, multiply(dragGrab, 0.008)),
    }
  }, [
    canSwipeComposerBack,
    canSwipeComposerForward,
    composerBackX,
    dragDismissY,
    dragGrab,
    focusProgress,
    keyboardGap,
    keyboardHeight,
    keyboardVisible,
    restLift,
  ])
  // stable callbacks rather than ref mirrors: the gesture builder below would
  // otherwise reach a ref the compiler assumes it may read during render.
  const commitComposerBack = useStableCallback(() => {
    dismissMobileKeyboard()
    onSwipeBack?.()
  })
  const commitComposerForward = useStableCallback(() => {
    dismissMobileKeyboard()
    onSwipeForward?.()
  })
  const composerBackGesture = useMemo(
    () =>
      createComposerBackGesture({
        composerBackTranslationX,
        composerBackX,
        canSwipeComposerBack,
        canSwipeComposerForward,
        dragSoftHaptic,
        commitComposerBack,
        commitComposerForward,
        enabled: (canSwipeComposerBack || canSwipeComposerForward) &&
          (swipeBackWithContent || (!inputFocused && !hasDraft)),
      }),
    [
      canSwipeComposerBack,
      canSwipeComposerForward,
      commitComposerBack,
      commitComposerForward,
      composerBackTranslationX,
      composerBackX,
      dragSoftHaptic,
      hasDraft,
      inputFocused,
      swipeBackWithContent,
    ]
  )
  const composerDragGesture = useMemo(
    () =>
      // both recognizers stay mounted for the composer's lifetime: swapping the
      // tree during keyboard progress can cancel a live recognizer.
      Gestures.race(keyboardDragGesture, composerBackGesture),
    [composerBackGesture, keyboardDragGesture]
  )

  // the feed renders these below the latest message, but the composer remains
  // their authority because it owns draft, availability, send, and consumption state.
  const suggestionsConsumed =
    suggestedRepliesSig !== '' && consumedQuickReplyKey.get(sessionId) === suggestedRepliesSig
  const quickReplies =
    suggestedReplies &&
    suggestedReplies.length > 0 &&
    !hasDraft &&
    !suggestionsConsumed &&
    !sending &&
    hasSendTarget &&
    connectionStatus !== 'fixture' &&
    textControlAvailable
      ? suggestedReplies
      : EMPTY_QUICK_REPLIES
  const pickQuickReply = useStableCallback((text: string) => {
    if (sendingRef.current) return
    void One.Haptics.selection()
    void submitText(text, [], false)
  })

  const composerEngagement = useMemo<MobileComposerEngagement>(() => {
    const hasContent = hasDraft || attachments.length > 0
    const voiceActive = voicePhase !== 'idle'
    return {
      sessionId,
      hasDraft,
      hasContent,
      voiceActive,
      // A focused composer counts as engaged even when empty, so an auto-share
      // never pops over active input regardless of whether text/draft is present.
      engaged: hasContent || voiceActive || inputFocused,
      quickReplies,
      pickQuickReply,
    }
  }, [attachments.length, hasDraft, inputFocused, pickQuickReply, quickReplies, sessionId, voicePhase])
  useEffect(() => {
    onEngagementChange?.(composerEngagement)
  }, [composerEngagement, onEngagementChange])
  const canSend =
    hasSendTarget &&
    connectionStatus !== 'fixture' &&
    (hasDraft || attachments.length > 0 || voiceSendReady || hasExternalPayload) &&
    !sending &&
    textControlAvailable &&
    !submissionUnavailableReason
  // when canSend is false but the user has content to lose, this names why — a
  // press then surfaces it (controlError + error haptic) instead of no-op'ing.
  const blockedSendReason =
    submissionUnavailableReason && (hasDraft || attachments.length > 0 || voiceSendReady || hasExternalPayload)
      ? submissionUnavailableReason
      : mobileComposerBlockedSendReason({
          hasContent: hasDraft || attachments.length > 0 || voiceSendReady || hasExternalPayload,
          hasSendTarget,
          connectionStatus,
          sending,
          textControlAvailable,
          mode,
        })
  // long-pressing send offers the deliveries, plus the recent sessions to send to instead
  const deliveryChoicesAvailable = canSend && mode === 'Send' && !!session && session.exited_at_ms == null
  const needsRecentSendTargets = deliveryChoicesAvailable && (hasDraft || attachments.length > 0 || voiceSendReady)
  const recentSendTargets = needsRecentSendTargets ? recentSendTargetsState : EMPTY_RECENT_SEND_TARGETS
  const sendLaterDelay = useSendLaterMinutes()
  const sendMenu = useMemo(
    () =>
      deliveryChoicesAvailable
        ? {
            ...sendMenuProp,
            items: [
              ...(sendMenuProp?.items ?? []),
              ...(recentSendTargets.length ? [{
                id: SEND_TO_PREFIX,
                title: 'Send To',
                children: recentSendTargets.map((target) => ({
                  id: `${SEND_TO_PREFIX}${target.id}`,
                  title: target.title,
                  payload: 'required' as const,
                })),
              }] : []),
              ...sendDeliveryChoices(sendLaterDelay).map(({ id, title, subtitle }) => ({
                id,
                title,
                subtitle,
                payload: 'required' as const,
              })),
            ],
          }
        : sendMenuProp,
    [deliveryChoicesAvailable, recentSendTargets, sendLaterDelay, sendMenuProp],
  )
  function handleSendMenuSelect(id: string) {
    const item = indexSendMenuItems(sendMenu).get(id)
    if (!item || item.disabled) return
    const payloadAvailable = !!draftRef.current.trim() || attachmentsRef.current.length > 0 || voiceSendReady
    if (item.payload === 'required' || (item.payload === 'optional' && payloadAvailable)) {
      void submitSendMenuItem(id)
      return
    }
    void onSendMenuSelect?.(id, sessionIdRef.current, '')
  }
  const handleWorkflowSelect = useStableCallback((id: string) => {
    const item = workflowMenu?.items.find((candidate) => candidate.id === id)
    if (!item || item.disabled) return
    void onWorkflowSelect?.(id, sessionIdRef.current, draftRef.current)
  })
  const sendMenuPayloadAvailable = canSend
  const sendMenuTriggerAction =
    (sendMenu?.items.length || sendMenu?.newSession?.items.length) &&
    !hasDraft &&
    attachments.length === 0 &&
    !voiceSendReady
      ? 'press'
      : 'longPress'
  const sendButtonActionAvailable =
    canSend || !!onSwipeSend || !!onCreateSession || !!sendMenu?.items.length || !!sendMenu?.newSession?.items.length
  const sendButtonHasContent = hasDraft || attachments.length > 0 || voiceSendReady || hasExternalPayload
  // the filled inverse circle is the "there is something to send" affordance:
  // white circle, near-black glyph, and tokens resolve on the card's forced dark
  // ramp so color12/color1 stay inverse in both app schemes. when external
  // selections (e.g. interactive share choices) are ready to send, turn the
  // send circle system blue so the selection state reads at a glance.
  const sendButtonBg =
    hasExternalPayload && sendButtonActionAvailable
      ? ('systemBlue' as const)
      : sendButtonHasContent && sendButtonActionAvailable
        ? ('color12' as const)
        : ('transparent' as const)
  const sendButtonColor =
    sendButtonBg === 'systemBlue'
      ? ('white' as const)
      : sendButtonActionAvailable
        ? sendButtonHasContent
          ? ('color1' as const)
          : ('color11' as const)
        : ('color9' as const)

  async function pickAttachments(source: AttachSource) {
    if (!canAttach) return
    const targetId = sessionIdRef.current
    const focusToken = inputFocusedRef.current ? scheduledInputFocusTokenRef.current : undefined
    setAttachmentTargets((targets) => [...targets, targetId])
    setControlError('')
    void One.Haptics.selection()
    await pickAndAttach(source, targetId).catch((err: unknown) => {
      if (sessionIdRef.current === resolvedPendingSessionId(targetId)) {
        setControlError(err instanceof Error ? err.message : String(err))
        void One.Haptics.selection()
      }
    })
    setAttachmentTargets((targets) => targets.filter((id) => id !== targetId))
    if (focusToken !== undefined) {
      scheduleWhenIdle(() => {
        if (scheduledInputFocusTokenRef.current === focusToken) {
          focusInputOnce(resolvedPendingSessionId(targetId))
        }
      })
    }
  }

  async function pickSources(source: AttachSource): Promise<{ uri: string; name?: string; type?: string }[]> {
    if (source === 'files') {
      // the document picker hands back temporary copies, so any file type works.
      const picked = await One.DocumentPicker.getDocument({ multiple: true })
      if (picked.canceled) return []
      return picked.assets.slice(0, 10).map((file) => ({ uri: file.uri, name: file.name, type: file.mimeType }))
    }
    const result = await One.ImagePicker.launchLibrary({
      mediaTypes: ['images', 'videos'],
      selectionLimit: 10,
      quality: 0.86,
      videoQuality: 'high',
    })
    if (result.canceled) return []
    return (result.assets ?? []).flatMap((asset) =>
      asset.uri ? [{ uri: asset.uri, name: asset.fileName || undefined, type: asset.mimeType || undefined }] : []
    )
  }

  async function pickAndAttach(source: AttachSource, activeSessionId: string) {
    const sources = await pickSources(source)
    if (!sources.length) return

    const upload = Promise.allSettled(
      sources.map((picked) => stageComposerAttachment({ ...picked, sessionId: activeSessionId }))
    ).then((results) => {
      const uploaded = results.flatMap((result) =>
        result.status === 'fulfilled' ? [result.value] : []
      )
      const failed = results.length - uploaded.length
      const targetId = resolvedPendingSessionId(activeSessionId)
      if (uploaded.length) {
        const current = getComposerDraft(targetId)
        const next = assignAttachmentMarkers([...current.attachments, ...uploaded])
        if (targetId === sessionIdRef.current) updateAttachments(next)
        else stashComposerDraft(targetId, { ...current, attachments: next })
      }
      if (targetId === sessionIdRef.current) {
        const failure = results.find((result) => result.status === 'rejected')
        if (failure) {
          const detail = failure.reason instanceof Error ? failure.reason.message : String(failure.reason)
          setControlError(results.length === 1 ? detail : `${failed} of ${results.length} failed to attach. ${detail}`)
        }
      }
      return failed === 0
    })
    attachmentUploads.current.set(upload, activeSessionId)
    let uploadFailure: { error: unknown } | undefined
    try {
      await upload
    } catch (error) {
      uploadFailure = { error }
    }
    attachmentUploads.current.delete(upload)
    if (uploadFailure) throw uploadFailure.error
  }

  // swipe-LEFT on the send button pulls the button with resistance, then navigates
  // immediately once the threshold is crossed. taps and long-presses stay on Pressable /
  // the native context menu; this wrapper only becomes responder after movement
  // clearly qualifies as a left pull.
  const onSwipeSendRef = useLatestRef(onSwipeSend)
  const canSendRef = useLatestRef(canSend)
  const blockedSendReasonRef = useLatestRef(blockedSendReason)
  const submitRef = useLatestRef(submit)
  const readOnSwipeSend = useStableCallback(() => onSwipeSendRef.current)
  const readCanSend = useStableCallback(() => canSendRef.current)

  const sendSwipeGrabHaptic = useCallback(() => {
    void One.Haptics.selection()
  }, [])

  const submitSendPress = useCallback(() => {
    if (!canSendRef.current) {
        // the send button can look live (send menu present) while the target or
      // control is actually gone — tell the user their text did not send.
      const reason = blockedSendReasonRef.current
      if (reason) {
        setControlError(reason)
        void One.Haptics.selection()
      }
      return
    }
    void One.Haptics.selection()
    void submitRef.current()
  }, [blockedSendReasonRef, canSendRef, setControlError, submitRef])

  const handleSendPress = useCallback(() => {
    submitSendPress()
  }, [submitSendPress])

  const handleSendSwipeEnd = useStableCallback((dx: number, dy: number) => {
    const action = mobileComposerSendSwipeReleaseAction({
      dx,
      dy,
      canSubmit: canSendRef.current,
    })
    if (action === 'navigate') {
      const swipe = onSwipeSendRef.current
      if (swipe) {
        swipe()
        return
      }
      if (canSendRef.current) {
        void One.Haptics.selection()
        void submitRef.current()
      }
      return
    }
    if (action === 'submit') {
      void One.Haptics.selection()
      void submitRef.current()
    }
  })

  // the send control's swipe claims the touch only once the drag reads as a
  // swipe, so a tap or long press still reaches the button and its menu.
  const sendSwipeGesture = useMemo(
    () =>
      createSendSwipeGesture({
        sendSwipeTranslationX,
        sendSwipeX,
        sendSwipeOffset,
        sendSwipeGrabHaptic,
        handleSendSwipeEnd,
        readOnSwipeSend,
        readCanSend,
      }),
    [handleSendSwipeEnd, readCanSend, readOnSwipeSend, sendSwipeGrabHaptic, sendSwipeOffset, sendSwipeTranslationX, sendSwipeX]
  )

  const confirmCancelVoice = useStableCallback(() => {
    void stopVoiceForConfirmation().then((stopped) => {
      if (!stopped) return
      const hasVoiceText =
        !!stopped.dictatedDraft.trim() && stopped.dictatedDraft !== stopped.baseDraft
      if (!hasVoiceText) return
      Alert.alert(
        'Clear voice text?',
        'Recording stopped. Remove the text inserted by this recording?',
        [
          { text: 'Keep Text', style: 'cancel' },
          {
            text: 'Clear Voice Text',
            style: 'destructive',
            onPress: () => {
              if (sessionIdRef.current !== stopped.sessionId) return
              updateDraft(
                removeVoiceTranscript(
                  draftRef.current,
                  stopped.baseDraft,
                  stopped.dictatedDraft
                ),
                stopped.baseDictatedViaVoice
              )
            },
          },
        ]
      )
    })
  })

  const heldMailNotice =
    heldMailNoticeCount > 0 && heldNotice
      ? {
          count: heldMailNoticeCount,
          onSend: () => {
            setHeldNotice(null)
            void submit()
          },
          onClear: () => {
            removeAttachments(heldNotice.attachments)
            setHeldNotice(null)
          },
        }
      : undefined

  // the chrome holds this across renders; it reads this render's menu and draft
  const stableSendMenuSelect = useStableCallback(handleSendMenuSelect)
  // the input-row touch repair records intent onTouchStart because Pressability's
  // onPressIn is swallowed while the input is focused-hidden, then onTouchEnd runs
  // the current-input repair after the native tap finishes.
  return (
    <>
    <MobileComposerChrome
      composerMotion={composerMotion}
      sendSwipeMotion={sendSwipeMotion}
      composerDragGesture={composerDragGesture}
      onComposerHeight={handleComposerHeight}
      onRestingLayout={onRestingLayout}
      onChromeOverhangChange={handleChromeOverhangChange}
      attachments={attachments}
      heldMailNotice={heldMailNotice}
      removeAttachments={removeAttachments}
      openAttachment={openAttachment}
      canPreviewAttachment={(attachment) => !!attachment.shareId || sessionShares.some((share) => share.id === attachment.shareId || share.path === attachment.path)}
      floatingTargetContent={floatingTargetContent}
      floatingCenterContent={floatingCenterContent}
      sendLeadingContent={sendLeadingContent}
      collapsed={collapsed}
      canAttach={canAttach}
      onAttach={pickAttachments}
      draftLabel={draftLabel}
      onExitDraft={exitDraft}
      onClearDraft={clearDraftText}
      onUndoClearDraft={canUndoClear ? undoClearDraft : undefined}
      onReopenDraft={libraryDraftId ? () => openDraft(libraryDraftId) : undefined}
      onStartDraft={startDraft}
      onOpenDraft={openDraft}
      onShowAllDrafts={openDraftsSheet}
      onOpenRecentMessage={openRecentMessage}
      voiceRecording={voiceRecording}
      voiceBusy={voiceBusy}
      voiceButtonDisabled={voiceButtonDisabled}
      handleVoiceAccessibilityPress={handleVoiceAccessibilityPress}
      handleVoicePressIn={handleVoicePressIn}
      handleVoicePressOut={handleVoicePressOut}
      voiceVisuallyActive={voiceVisuallyActive}
      inputIsSingleLine={inputIsSingleLine}
      conformanceInputState={conformanceScenario?.drive?.scenarioState === 'overview-o15-transcript-review'
        ? 'voice-transcript-review'
        : conformanceScenario?.drive?.scenarioState === 'session-c08-multiline-cap'
          ? 'multiline-cap'
          : undefined}
      inputRef={inputRef}
      sessionId={sessionId}
      hasDraft={hasDraft}
      updateDraft={updateInputDraft}
      mentionQuery={focused && inputFocused && hasSendTarget ? mentionQuery : null}
      onCompleteMention={completeMention}
      commandDraft={focused && inputFocused && hasSendTarget ? commandDraft : null}
      agentCommands={session?.agent_commands}
      onCompleteCommand={completeCommand}
      onInputSelectionChange={handleInputSelectionChange}
      handleInputLayout={handleInputLayout}
      onInputFocus={handleInputFocus}
      onInputBlur={handleInputBlur}
      onInputTouchStart={handleInputTouchStart}
      onInputTouchEnd={handleInputTouchEnd}
      onInputTouchCancel={handleInputTouchCancel}
      hasSendTarget={hasSendTarget}
      textInputBehavior={textInputBehavior}
      placeholder={composerPlaceholder}
      maxInputLines={maxInputLines}
      sendSwipeGesture={sendSwipeGesture}
      sendMenu={sendMenu}
      sendMenuPayloadAvailable={sendMenuPayloadAvailable}
      sendMenuTriggerAction={sendMenuTriggerAction}
      onSendMenuSelect={stableSendMenuSelect}
      workflowMenu={workflowMenu}
      onWorkflowSelect={handleWorkflowSelect}
      sendButtonActionAvailable={sendButtonActionAvailable}
      sendButtonBg={sendButtonBg}
      sendButtonColor={sendButtonColor}
      showSendWhenCollapsed={hasExternalPayload && sendButtonActionAvailable}
      onCreateSession={onCreateSession}
      mode={mode}
      handleSendPress={handleSendPress}
      voicePhase={voicePhase}
      onCancelVoice={confirmCancelVoice}
      hideVoiceCancel={hideVoiceCancel}
      appearance={appearance}
      reactions={reactions}
      modelSession={modelControl ? session : undefined}
      restActions={restActions}
      sideInset={sideInset}
    />
    {needsRecentSendTargets ? (
      <RecentSendTargetsBridge
        sessionId={sessionId}
        recentChats={recentChats}
        rowsRef={recentSendTargetRowsRef}
        onTargets={handleRecentSendTargets}
      />
    ) : null}
    <DraftsSheet
      open={draftsSheetOpen}
      onOpenChange={setDraftsSheetOpen}
      onOpen={openDraft}
      onDelete={deleteDraft}
    />
    </>
  )
})
