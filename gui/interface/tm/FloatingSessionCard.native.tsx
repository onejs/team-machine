import { One, useSafeAreaInsets, useWindowSize, useSystemScheme } from 'one'
import { Values, useValue } from 'one/values'
import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import '~/theme/one-ui.css'
import './floating-pip.css'
import { onMobileKeyboardEvent } from '~/interface/tm/mobile/keyboardControl'
import { themes } from '~/theme/themes'
import {
  useSessionActivity,
  useSessionConversationLoaded,
  useTeamMachineCommands,
  useTeamMachineConnectionValue,
} from '~/features/tm/store'
import { isLive, isWorker, SESSION_STOPPING, sessionStatus } from '~/features/tm/sessionView'
import { getKnownSessionRows } from '~/features/tm/knownSessions'
import { useSession } from '~/features/session/useSession'
import type { SessionRow } from '~/features/tm/zeroSchema'
import type { ActivityItem } from '~/features/tm/types'
import { sessionDisplaySlug } from './workspaceModel'
import {
  ARCHIVE_SLIDE_X,
  DOCK_SPRING,
  computeTuckedSlotTarget,
  stackOffsetForStep,
  MINI_H,
  MINI_MARGIN,
  MINI_W,
  rowStepForIndex,
  type FloatingSessionCardProps,
} from './floatingPipStack'
import {
  bottomDockLift,
  cornerOrigin,
  FLOATING_FOCUS_TERMINAL_BOTTOM_CLEARANCE,
  HIDDEN_LEFT,
  HIDDEN_NONE,
  HIDDEN_RIGHT,
  terminalFocusedFrame,
  type Corner,
} from './floatingCardGeometry'
import { dockLiftValue, dockPositionedValue, useFloatingDock } from './useFloatingDock'
import { useFloatingPipRow } from './useFloatingPipRow'
import { PipPoofBlur } from './PipNativeEffects'
import { pipPoof } from './pipMotion'
import { SessionFeed } from './mobile/SessionFeed'
import { TerminalScreen } from './mobile/TerminalScreen'
import { getTerminalTheme } from './mobile/terminalTheme'
import { stopSessionWithFeedback } from './sessionMenuActions'
import {
  FLOATING_CHAT_HEADER_INSET,
  FLOATING_PANE_MINIMIZED_HEIGHT,
  FloatingSessionPane,
  type FloatingTerminalFrame,
} from './mobile/session/FloatingSessionPane.native'
import { FloatingVoiceComposer } from './FloatingVoiceComposer'
import { usePipVoice } from './usePipVoice.native'
import { ease } from './ease'

// docked card corner radius — matches the site deck's MINI_RADIUS so every card in
// the unified deck reads the same.
const MINI_RADIUS = 22
// the focused terminal reserves a gap above the software keyboard.
const FLOATING_FULLSCREEN_KEYBOARD_GAP = 8
// Ghostty's accessory row is the "keyboard" when the full software keyboard is
// hidden (sim/device configs). Focus ALWAYS reserves this inset so the expanded
// terminal is one short logical size (per the single-expanded-size UX contract),
// never a taller no-accessory state that would force a second PTY resize.
const FLOATING_TERMINAL_ACCESSORY_INSET = 42
// what counts as a real software keyboard for the docked card's auto-tuck, as
// opposed to an accessory-only frame (see FLOATING_TERMINAL_ACCESSORY_INSET).
const REAL_KEYBOARD_MIN_HEIGHT = 120
const EMPTY_ACTIVITY: ActivityItem[] = []

// The session terminal/chat float, rendered INSIDE the shared FloatingPipProvider
// overlay so it stacks/fans/moves with the site-file-share deck as ONE deck. Docked
// geometry comes from the shared deck position (a drag moves the whole deck) + this
// card's fan rank; the focused fullscreen terminal keeps its own keyboard-aware morph.
// Live session data is read via hooks so OverviewScreen re-renders never re-register it.
export const FloatingSessionCard = memo(function FloatingSessionCard({
  sessionId,
  surface,
  focused,
  onClose,
  openCloseReason,
  onCollapse,
  onFocus,
  pos,
  screen: deckScreen,
  dockInsets,
  stackIndex,
  stackCount,
  stackActive,
  onStackActivate,
  stackKey,
  arrival,
  arrivalExpanded,
  onArchive,
  onPage,
  onInteract,
  restingZ,
}: FloatingSessionCardProps) {
  const screen = useWindowSize()
  const insets = useSafeAreaInsets()
  const scheme = useSystemScheme()
  const term = useMemo(() => getTerminalTheme(scheme), [scheme])

  const { session } = useSession(sessionId)
  const connection = useTeamMachineConnectionValue()
  const connected = connection.status === 'live'
  const commands = useTeamMachineCommands()
  const canInput = connected && !!session && isLive(session) && isWorker(session)
  const terminalActive = surface === 'terminal'

  const onAnswer = useCallback(
    (option: { label: string; index: number }) => {
      void One.Haptics.selection()
      commands.answerSession(sessionId, option)
    },
    [commands, sessionId]
  )

  const onSendVoice = useCallback(
    (text: string) => {
      const trimmed = text.trim()
      if (!trimmed) return
      if (surface === 'terminal') {
        return commands.sendDetachedTerminalInput(sessionId, trimmed, true)
      } else {
        return commands.sendMessageToSession(sessionId, trimmed)
      }
    },
    [commands, sessionId, surface]
  )

  // the mic lives in the expanded band only, so dictation ends with the focus.
  const voice = usePipVoice({ sessionId, onSend: onSendVoice, enabled: focused })
  const voiceTitle = session ? sessionDisplaySlug(session) : undefined

  const {
    cornerX,
    cornerY,
    dragX,
    dragY,
    hiddenSide,
    dockedCorner,
    composerLift,
    frontIndex,
    frontMorph,
    pageX,
    archiveProgress,
    closeProgress,
    archiveKey,
    isHydrated,
  } = pos
  const [tucked, setTucked] = useState(hiddenSide.get() !== HIDDEN_NONE)
  useEffect(
    () => hiddenSide.subscribe(() => setTucked(hiddenSide.get() !== HIDDEN_NONE)),
    [hiddenSide]
  )
  // the session deck holds one card, so there is nothing to page onto and the
  // row gesture is inert: closing is the X button's job. The hook is still the
  // shared one so the session card cannot drift from the other kinds. Keep
  // `enabled: stackActive` (touch hit-testing is gated by FloatingSessionPane's
  // focusedBandGestureTarget `pointerEvents`) so focus transitions never rebuild
  // the native pan recognizer.
  const { rowPan, archive: closeSurface } = useFloatingPipRow({
    enabled: stackActive,
    stackKey,
    pos,
    screen: deckScreen,
    cardWidth: deckScreen.w,
    stackCount,
    onPage: stackCount > 1 ? onPage : undefined,
    onArchive: onClose,
  })
  // archive is for good: stop the session, and drop the card as the stop goes
  // out. the same helper the session menu's stop uses, so feedback and error
  // handling are one path.
  const archiveSession = useCallback(() => {
    void stopSessionWithFeedback(
      commands,
      sessionId,
      getKnownSessionRows<SessionRow>(),
      openCloseReason,
      closeSurface,
    )
  }, [closeSurface, commands, openCloseReason, sessionId])
  // 0 = docked corner PiP, 1 = fullscreen focused terminal. Animated from the
  // `focused` prop so the morph runs on the compositor with no re-render.
  const floatingFocused = useValue(focused ? 1 : 0)
  // The session deck holds one card, so this card is always the presented one and
  // its focus morph IS the deck's morph (inverted: the deck reads 1 = docked, and
  // here 1 = fullscreen). Published so the shape matches FloatingPipCard's.
  const focusTo = useCallback(
    (to: number) => {
      if (stackActive) void frontMorph.setSource(ease(1 - to, 210))
      void floatingFocused.setSource(ease(to, 210))
    },
    [floatingFocused, frontMorph, stackActive]
  )
  useEffect(() => {
    if (stackActive) frontMorph.set(1 - floatingFocused.get())
  }, [floatingFocused, frontMorph, stackActive])
  const focusTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  useEffect(() => {
    focusTo(focused ? 1 : 0)
  }, [focused, focusTo])
  useEffect(
    () => () => {
      if (focusTimerRef.current !== null) clearTimeout(focusTimerRef.current)
    },
    []
  )

  // expand implies TERMINAL focus (opens the accessory), NOT the composer keyboard —
  // one keyboard-avoidance path. Bumping focusToken makes Ghostty first responder.
  // Deferred until the 210ms expand morph completes so UIKit responder + accessory
  // window creation never competes with the UI-thread expand animation.
  const [terminalFocusToken, setTerminalFocusToken] = useState(0)
  useEffect(() => {
    if (!focused || surface !== 'terminal') return
    const timer = setTimeout(() => {
      setTerminalFocusToken((token) => token + 1)
    }, 60)
    return () => clearTimeout(timer)
  }, [focused, surface])

  // the safe area, or a native sheet's top when one draws over the deck.
  const bottomInset = dockInsets.safeBottom ?? insets.bottom
  // keyboard frame follower for the focused terminal: keyboard-controller can report
  // zero for accessory-only states, so the fullscreen inset falls back to a reserved
  // accessory inset (see focusedBottomInset). ONE settled inset value drives BOTH the
  // pane (keyboardHeightShared, a One value) and the explicit terminal frame (keyboardInset,
  // React state), set together so they never diverge.
  const keyboardHeightShared = useValue(0)
  const [keyboardInset, setKeyboardInset] = useState(0)
  useEffect(() => {
    if (!focused) {
      keyboardHeightShared.set(0)
      setKeyboardInset((prev) => (prev === 0 ? prev : 0))
      return
    }
    const accessoryFloor = bottomInset + FLOATING_TERMINAL_ACCESSORY_INSET
    const applyKeyboardFrame = (event: { endCoordinates?: { screenY?: number } }) => {
      const keyboardTop = event.endCoordinates?.screenY
      const rawInset = typeof keyboardTop === 'number' ? Math.max(0, Math.round(screen.height - keyboardTop)) : 0
      // An accessory-only frame is already covered by accessoryFloor, so clamp it
      // to 0 to avoid a redundant React state update and terminalFrame recalculation
      // when Ghostty's 42pt accessory bar appears.
      const nextInset = rawInset + FLOATING_FULLSCREEN_KEYBOARD_GAP > accessoryFloor ? rawInset : 0
      keyboardHeightShared.set(nextInset)
      setKeyboardInset((prev) => (prev === nextInset ? prev : nextInset))
    }
    const clearKeyboardFrame = () => {
      keyboardHeightShared.set(0)
      setKeyboardInset((prev) => (prev === 0 ? prev : 0))
    }
    const willChange = onMobileKeyboardEvent('keyboardWillChangeFrame', applyKeyboardFrame)
    const didChange = onMobileKeyboardEvent('keyboardDidChangeFrame', applyKeyboardFrame)
    const willHide = onMobileKeyboardEvent('keyboardWillHide', clearKeyboardFrame)
    const didHide = onMobileKeyboardEvent('keyboardDidHide', clearKeyboardFrame)
    return () => {
      willChange()
      didChange()
      willHide()
      didHide()
    }
  }, [bottomInset, focused, keyboardHeightShared, screen.height])
  const fullExpandedWidth = screen.width
  const fullExpandedHeight = Math.max(FLOATING_PANE_MINIMIZED_HEIGHT, screen.height - insets.top - bottomInset)

  // one logical terminal frame for both states: the corner PiP renders it scaled +
  // bottom-anchored, expand animates that scale to 1. The accessory inset is BAKED
  // into the shared height, so expanding the docked PiP (which always opens the
  // accessory) is a pure visual morph — Ghostty reports the same cols/rows in
  // both states and the PTY never resizes. Only a real software keyboard (taller
  // than the accessory floor) shrinks focusedHeight, ONE re-grid per transition.
  const terminalFrame = useMemo<FloatingTerminalFrame>(() => {
    const width = Math.max(1, fullExpandedWidth)
    const { restingHeight, focusedHeight } = terminalFocusedFrame({
      screenHeight: screen.height,
      insetTop: insets.top,
      insetBottom: bottomInset,
      accessoryInset: FLOATING_TERMINAL_ACCESSORY_INSET,
      keyboardGap: FLOATING_FULLSCREEN_KEYBOARD_GAP,
      keyboardInset,
      bottomClearance: FLOATING_FOCUS_TERMINAL_BOTTOM_CLEARANCE,
      minHeight: FLOATING_PANE_MINIMIZED_HEIGHT,
    })
    // fit the WIDTH: the docked terminal fills its card edge to edge and the
    // taller-than-the-card remainder is clipped, bottom-anchored, so the preview
    // shows the tail rows. fitting both dimensions letterboxed it instead, leaving
    // dead space down the right side of every terminal PiP.
    const scale = Math.min(1, MINI_W / width)
    return {
      width,
      height: restingHeight,
      focusedHeight,
      scale,
      bottomClearance: FLOATING_FOCUS_TERMINAL_BOTTOM_CLEARANCE,
    }
  }, [bottomInset, fullExpandedWidth, insets.top, keyboardInset, screen.height])

  // the tuck collapses the fan flat, animated so the flatten rides out with the
  // slide rather than snapping the instant the gesture commits.
  const fanCollapse = useValue(hiddenSide.get() === HIDDEN_NONE ? 0 : 1)
  useEffect(() => {
    let target = fanCollapse.get()
    return hiddenSide.subscribe(() => {
      const next = hiddenSide.get() === HIDDEN_NONE ? 0 : 1
      if (next === target) return
      target = next
      void fanCollapse.setSource(Values.spring(next, DOCK_SPRING))
    })
  }, [fanCollapse, hiddenSide])

  const paneMotion = useMemo(() => {
    // How far this card sits from the presented one. The session deck is a single
    // card, so this is always 0 in practice; it rides the shared stack offset so the
    // one card cannot drift from the share deck's geometry (matches FloatingPipCard).
    const { add, atLeast, clamp, derive, greaterThan, max, multiply, subtract } = Values
    const focus = floatingFocused
    const docked = subtract(1, focus)
    const step = derive(() => rowStepForIndex(stackIndex, frontIndex.get(), stackCount))
    // docked origin: the SHARED deck position + this card's fan offset. a
    // bottom-docked deck also rides above the keyboard (visual lift only).
    const stack = derive(() => stackOffsetForStep(step.get(), 0, dockedCorner.get()))
    const spread = subtract(1, clamp(fanCollapse, 0, 1))
    const dockedX = add(cornerX, multiply(derive(() => stack.get().x), spread))
    const dockedY = add(cornerY, multiply(derive(() => stack.get().y), spread))

    // fullscreen focused rect: top anchored to the safe area, bottom shrunk above the
    // keyboard/accessory. ALWAYS reserve the accessory inset so expanded is one short
    // logical size (the single-expanded-size contract) — no taller intermediate.
    const fullY = screen.height - bottomInset - fullExpandedHeight
    // the SAME settled inset the terminalFrame memo uses (keyboardInset === this value),
    // so the pane and the explicit terminal frame resolve to the same size. it sits on
    // the same accessory floor, so an accessory-only keyboard frame smaller than the
    // floor never grows the pane past the explicit terminal frame.
    const focusedBottomInset = max(
      bottomInset + FLOATING_TERMINAL_ACCESSORY_INSET,
      multiply(greaterThan(keyboardHeightShared, 0), add(keyboardHeightShared, FLOATING_FULLSCREEN_KEYBOARD_GAP))
    )
    const focusedHeight = max(FLOATING_PANE_MINIMIZED_HEIGHT, subtract(screen.height - fullY, focusedBottomInset))
    const positioned = dockPositionedValue({ isHydrated, cornerX, cornerY })
    const hidden = multiply(subtract(1, atLeast(focus, 0.5)), subtract(1, positioned))
    // the stack helper describes cards behind the presented one. keep the
    // presented terminal visible, just as the shared content deck does; the
    // fade applies only to the docked end so a focusing card is never dimmed by
    // its old rank.
    const rankOpacity = derive(() => (step.get() === 0 ? 1 : stack.get().opacity))
    const lift = dockLiftValue(dockedCorner, composerLift)
    const matches = derive(() => Number(archiveKey.get() === stackKey))
    const closing = multiply(matches, closeProgress)
    const progress = subtract(multiply(matches, archiveProgress), closing)
    const poof = pipPoof(closing)
    return {
      blur: poof.blur,
      card: {
        width: add(MINI_W, multiply(focus, fullExpandedWidth - MINI_W)),
        height: add(MINI_H, multiply(subtract(focusedHeight, MINI_H), focus)),
        x: add(multiply(add(dockedX, dragX), docked), multiply(progress, ARCHIVE_SLIDE_X)),
        y: add(add(dockedY, multiply(subtract(fullY, dockedY), focus)), multiply(subtract(dragY, lift), docked)),
        opacity: multiply(
          multiply(subtract(1, hidden), add(rankOpacity, multiply(subtract(1, rankOpacity), focus))),
          multiply(subtract(1, progress), poof.opacity)
        ),
        scale: add(1, poof.expansion),
      },
    }
  }, [
    archiveKey,
    archiveProgress,
    closeProgress,
    bottomInset,
    composerLift,
    cornerX,
    cornerY,
    dockedCorner,
    dragX,
    dragY,
    fanCollapse,
    floatingFocused,
    frontIndex,
    fullExpandedHeight,
    fullExpandedWidth,
    isHydrated,
    keyboardHeightShared,
    screen.height,
    stackCount,
    stackIndex,
    stackKey,
  ])

  // The deck cannot hand this card a presentation it already has — it is the only
  // card and it is always presented — so an arrival only ever means the deck
  // re-affirmed it. Expanding is `focused`, which the owning route drives.
  useEffect(() => {
    if (!arrival) return
    hiddenSide.set(HIDDEN_NONE)
  }, [arrival, hiddenSide])

  // dock gesture drives the SHARED deck position, so dragging this card moves the
  // whole deck; a front tap on the terminal expands (focuses). Two independent
  // pairs feed FloatingSessionPane's body + header gesture zones (the header zone
  // leaves the archive button tappable). Touch hit-testing is gated by
  // FloatingSessionPane's `pointerEvents={compact ? 'auto' : 'none'}`.
  const docked = !focused
  // the morph runs first and the route follows once it lands, so the focus change
  // never competes with the animation.
  const handleFocus = useCallback(() => {
    if (focusTimerRef.current !== null) clearTimeout(focusTimerRef.current)
    focusTo(1)
    focusTimerRef.current = setTimeout(() => {
      focusTimerRef.current = null
      onFocus()
    }, 215)
  }, [focusTo, onFocus])
  const handleCollapse = useCallback(() => {
    if (focusTimerRef.current !== null) clearTimeout(focusTimerRef.current)
    focusTo(0)
    focusTimerRef.current = setTimeout(() => {
      focusTimerRef.current = null
      onCollapse()
    }, 215)
  }, [focusTo, onCollapse])
  const onFrontTap = surface === 'terminal' ? handleFocus : undefined
  const bodyDock = useFloatingDock({
    pos,
    screen: deckScreen,
    dockInsets,
    panEnabled: stackActive,
    tapEnabled: true,
    stackActive,
    onActivate: onStackActivate,
    onInteract,
    onFrontTap,
  })
  const headerDock = useFloatingDock({
    pos,
    screen: deckScreen,
    dockInsets,
    panEnabled: stackActive,
    tapEnabled: true,
    stackActive,
    onActivate: onStackActivate,
    onInteract,
    onFrontTap,
  })

  // the docked terminal deck sits strictly UNDER the share deck (whose cards start
  // at 10001), so sliding the shares off the edge uncovers it. Focused is fullscreen
  // and goes over everything.
  // Experiment (owner-requested): while the software keyboard is up, the DOCKED
  // terminal card tucks itself off the near edge and comes back when the keyboard
  // closes. The keyboard is where you are looking, and the card sits right over it.
  //
  // It only ever undoes ITS OWN tuck. If you tucked the deck by hand, or revealed
  // it while the keyboard was up, closing the keyboard leaves it exactly where you
  // put it. The focused fullscreen terminal is exempt: there the keyboard belongs
  // to the terminal, so there is nothing to get out of the way of.
  const autoTuckedRef = useRef(false)
  const cornerBeforeAutoTuckRef = useRef<Corner | null>(null)
  useEffect(() => {
    if (focused) return
    const tuck = (event?: { endCoordinates?: { height?: number } }) => {
      // Ghostty's accessory row is a "keyboard" as far as these events go, and it
      // is only ~42pt tall. Tucking for it would hide the card every time you left
      // the fullscreen terminal, with nothing on screen to explain why — measured
      // exactly that on the simulator. Only a real software keyboard qualifies.
      const height = event?.endCoordinates?.height
      if (typeof height === 'number' && height < REAL_KEYBOARD_MIN_HEIGHT) return
      if (hiddenSide.get() !== HIDDEN_NONE) return
      const corner = dockedCorner.get()
      const side = corner === 'tl' || corner === 'bl' ? HIDDEN_LEFT : HIDDEN_RIGHT
      const slot = computeTuckedSlotTarget(pos, side, deckScreen, dockInsets)
      cornerBeforeAutoTuckRef.current = corner
      autoTuckedRef.current = true
      Values.batch(() => {
        hiddenSide.set(side)
        pos.returnHiddenSide.set(HIDDEN_NONE)
        dockedCorner.set(slot.corner)
        pos.tuckedTargetStoredY.set(slot.storedY)
        dragX.set(0)
        dragY.set(0)
        void cornerX.setSource(Values.spring(slot.x, DOCK_SPRING))
        void cornerY.setSource(Values.spring(slot.storedY, DOCK_SPRING))
      })
    }
    const restore = () => {
      if (!autoTuckedRef.current) return
      autoTuckedRef.current = false
      const savedCorner = cornerBeforeAutoTuckRef.current
      cornerBeforeAutoTuckRef.current = null
      // revealed by hand while the keyboard was up: leave it alone.
      if (hiddenSide.get() === HIDDEN_NONE) return
      const corner = savedCorner ?? dockedCorner.get()
      const lifts = pos.composerLift.get()
      const target = cornerOrigin(
        corner, deckScreen, dockInsets, MINI_W, MINI_H, MINI_MARGIN, bottomDockLift(corner, lifts.left, lifts.right)
      )
      Values.batch(() => {
        hiddenSide.set(HIDDEN_NONE)
        pos.returnHiddenSide.set(HIDDEN_NONE)
        dockedCorner.set(corner)
        dragX.set(0)
        dragY.set(0)
        void cornerX.setSource(Values.spring(target.x, DOCK_SPRING))
        void cornerY.setSource(Values.spring(target.y, DOCK_SPRING))
      })
    }
    const show = onMobileKeyboardEvent('keyboardWillShow', tuck)
    const hide = onMobileKeyboardEvent('keyboardWillHide', restore)
    return () => {
      show()
      hide()
    }
  }, [focused, deckScreen, dockInsets, hiddenSide, dockedCorner, cornerX, cornerY, dragX, dragY, pos])

  // restingZ carries the whole z contest with the share deck (last presented
  // wins, and an expanded share always wins). Focus must not override it, or a
  // share opened while the terminal is maximized renders underneath it.
  const hostZ = restingZ

  // mount the live chat feed only while focused or collapsing so a docked chat
  // PiP does not keep an active SessionFeed mounted at rest.
  const [keepChatFeed, setKeepChatFeed] = useState(focused)
  if (focused && !keepChatFeed) setKeepChatFeed(true)
  useEffect(() => {
    if (focused || !keepChatFeed) return
    const timer = setTimeout(() => setKeepChatFeed(false), 320)
    return () => clearTimeout(timer)
  }, [focused, keepChatFeed])
  const chatFeedMounted = focused || keepChatFeed

  return (
    <div
      data-testid={surface === 'terminal' ? 'terminal-pip-card' : undefined}
      aria-label={surface === 'terminal'
        ? tucked ? 'Terminal picture in picture tucked' : 'Terminal picture in picture'
        : undefined}
      className="tm-session-host"
      style={{ zIndex: hostZ }}
      motion={paneMotion.card}
    >
      <FloatingSessionPane
        surface={surface}
        focused={focused}
        floatingFocused={floatingFocused}
        compact={docked}
        term={term}
        onCollapse={handleCollapse}
        onClose={closeSurface}
        onArchive={archiveSession}
        bodyGesture={bodyDock}
        headerGesture={headerDock}
        rowGesture={rowPan}
        terminalFrame={terminalFrame}
        onStartVoice={voice.start}
      >
        {surface === 'terminal' ? (
          <TerminalScreen
            sessionId={sessionId}
            machineId={session?.machine_id}
            baseUrl={connection.url}
            token={connection.token}
            connected={connected}
            active={terminalActive}
            canInput={canInput}
            compact={docked}
            focusToken={terminalFocusToken}
            // OFF: the pane's JS shrink (focusedBottomInset above) is the ONE
            // keyboard-avoidance path. native avoidKeyboard computed its inset
            // against the pre-shrink pane frame and kept it after the pane moved
            // above the keyboard — the stale inset drove terminalView height to 0
            // (rows=0, black focused terminal). double avoidance is worse than none.
            nativeKeyboardAvoidance={false}
          />
        ) : chatFeedMounted ? (
          <ChatPipFeed
            sessionId={sessionId}
            awaiting={!!session?.awaiting_answer}
            sessionLive={!session || (isLive(session) && session.state !== SESSION_STOPPING)}
            sessionWorking={!!session && sessionStatus(session) === 'working'}
            focused={focused}
            onAnswer={onAnswer}
          />
        ) : (
          <DockedChatPipPreview
            title={session ? sessionDisplaySlug(session) : 'Chat'}
            summary={(session?.latest_summary_headline ?? session?.latest_summary_body) ?? undefined}
          />
        )}
      </FloatingSessionPane>
      {stackActive ? (
        <div className="tm-pip-poof" style={{ bottom: 0, borderRadius: 24 }} motion={paneMotion.blur}>
          <PipPoofBlur style={{ position: 'absolute', inset: 0, pointerEvents: 'none' }} />
        </div>
      ) : null}
      {/* the dictation strip sits over the band strip at the bottom of the
          fullscreen pane, outside the terminal/chat content, and the pane
          already ends above the home indicator so it needs no inset. */}
      {voice.active && focused ? (
        <div className="tm-session-voice">
          <div className="tm-pip-pass" style={{ pointerEvents: 'auto' }}>
            <FloatingVoiceComposer voice={voice} session={session} title={voiceTitle} />
          </div>
        </div>
      ) : null}
    </div>
  )
})

function ChatPipFeed({
  sessionId,
  awaiting,
  sessionLive,
  sessionWorking,
  focused,
  onAnswer,
}: {
  sessionId: string
  awaiting: boolean
  sessionLive: boolean
  sessionWorking: boolean
  focused: boolean
  onAnswer: (option: { label: string; index: number }) => void
}) {
  const activity = useSessionActivity(sessionId) ?? EMPTY_ACTIVITY
  const loaded = useSessionConversationLoaded(sessionId)
  const ground = themes[useSystemScheme()].pipBg
  return (
    <SessionFeed
      active={focused}
      groundColor={ground}
      activity={activity}
      awaiting={awaiting}
      sessionLive={sessionLive}
      sessionWorking={sessionWorking}
      sessionId={sessionId}
      onAnswer={onAnswer}
      topInset={focused ? 0 : FLOATING_CHAT_HEADER_INSET}
      composerHeight={0}
      loaded={loaded}
      preview
    />
  )
}

const DockedChatPipPreview = memo(function DockedChatPipPreview({
  title,
  summary,
}: {
  title: string
  summary?: string
}) {
  const { color12, color10 } = themes[useSystemScheme()]
  return (
    <div
      style={{
        flex: 1,
        display: 'flex',
        flexDirection: 'column',
        paddingTop: FLOATING_CHAT_HEADER_INSET + 6,
        paddingLeft: 10,
        paddingRight: 10,
        gap: 4,
        overflow: 'hidden',
      }}
    >
      <div style={{ color: color12, fontSize: 13, fontWeight: '600', overflow: 'hidden' }}>
        {title}
      </div>
      {summary ? (
        <div style={{ color: color10, fontSize: 11, overflow: 'hidden' }}>
          {summary}
        </div>
      ) : null}
    </div>
  )
})
