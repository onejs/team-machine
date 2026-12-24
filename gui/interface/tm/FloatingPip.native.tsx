import { One, useKeyboardValues } from 'one'
import { useLatestRef, useStableCallback } from './useStableCallback'
import { createContext, memo, startTransition, useCallback, useContext, useEffect, useId, useInsertionEffect, useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode, type RefObject } from 'react'
import { dismissKeyboard, onMobileKeyboardEvent } from '~/interface/tm/mobile/keyboardControl'
import './floating-pip.css'
import { style, useSafeAreaInsets, useWindowSize } from 'one'
import { Values, useValue } from 'one/values'
import { column, fill, textSize } from '~/interface/layout'
import { Portal } from '~/interface/platform/overlayPortals'
import type { Site, ChangedFile, ShareItem } from '~/features/tm/types'
import type { ShareStageRequest } from './shareStage'
import { recordDiagnosticEvent } from '~/features/tm/diagnostics'
import { useSites } from '~/features/site/useSite'
import { SliceStore } from '~/features/tm/sliceStore'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import { useCoverDisplay, useFoldable } from './mobile/coverDisplay'
import { useFeedPanel } from './mobile/next/feedPanelState'
import { registerPipDismiss } from './mobile/pipDismiss'
import { FloatingFileCard } from './FloatingFileCard'
import { FloatingFeedCard } from './FloatingFeedCard.native'
import { FloatingPipCard } from './FloatingPipCard.native'
import { clearFeedEntry, saveFeedEntry, useFeedEntry, useFeedState } from '~/features/tm/feed/useFeed'
import { markInboxRead } from '~/features/tm/inbox/inboxActions'
import type { FeedEntry } from '~/features/tm/feed/model'
import { setFeedPinned, useFeedPins } from '~/features/tm/feed/pins'
import { getFeedCleared, setFeedCleared, unmarkFeedCleared } from '~/features/tm/feed/cleared'
import { FloatingSessionCard } from './FloatingSessionCard'
import { FloatingShareFileCard } from './FloatingShareFileCard'
import { FloatingShareFolderCard } from './FloatingShareFolderCard'
import { FloatingWebCard } from './FloatingWebCard'
import { FloatingScreenCard } from './FloatingScreenCard'
import { FloatingTaskCard } from './FloatingTaskCard.native'
import { usePipTrashOverlay } from './PipTrashOverlay.native'
import type { PipCloseReason } from './mobile/sessionCloseReason'
import { restoreSavedDeckCard, savedDeck, type SavedDeckCard } from './pipDeckState'
import { useReportPipOverlayModal, useSharedMobileComposerDockMetrics } from './SharedMobileComposer'
import { feedEntryForShare, resolveSharePipOptions, shareFloatingSurface, sharePipIdentity, siteForShareUrl, type ResolvedSharePipOptions } from './sharePip'
import { feedNeedsYou, feedSaved } from './feedPip'
import { savedPipEnabled, useSavedPipEnabled } from './savedPipState'
import { ease } from './ease'
import {
  DOCK_SPRING,
  MAX_VISIBLE_STACK_DEPTH,
  MINI_H,
  MINI_MARGIN,
  MINI_W,
  NO_ARCHIVE_KEY,
  PULL_DETACH_DISTANCE,
  RETURNING_PEEK_HANDOFF_MS,
  computeTuckedSlotTarget,
  deckActionsCompact,
  deckExpandedFrame,
  deckHeaderHeight,
  resetPipRowMotion,
  type CardSide,
  type FloatingDeckSlot,
  type FloatingPipStackPosition,
  type FloatingPipStackProps,
  placeFeedCards,
  type PipDeckActions,
  type PipOrigin,
  type SessionPipDescriptor,
} from './floatingPipStack'
import { PipCardFaceContext } from './PipCardFace.native'
import { feedShareCaption } from './feedPipFace.native'
import {
  HIDDEN_LEFT,
  HIDDEN_NONE,
  HIDDEN_RIGHT,
  SIDE_SLOT_GAP,
  isLeftCorner,
  type Rect,
  bottomDockLift,
  cornerOrigin,
} from './floatingCardGeometry'
import {
  sharePlacement,
  savedPlacement,
  sessionPlacement,
  type DeckKind,
  useDeckCore,
  useDeckPosition,
} from './useFloatingPipDeck.native'
import { FloatingDeckBand, PipDeckHiddenContext } from './FloatingDeckBand.native'
import { pipPullProgress } from './pipMotion'
// the unified PiP stack docks below the top bar (matching the terminal PiP's
// header clearance) instead of tucking right under the notch.
const DOCK_TOP_EXTRA = 52
// gap the composer keeps above the keyboard (mirrors its keyboard-follow
// transform) — the deck's keyboard lift rides the same band.
const KEYBOARD_GAP = 8
// the ONE session terminal/chat float is a single deck member (you're in one
// session at a time); a fixed id keeps it stable across re-registrations.
const SESSION_PIP_ID = 'session'
// the session deck has exactly one card, so its deck key never changes and every
// role the deck addresses by key resolves to it.
const SESSION_PIP_ID_KEY = 0
// the session deck has one card, so its activate hook has nothing to do.
const noop = () => {}

export type { SessionPipDescriptor }
export type FloatingPipPresentation = 'expanded' | 'minimized'

type FloatingPipOpenOptions = {
  origin?: PipOrigin
  presentation?: FloatingPipPresentation
}

// each open call takes an optional `origin` (the press point, via pipPressOrigin)
// so a card opened from a tap zooms in from that point; auto-opens omit it.
export type FloatingPipApi = {
  openSite: (site: Site, options?: FloatingPipOpenOptions & { proxyUrl?: string }) => void
  openFile: (file: ChangedFile, options?: { projectName?: string; origin?: PipOrigin }) => void
  openShare: (item: ShareItem, options?: FloatingPipOpenOptions) => void
  openFeedEntry: (entry: FeedEntry, options?: FloatingPipOpenOptions) => void
  openCloseReason: (reason: PipCloseReason) => void
  openTask: (taskId: string) => void
  // deal cards in one update. background arrivals queue behind the presented card.
  openFeed: (cards: readonly FeedEntry[], options?: { presentation?: FloatingPipPresentation }) => void
  // expand the Saved PiP deck (optionally fronting one saved entry); returns false if disabled or absent.
  openSaved: (entryKey?: string) => boolean
  // a machine's screen, live in the deck: docking it keeps the connection.
  openScreen: (host: string, options?: FloatingPipOpenOptions) => void
  closeFront: () => void
  hidePip: (targetDeck?: 'all' | 'session' | 'share' | 'saved') => void
  // OverviewScreen registers/updates the session terminal/chat float; null unregisters it.
  registerSessionPip: (descriptor: SessionPipDescriptor | null) => void
  // iOS shows an opened share in the PiP card itself (a WKWebView there sits
  // above the app, not under a Metal surface), so nothing hands one to a stage.
  registerShareStage: (open: ((request: ShareStageRequest) => void) | null) => void
}

type FloatingPipItem =
  | {
      key: number
      id: string
      kind: 'close-reason'
      reason: PipCloseReason
      origin?: PipOrigin
      initiallyMinimized?: boolean
    }
  | {
      key: number
      id: string
      kind: 'site'
      site: Site
      proxyUrl?: string
      origin?: PipOrigin
      initiallyMinimized?: boolean
    }
  | {
      key: number
      id: string
      kind: 'file'
      file: ChangedFile
      projectName?: string
      origin?: PipOrigin
      initiallyMinimized?: boolean
    }
  | {
      key: number
      id: string
      kind: 'share'
      entry: FeedEntry
      origin?: PipOrigin
      initiallyMinimized?: boolean
    }
  | {
      key: number
      id: string
      kind: 'screen'
      host: string
      origin?: PipOrigin
      initiallyMinimized?: boolean
    }
  | {
      key: number
      id: string
      kind: 'task'
      taskId: string
      parentCardId?: string
      origin?: PipOrigin
      initiallyMinimized?: false
    }

// the system stacks a page's bar buttons in the Duo's side column, under its status icons
const RAIL_TOP_COVER = 174
const RAIL_TOP_OPEN = 124
const RAIL_BUTTON = 52

const FloatingPipContext = createContext<FloatingPipApi | null>(null)
type PipAvoidance = { edge: 'top'; height: number; left: number; right: number } | { edge: 'bottom'; height: number; includeSafeArea: boolean; ridesKeyboard: boolean } | { edge: 'left'; width: number } | { edge: 'region'; rect: Rect } | { edge: 'sheet'; height: number } | { edge: 'rail'; buttons: number } | { edge: 'hide' }
const PipAvoidanceContext = createContext<((id: string, avoidance: PipAvoidance | null) => void) | null>(null)

function samePipAvoidance(current: PipAvoidance | undefined, next: PipAvoidance) {
  if (!current || current.edge !== next.edge) return false
  switch (next.edge) {
    case 'hide': return true
    case 'left': return current.edge === 'left' && current.width === next.width
    case 'sheet': return current.edge === 'sheet' && current.height === next.height
    case 'rail': return current.edge === 'rail' && current.buttons === next.buttons
    case 'top':
      return current.edge === 'top' && current.height === next.height && current.left === next.left && current.right === next.right
    case 'bottom':
      return current.edge === 'bottom' && current.height === next.height && current.includeSafeArea === next.includeSafeArea && current.ridesKeyboard === next.ridesKeyboard
    case 'region': {
      if (current.edge !== 'region') return false
      const a = current.rect
      const b = next.rect
      return a.x === b.x && a.y === b.y && a.w === b.w && a.h === b.h
    }
  }
}

function cardCoverage(id: string, expanded: boolean) {
  return (prev: Set<string>) => {
    if (prev.has(id) === expanded) return prev
    const next = new Set(prev)
    if (expanded) next.add(id)
    else next.delete(id)
    return next
  }
}

export function FloatingPipProvider({ children }: { children: ReactNode }) {
  const [avoidanceStore] = useState(() => new SliceStore({ avoidances: {} as Record<string, PipAvoidance> }))
  const readAvoidances = useCallback(() => avoidanceStore.values.avoidances, [avoidanceStore])
  const subscribeAvoidances = useCallback((listener: () => void) => avoidanceStore.subscribe('avoidances', listener), [avoidanceStore])
  const avoidances = useSyncExternalStore(subscribeAvoidances, readAvoidances, readAvoidances)
  const setAvoidance = useCallback((id: string, avoidance: PipAvoidance | null) => {
    const previous = avoidanceStore.values.avoidances
    const current = previous[id]
    if (avoidance === null) {
      if (!current) return
      const avoidances = { ...previous }
      delete avoidances[id]
      avoidanceStore.write({ avoidances })
    } else {
      if (samePipAvoidance(current, avoidance)) return
      avoidanceStore.write({ avoidances: { ...previous, [id]: avoidance } })
    }
    avoidanceStore.notify()
  }, [avoidanceStore])
  const connection = useTeamMachineConnectionValue()
  // the deck a relaunch left, read once before the first render.
  const [restored] = useState(restoreDeck)
  const nextKey = useRef(restored.nextKey)
  // items, frontIndex, arrival, and revealNonce live in one atomic state so
  // transitioned background arrivals never split refs/reveal from committed items.
  const [deck, setDeck] = useState<{
    items: FloatingPipItem[]
    frontIndex: number
    revealNonce: number
    arrival: { key: number; nonce: number; expanded: boolean } | null
  }>(() => ({ items: restored.items, frontIndex: restored.front, revealNonce: 0, arrival: null }))
  const { items, frontIndex: frontIndexState, revealNonce, arrival } = deck
  const savedPipOn = useSavedPipEnabled()
  const [savedDeckState, setSavedDeckState] = useState<{
    items: FloatingPipItem[]
    frontIndex: number
    revealNonce: number
    arrival: { key: number; nonce: number; expanded: boolean } | null
    dismissed: ReadonlySet<string>
  }>({ items: [], frontIndex: 0, revealNonce: 0, arrival: null, dismissed: new Set() })
  const {
    items: savedItems,
    frontIndex: savedFrontIndexState,
    revealNonce: savedRevealNonce,
    arrival: savedArrival,
  } = savedDeckState
  const savedDeckActive = savedPipOn && savedItems.length > 0
  const hasUrlShare =
    items.some((item) => item.kind === 'share' && shareFloatingSurface(item.entry.share) === 'web') ||
    (savedDeckActive && savedItems.some((item) => item.kind === 'share' && shareFloatingSurface(item.entry.share) === 'web'))
  const { sites, result: sitesResult } = useSites(hasUrlShare)
  // saved feed cards, so the band's save toggles a card's pin.
  const pins = useFeedPins()
  const pinsRef = useLatestRef(pins)
  // the feed mirror writes this map before paint. openFeedEntry / openFeed read it
  // from event handlers. the provider itself does not subscribe, so a share or
  // activity tick does not re-render the terminal card.
  const feedRef = useRef<Map<string, FeedEntry>>(new Map())
  const [sessionDescriptor, setSessionDescriptor] = useState<SessionPipDescriptor | null>(null)
  // the decks are last-interacted-wins in z order (last element on top); neither
  // deck's position, corner, or tucked-away state is disturbed by the others.
  const [deckOrder, setDeckOrder] = useState<readonly DeckKind[]>(['saved', 'session', 'share'])
  const [shareMinimizeTrigger, setShareMinimizeTrigger] = useState(0)
  const [savedExpandTrigger, setSavedExpandTrigger] = useState(0)
  const [savedMinimizeTrigger, setSavedMinimizeTrigger] = useState(0)
  // registerSessionPip is called again on every focus/surface change, so the raise
  // keys on the session actually changing rather than on re-registration.
  const registeredSessionId = useRef<string | null>(null)
  // ids of cards that currently COVER the screen (expanded, not the docked corner PiP).
  // FloatingPipCard owns its minimized state locally and reports coverage up, so the
  // provider can gate AX-modality on real coverage.
  const [expandedCardIds, setExpandedCardIds] = useState<Set<string>>(() => new Set())
  const [savedExpandedIds, setSavedExpandedIds] = useState<Set<string>>(() => new Set())
  // what the presented card's controls do; each deck's one row acts on these.
  const [deckActions, setDeckActionsState] = useState<PipDeckActions | null>(null)
  const [savedDeckActions, setSavedDeckActionsState] = useState<PipDeckActions | null>(null)
  const sessionDescriptorRef = useLatestRef(sessionDescriptor)
  const expandedCardIdsRef = useLatestRef(expandedCardIds)
  const savedExpandedIdsRef = useLatestRef(savedExpandedIds)
  const setDeckActions = useCallback(
    (next: PipDeckActions | null | ((current: PipDeckActions | null) => PipDeckActions | null)) => {
      setDeckActionsState(next)
    },
    [],
  )
  const setSavedDeckActions = useCallback(
    (next: PipDeckActions | null | ((current: PipDeckActions | null) => PipDeckActions | null)) => {
      setSavedDeckActionsState(next)
    },
    [],
  )

  const collapseOtherExpandedDecks = useCallback((opening: DeckKind) => {
    if (opening !== 'share' && expandedCardIdsRef.current.size > 0) {
      setShareMinimizeTrigger((n) => n + 1)
    }
    if (opening !== 'saved' && savedExpandedIdsRef.current.size > 0) {
      setSavedMinimizeTrigger((n) => n + 1)
    }
    if (opening !== 'session' && sessionDescriptorRef.current?.focused) {
      sessionDescriptorRef.current.onCollapse()
    }
  }, [expandedCardIdsRef, savedExpandedIdsRef, sessionDescriptorRef])

  const minimizeAllExpandedDecks = useCallback(() => {
    if (expandedCardIdsRef.current.size > 0) setShareMinimizeTrigger((n) => n + 1)
    if (savedExpandedIdsRef.current.size > 0) setSavedMinimizeTrigger((n) => n + 1)
    if (sessionDescriptorRef.current?.focused) sessionDescriptorRef.current.onCollapse()
  }, [expandedCardIdsRef, savedExpandedIdsRef, sessionDescriptorRef])

  const raiseDeck = useCallback((deck: DeckKind) => {
    setDeckOrder((prev) => (prev[prev.length - 1] === deck ? prev : [...prev.filter((d) => d !== deck), deck]))
  }, [])

  const raiseShares = useCallback(() => raiseDeck('share'), [raiseDeck])
  const raiseSaved = useCallback(() => raiseDeck('saved'), [raiseDeck])
  const raiseSession = useCallback(() => raiseDeck('session'), [raiseDeck])

  const setCardExpanded = useCallback((id: string, expanded: boolean) => {
    if (expanded) {
      raiseDeck('share')
      collapseOtherExpandedDecks('share')
      markInboxRead(feedRef.current.get(id)?.unreadInboxIds ?? [])
    }
    setExpandedCardIds(cardCoverage(id, expanded))
  }, [collapseOtherExpandedDecks, raiseDeck])

  const setSavedCardExpanded = useCallback((id: string, expanded: boolean) => {
    if (expanded) {
      raiseDeck('saved')
      collapseOtherExpandedDecks('saved')
      markInboxRead(feedRef.current.get(id)?.unreadInboxIds ?? [])
    }
    setSavedExpandedIds(cardCoverage(id, expanded))
  }, [collapseOtherExpandedDecks, raiseDeck])

  const { width, height } = useWindowSize()
  const insets = useSafeAreaInsets()
  // the whole deck docks ABOVE the composer band (the session terminal PiP contract:
  // always above the composer), so every card — site/file/share and the session
  // float — shares one composer-aware bottom inset.
  const {
    composerHeight,
    composerRestingLift: restingLift,
    composerTopOverhang,
    composerFrameLeftInset,
    composerFrameRightInset,
  } = useSharedMobileComposerDockMetrics()
  const screen = useMemo(() => ({ w: width, h: height }), [width, height])
  const { open: feedPanelOpen, cardsBeside: openDuo } = useFeedPanel()
  // keep the dock coordinates on the safe-area floor. active screens declare
  // their bottom controls separately, so an absent row cannot leave a gap.
  const dockFloor = insets.bottom
  const declaredBottoms = Object.values(avoidances).filter((avoidance) => avoidance.edge === 'bottom')
  const declaredTops = Object.values(avoidances).filter((avoidance) => avoidance.edge === 'top')
  const declaredLefts = Object.values(avoidances).filter((avoidance) => avoidance.edge === 'left')
  // a native sheet draws above the whole pip layer, so docked and expanded cards both stop at its top.
  const sheetBottom = Math.max(insets.bottom, ...Object.values(avoidances).map((avoidance) => avoidance.edge === 'sheet' ? avoidance.height : 0))
  const declaredRegions = useMemo(() => Object.values(avoidances).filter((avoidance) => avoidance.edge === 'region').map(({ rect }) => rect), [avoidances])
  const dockLeft = Math.max(insets.left, ...declaredLefts.map(({ width }) => width))
  const topClearance = insets.top + DOCK_TOP_EXTRA
  // the Duo's side column is empty below its buttons, so a small card docks under them at the
  // window's edge. the keyboard lifts a card back up beside them, so it keeps off the column then.
  const cover = useCoverDisplay()
  const sideColumn = useFoldable() && insets.right > 0
  const { height: keyboardHeight, visible: keyboardVisible } = useKeyboardValues()
  const keyboardOpen = useSyncExternalStore(
    useCallback((listener: () => void) => keyboardVisible.subscribe(listener), [keyboardVisible]),
    () => keyboardVisible.get() > 0,
  )
  const dockRight = sideColumn && !keyboardOpen ? 0 : insets.right
  const railButtons = Math.min(cover ? 4 : 3, ...Object.values(avoidances).map((avoidance) => avoidance.edge === 'rail' ? avoidance.buttons : Infinity))
  const railBottom = sideColumn && !keyboardOpen ? (cover ? RAIL_TOP_COVER : RAIL_TOP_OPEN) + railButtons * RAIL_BUTTON : 0
  const leftX = dockLeft + MINI_MARGIN
  const rightX = width - dockRight - MINI_MARGIN - MINI_W
  const leftTop = Math.max(topClearance, ...declaredTops.filter(({ left, right }) => left < leftX + MINI_W && right > leftX).map(({ height }) => height))
  const rightTop = Math.max(topClearance, railBottom, ...declaredTops.filter(({ left, right }) => left < rightX + MINI_W && right > rightX).map(({ height }) => height))
  const bottomClearance = Math.max(sheetBottom, ...declaredBottoms.map(({ height, includeSafeArea }) => height + (includeSafeArea ? dockFloor : 0)))
  const keyboardControls = Math.max(0, ...declaredBottoms.map(({ height, ridesKeyboard }) => ridesKeyboard ? height : 0))
  const dockInsets = useMemo(
    () => ({
      top: topClearance,
      topLeft: leftTop,
      topRight: rightTop,
      bottom: dockFloor,
      left: dockLeft,
      right: insets.right,
      dockRight,
      safeTop: insets.top,
      safeBottom: sheetBottom,
      regions: declaredRegions,
    }),
    [insets.top, insets.right, dockRight, sheetBottom, dockFloor, dockLeft, topClearance, leftTop, rightTop, declaredRegions]
  )
  const screenRef = useLatestRef(screen)
  const dockInsetsRef = useLatestRef(dockInsets)
  const faceFrame = deckExpandedFrame(screen, dockInsets, openDuo ? 'right' : undefined)
  const faceHeaderH = deckHeaderHeight(screen)
  const faceCompact = deckActionsCompact(screen)
  const cardFace = useMemo(
    () => ({ width: faceFrame.w, headerH: faceHeaderH, bodyH: faceFrame.h, compact: faceCompact }),
    [faceCompact, faceFrame.h, faceFrame.w, faceHeaderH]
  )

  // composer follower: a bottom-docked deck clears the composer when their
  // horizontal frames overlap, including the corner glass above it. the composer rests at
  // its live resting lift (the overview's band rides the split, so dragging the
  // split carries the deck along every frame) or above the keyboard, whichever
  // is higher. the declared bottom controls and the visible composer each
  // contribute clearance. keyboard-controller's native animated height,
  // NOT RN Keyboard frame events: those also fire for accessory/autocomplete
  // re-frames with bogus tall frames (observed screenY=347 -> a 527px "inset")
  // which threw the deck to the top of the screen. cards apply the lift as a
  // visual translateY only when docked at a bottom corner. both decks ride it.
  const composerRight = screen.w - composerFrameRightInset
  const leftOverlaps = leftX < composerRight && leftX + MINI_W > composerFrameLeftInset
  const rightOverlaps = rightX < composerRight && rightX + MINI_W > composerFrameLeftInset
  const composerClearanceBaseV = useMemo(
    () => Values.add(composerHeight, composerTopOverhang),
    [composerHeight, composerTopOverhang],
  )
  const restingLiftV = useValue(restingLift)
  const bottomClearanceV = useValue(bottomClearance)
  const keyboardControlsV = useValue(keyboardControls)
  const dockFloorV = useValue(dockFloor)
  const leftOverlapsV = useValue(leftOverlaps ? 1 : 0)
  const rightOverlapsV = useValue(rightOverlaps ? 1 : 0)
  useLayoutEffect(() => {
    Values.batch(() => {
      restingLiftV.set(restingLift)
      bottomClearanceV.set(bottomClearance)
      keyboardControlsV.set(keyboardControls)
      dockFloorV.set(dockFloor)
      leftOverlapsV.set(leftOverlaps ? 1 : 0)
      rightOverlapsV.set(rightOverlaps ? 1 : 0)
    })
  }, [
    bottomClearance,
    bottomClearanceV,
    dockFloor,
    dockFloorV,
    keyboardControls,
    keyboardControlsV,
    leftOverlaps,
    leftOverlapsV,
    restingLift,
    restingLiftV,
    rightOverlaps,
    rightOverlapsV,
  ])
  const composerLift = useMemo(() => {
    const { add, max, multiply, subtract } = Values
    const keyboardBottom = multiply(add(keyboardHeight, KEYBOARD_GAP), keyboardVisible)
    const composerBottom = max(restingLiftV, keyboardBottom)
    const composerClearance = add(composerClearanceBaseV, composerBottom)
    const base = max(bottomClearanceV, add(keyboardBottom, multiply(keyboardControlsV, keyboardVisible)))
    const left = subtract(max(base, multiply(leftOverlapsV, composerClearance)), dockFloorV)
    const right = subtract(max(base, multiply(rightOverlapsV, composerClearance)), dockFloorV)
    return {
      left,
      right,
      get: () => ({ left: left.get(), right: right.get() }),
    }
  }, [
    bottomClearanceV,
    composerClearanceBaseV,
    dockFloorV,
    keyboardControlsV,
    keyboardHeight,
    keyboardVisible,
    leftOverlapsV,
    restingLiftV,
    rightOverlapsV,
  ])

  // three independent decks: active shares/files/sites, the saved stack, and the
  // session terminal/chat float. Each carries peers so side-edge tucks occupy
  // non-overlapping vertical slots when tucked on the same edge.
  const shareCore = useDeckCore(sharePlacement, items.length > 0)
  const savedCore = useDeckCore(savedPlacement, savedDeckActive)
  const sessionCore = useDeckCore(sessionPlacement, !!sessionDescriptor)
  const sharePeers = useMemo(() => [savedCore.peer, sessionCore.peer], [savedCore.peer, sessionCore.peer])
  const savedPeers = useMemo(() => [shareCore.peer, sessionCore.peer], [shareCore.peer, sessionCore.peer])
  const sessionPeers = useMemo(() => [shareCore.peer, savedCore.peer], [shareCore.peer, savedCore.peer])

  const trashOverlay = usePipTrashOverlay(
    screen,
    dockInsets,
    expandedCardIds.size > 0 || savedExpandedIds.size > 0,
  )

  const pos = useDeckPosition({
    core: shareCore,
    placement: sharePlacement,
    active: items.length > 0,
    screen,
    dockInsets,
    composerLift,
    peers: sharePeers,
    trash: trashOverlay.controller,
  })
  const savedPos = useDeckPosition({
    core: savedCore,
    placement: savedPlacement,
    active: savedDeckActive,
    screen,
    dockInsets,
    composerLift,
    peers: savedPeers,
    trash: trashOverlay.controller,
  })
  const sessionPos = useDeckPosition({
    core: sessionCore,
    placement: sessionPlacement,
    active: !!sessionDescriptor,
    screen,
    dockInsets,
    composerLift,
    peers: sessionPeers,
  })
  const beside = useCardSide(pos, openDuo)
  const savedBeside = useCardSide(savedPos, openDuo)

  // if keyboard open/close pushes a bottom-tucked deck vertically onto another
  // deck tucked on the same side, slide the colliding deck into an open slot.
  useEffect(() => {
    const reconcile = () => {
      const decks = [savedPos, pos, sessionPos]
      const lifts = composerLift.get()
      for (let i = 1; i < decks.length; i += 1) {
        const deck = decks[i]
        const side = deck.hiddenSide.get()
        if (deck.active.get() <= 0 || deck.isHydrated.get() <= 0 || side === HIDDEN_NONE) continue
        const deckDrawnY = deck.tuckedTargetStoredY.get() - bottomDockLift(deck.dockedCorner.get(), lifts.left, lifts.right)
        let overlaps = false
        for (let j = 0; j < i; j += 1) {
          const other = decks[j]
          if (other.active.get() <= 0 || other.isHydrated.get() <= 0 || other.hiddenSide.get() !== side) continue
          const otherDrawnY = other.tuckedTargetStoredY.get() - bottomDockLift(other.dockedCorner.get(), lifts.left, lifts.right)
          if (Math.abs(deckDrawnY - otherDrawnY) < MINI_H + SIDE_SLOT_GAP - 1) {
            overlaps = true
            break
          }
        }
        if (!overlaps) continue
        const slot = computeTuckedSlotTarget(deck, side, screenRef.current, dockInsetsRef.current, deckDrawnY)
        deck.dockedCorner.set(slot.corner)
        deck.tuckedTargetStoredY.set(slot.storedY)
        void deck.cornerX.setSource(Values.spring(slot.x, DOCK_SPRING))
        void deck.cornerY.setSource(Values.spring(slot.storedY, DOCK_SPRING))
      }
    }
    const didShow = onMobileKeyboardEvent('keyboardDidShow', reconcile)
    const didHide = onMobileKeyboardEvent('keyboardDidHide', reconcile)
    return () => {
      didShow()
      didHide()
    }
  }, [composerLift, pos, savedPos, sessionPos])

  // mirrors items for the close paths, which need the share id of the card being
  // dismissed without taking a dependency on the deck — that would rebuild every
  // card's onClose on every deck change.
  const itemsRef = useRef<FloatingPipItem[]>(restored.items)
  const savedItemsRef = useRef<FloatingPipItem[]>([])
  const savedFrontIndexRef = useRef(0)
  const appliedSavedRevealNonceRef = useRef(0)
  const hadSyncedSavedRef = useRef(false)
  const prevSavedPipOnRef = useRef(savedPipOn)
  const closedHistoryRef = useRef<{ item: FloatingPipItem; durable: boolean }[]>([])
  const [canRestoreClosed, setCanRestoreClosed] = useState(false)
  const recordClosedItems = useCallback((closed: readonly { item: FloatingPipItem; durable: boolean }[]) => {
    if (closed.length === 0) return
    const next = closedHistoryRef.current.filter((entry) => !closed.some((added) => added.item.id === entry.item.id))
    next.push(...closed)
    closedHistoryRef.current = next.slice(-20)
    setCanRestoreClosed(closedHistoryRef.current.length > 0)
  }, [])
  // react commits the presented card before publishing the row's shared index.
  const frontIndexRef = useRef(restored.front)
  const appliedRevealNonceRef = useRef(0)

  // The one card the deck has just presented to. `expanded` says whether it
  // arrives full-screen (a page, or an archive of the card ahead of it) or into
  // the docked fan (the compact band's chevron, a fan tap).
  const arrivalCount = useRef(0)
  const nextArrival = useCallback((item: FloatingPipItem, expanded: boolean) => {
    arrivalCount.current += 1
    return { key: item.key, nonce: arrivalCount.current, expanded }
  }, [])

  // bringing a card to the front is a change of WHICH INDEX IS PRESENTED, never a
  // re-order: nothing remounts, no WebView reloads, and a video keeps playing
  // through it.
  const present = useCallback(
    (index: number, expanded: boolean) => {
      raiseShares()
      setDeck((current) => {
        if (current.items.length === 0) return current
        const resolved = ((index % current.items.length) + current.items.length) % current.items.length
        if (resolved === current.frontIndex) return current
        const arriving = current.items[resolved]
        return {
          ...current,
          frontIndex: resolved,
          arrival: arriving ? nextArrival(arriving, expanded) : current.arrival,
        }
      })
    },
    [nextArrival, raiseShares]
  )

  const revealDeck = useCallback((deckPosition: FloatingPipStackPosition) => {
    deckPosition.hiddenSide.set(HIDDEN_NONE)
    deckPosition.returnHiddenSide.set(HIDDEN_NONE)
    deckPosition.dragX.set(0)
    deckPosition.dragY.set(0)
    const corner = deckPosition.dockedCorner.get()
    const lifts = deckPosition.composerLift.get()
    const target = cornerOrigin(corner, screenRef.current, dockInsetsRef.current, MINI_W, MINI_H, MINI_MARGIN, bottomDockLift(corner, lifts.left, lifts.right))
    void deckPosition.cornerX.setSource(Values.spring(target.x, DOCK_SPRING))
    void deckPosition.cornerY.setSource(Values.spring(target.y, DOCK_SPRING))
  }, [dockInsetsRef, screenRef])

  // keep tucked cards reachable at the screen edge.
  const prepareDeckForArrival = useCallback((deckPosition: FloatingPipStackPosition) => {
    if (deckPosition.hiddenSide.get() === HIDDEN_NONE) return
    if (deckPosition.frontMorph.get() < 0.5) {
      deckPosition.hiddenSide.set(HIDDEN_NONE)
      return
    }
    revealDeck(deckPosition)
  }, [revealDeck])

  // the deck's refs, order, presented index, and edge reveal reach the ui
  // thread together, in one place, once react has committed the cards they
  // describe. writing the index or revealing the hidden deck ahead of the
  // commit is what split frontIndex from items or slid in the old front card.
  useLayoutEffect(() => {
    const previousOrigin = itemsRef.current[frontIndexRef.current]?.origin
    const origin = items[frontIndexState]?.origin
    itemsRef.current = items
    frontIndexRef.current = frontIndexState
    const releaseDropped = commitPipRow(pos, items, frontIndexState, !!origin?.source && origin !== previousOrigin)
    if (revealNonce !== appliedRevealNonceRef.current) {
      appliedRevealNonceRef.current = revealNonce
      if (items.length > 0) prepareDeckForArrival(pos)
    }
    return releaseDropped
  }, [frontIndexState, items, pos, prepareDeckForArrival, revealNonce])

  useLayoutEffect(() => {
    savedItemsRef.current = savedItems
    savedFrontIndexRef.current = savedFrontIndexState
    if (!savedPipOn) return
    const releaseDropped = commitPipRow(savedPos, savedItems, savedFrontIndexState)
    if (savedRevealNonce !== appliedSavedRevealNonceRef.current) {
      appliedSavedRevealNonceRef.current = savedRevealNonce
      if (savedItems.length > 0) prepareDeckForArrival(savedPos)
    }
    return releaseDropped
  }, [prepareDeckForArrival, savedFrontIndexState, savedItems, savedPipOn, savedPos, savedRevealNonce])

  const evictSavedFromShareDeck = useCallback(
    (savedKeys: { readonly size: number; has(key: string): boolean }, savedCardIds?: ReadonlySet<string>) => {
      if (savedKeys.size === 0 && (!savedCardIds || savedCardIds.size === 0)) return
      const isSavedCard = (candidate: FloatingPipItem) => {
        const key = feedKeyOf(candidate)
        return (key !== undefined && savedKeys.has(key)) || (savedCardIds !== undefined && savedCardIds.has(candidate.id))
      }
      const evictedIds = itemsRef.current.filter(isSavedCard).map((candidate) => candidate.id)
      if (evictedIds.length === 0) return
      const evictedSet = new Set(evictedIds)
      setDeck((current) => {
        const kept: FloatingPipItem[] = []
        let removedBeforeFront = 0
        for (let i = 0; i < current.items.length; i += 1) {
          const candidate = current.items[i]!
          if (isSavedCard(candidate)) {
            if (i < current.frontIndex) removedBeforeFront += 1
          } else {
            kept.push(candidate)
          }
        }
        if (kept.length === current.items.length) return current
        const nextFront = kept.length > 0 ? Math.min(Math.max(0, current.frontIndex - removedBeforeFront), kept.length - 1) : 0
        return { ...current, items: kept, frontIndex: nextFront }
      })
      setExpandedCardIds((prev) => {
        if (prev.size === 0) return prev
        let changed = false
        const next = new Set(prev)
        for (const id of evictedSet) {
          if (next.delete(id)) changed = true
        }
        return changed ? next : prev
      })
      if (itemsRef.current.length <= evictedIds.length) setDeckActionsState(null)
    },
    []
  )

  // toggling Saved PiP off clears expanded/action state cleanly; toggling it on
  // reveals the Saved deck onscreen so the toggle gives immediate visual feedback.
  useEffect(() => {
    const previous = prevSavedPipOnRef.current
    prevSavedPipOnRef.current = savedPipOn
    if (previous === savedPipOn) return
    if (!savedPipOn) {
      setSavedExpandedIds((prev) => (prev.size === 0 ? prev : new Set()))
      setSavedDeckActionsState(null)
      return
    }
    evictSavedFromShareDeck(pinsRef.current, new Set(savedItemsRef.current.map((item) => item.id)))
    savedPlacement.set({ corner: savedPlacement.get().corner, hidden: HIDDEN_NONE })
    if (savedItemsRef.current.length > 0) {
      raiseSaved()
      setSavedDeckState((current) => ({ ...current, revealNonce: current.revealNonce + 1 }))
    }
  }, [evictSavedFromShareDeck, pinsRef, raiseSaved, savedPipOn])

  // commit the incoming card while the row holds the last frame of the throw.
  // stable callbacks rather than useCallback, here and for stepDeck and closeAll:
  // the deck render loop hands them to every card, and a ref-reading callback
  // passed through that loop reads as render-time ref access to the compiler.
  const pageDeck = useStableCallback(
    (direction: 1 | -1) => {
      raiseShares()
      const snapshot = itemsRef.current
      if (snapshot.length < 2) return
      const nextIdx = ((frontIndexRef.current + direction) % snapshot.length + snapshot.length) % snapshot.length
      const nextCard = snapshot[nextIdx]
      if (nextCard) setExpandedCardIds(cardCoverage(nextCard.id, true))
      setDeck((current) => {
        if (current.items.length < 2) return current
        const resolved = ((current.frontIndex + direction) % current.items.length + current.items.length) % current.items.length
        const arriving = current.items[resolved]
        return {
          ...current,
          frontIndex: resolved,
          arrival: arriving ? nextArrival(arriving, true) : current.arrival,
        }
      })
    }
  )

  // the docked compact band's chevron (and a sideways swipe on the docked card)
  // steps the deck on by one. It lands in the docked fan, not expanded: you are
  // flipping through the deck, not opening a card.
  const stepDeck = useStableCallback(() => {
    const count = itemsRef.current.length
    if (count < 2) return
    present(frontIndexRef.current + 1, false)
  })

  const presentSaved = useCallback(
    (index: number, expanded: boolean) => {
      raiseSaved()
      setSavedDeckState((current) => {
        if (current.items.length === 0) return current
        const resolved = ((index % current.items.length) + current.items.length) % current.items.length
        if (resolved === current.frontIndex) return current
        const arriving = current.items[resolved]
        return {
          ...current,
          frontIndex: resolved,
          arrival: arriving ? nextArrival(arriving, expanded) : current.arrival,
        }
      })
    },
    [nextArrival, raiseSaved]
  )

  const pageSavedDeck = useStableCallback((direction: 1 | -1) => {
    raiseSaved()
    const snapshot = savedItemsRef.current
    if (snapshot.length < 2) return
    const nextIdx = ((savedFrontIndexRef.current + direction) % snapshot.length + snapshot.length) % snapshot.length
    const nextCard = snapshot[nextIdx]
    if (nextCard) setSavedExpandedIds(cardCoverage(nextCard.id, true))
    setSavedDeckState((current) => {
      if (current.items.length < 2) return current
      const resolved = ((current.frontIndex + direction) % current.items.length + current.items.length) % current.items.length
      const arriving = current.items[resolved]
      return {
        ...current,
        frontIndex: resolved,
        arrival: arriving ? nextArrival(arriving, true) : current.arrival,
      }
    })
  })

  const stepSavedDeck = useStableCallback(() => {
    const count = savedItemsRef.current.length
    if (count < 2) return
    presentSaved(savedFrontIndexRef.current + 1, false)
  })

  const dismissSavedCard = useCallback(
    (id: string) => {
      const leaving = savedItemsRef.current.find((candidate) => candidate.id === id)
      const wasExpanded = savedPos.frontMorph.get() < 0.5
      let arrivingExpandedId: string | undefined
      if (wasExpanded) {
        const snapshot = savedItemsRef.current
        const curFront = savedFrontIndexRef.current
        const idx = snapshot.findIndex((candidate) => candidate.id === id)
        if (idx >= 0) {
          const rest = snapshot.filter((candidate) => candidate.id !== id)
          if (rest.length > 0) {
            const slide = idx < curFront ? 1 : 0
            const nextFront = (curFront - slide) % rest.length
            arrivingExpandedId = rest[nextFront]?.id
          }
        }
      }
      setSavedDeckState((current) => {
        const index = current.items.findIndex((candidate) => candidate.id === id)
        if (index < 0) return current
        const next = current.items.filter((candidate) => candidate.id !== id)
        const slide = index < current.frontIndex ? 1 : 0
        const presented = next.length > 0 ? (current.frontIndex - slide) % next.length : 0
        const arriving = next[presented]
        return {
          ...current,
          items: next,
          frontIndex: presented,
          arrival: arriving ? nextArrival(arriving, wasExpanded) : current.arrival,
          dismissed: new Set(current.dismissed).add(id),
        }
      })
      setSavedExpandedIds((prev) => {
        const hadLeaving = prev.has(id)
        const needsArriving = !!arrivingExpandedId && !prev.has(arrivingExpandedId)
        if (!hadLeaving && !needsArriving) return prev
        const next = new Set(prev)
        next.delete(id)
        if (arrivingExpandedId) next.add(arrivingExpandedId)
        return next
      })
      if (leaving && savedItemsRef.current.length <= 1) setSavedDeckActionsState(null)
    },
    [nextArrival, savedPos]
  )

  const clearAllSavedCards = useStableCallback(() => {
    if (savedItemsRef.current.length === 0) return
    void One.Haptics.impact('soft')
    setSavedExpandedIds((prev) => (prev.size === 0 ? prev : new Set()))
    setSavedDeckActionsState(null)
    setSavedDeckState((current) => ({
      ...current,
      items: [],
      frontIndex: 0,
      arrival: null,
      dismissed: new Set([...current.dismissed, ...current.items.map((item) => item.id)]),
    }))
  })

  const syncSavedItems = useCallback(
    (savedEntries: readonly FeedEntry[], loaded: boolean) => {
      const isLiveUpdate = hadSyncedSavedRef.current
      if (loaded) hadSyncedSavedRef.current = true
      const savedKeys = new Set(savedEntries.map((entry) => entry.key))
      const pinned = pinsRef.current
      // keep the Share and Saved stacks strictly disjoint whenever Saved PiP is on.
      if (savedPipEnabled.get() && savedKeys.size > 0) {
        evictSavedFromShareDeck(savedKeys, savedKeys)
      }
      setSavedDeckState((current) => {
        const dismissed = loaded && current.dismissed.size > 0
          ? new Set([...current.dismissed].filter((id) => pinned.has(id)))
          : current.dismissed
        const existingById = new Map(current.items.map((item) => [item.id, item]))
        const next: FloatingPipItem[] = []
        for (const entry of savedEntries) {
          if (dismissed.has(entry.key)) continue
          const prev = existingById.get(entry.key)
          if (prev?.kind === 'share') {
            next.push(prev.entry === entry ? prev : { ...prev, entry })
          } else {
            next.push(feedDeckItem(entry, { presentation: 'minimized' }, nextKey.current++))
          }
        }

        const unchanged =
          next.length === current.items.length && next.every((item, index) => item === current.items[index])
        if (unchanged) return dismissed.size === current.dismissed.size ? current : { ...current, dismissed }

        const hadExpanded = savedPos.frontMorph.get() < 0.5
        const presentedId = current.items[current.frontIndex]?.id
        const addedIndex = next.findIndex((item) => !existingById.has(item.id))
        let nextIndex = 0
        if (!hadExpanded && addedIndex >= 0) {
          nextIndex = addedIndex
        } else if (presentedId) {
          const idx = next.findIndex((item) => item.id === presentedId)
          nextIndex = idx >= 0 ? idx : Math.min(current.frontIndex, Math.max(0, next.length - 1))
        }
        // when the user saves a new item while Saved PiP is enabled, reveal it
        // onscreen even if the Saved deck was previously tucked at the edge.
        const shouldReveal = isLiveUpdate && addedIndex >= 0 && savedPipEnabled.get()
        if (shouldReveal && current.items.length === 0) {
          savedPlacement.set({ corner: savedPlacement.get().corner, hidden: HIDDEN_NONE })
        }
        return {
          ...current,
          items: next,
          frontIndex: nextIndex,
          revealNonce: shouldReveal ? current.revealNonce + 1 : current.revealNonce,
          dismissed,
        }
      })
    },
    [evictSavedFromShareDeck, pinsRef, savedPos]
  )

  const openSaved = useCallback(
    (entryKey?: string): boolean => {
      if (!savedPipEnabled.get()) return false
      const snapshot = savedItemsRef.current
      const targetIndex = entryKey
        ? snapshot.findIndex((candidate) => candidate.id === entryKey)
        : savedFrontIndexRef.current
      const existing = snapshot[targetIndex]
      const entry = !existing && entryKey ? feedRef.current.get(entryKey) : undefined
      const target = existing ?? (entry?.saved ? feedDeckItem(entry, undefined, nextKey.current++) : undefined)
      if (!target) return false
      dismissKeyboard()
      raiseSaved()
      collapseOtherExpandedDecks('saved')
      setSavedExpandedIds(cardCoverage(target.id, true))
      if (existing && targetIndex === savedFrontIndexRef.current) {
        if (savedPos.frontMorph.get() >= 0.5) {
          setSavedExpandTrigger((n) => n + 1)
        }
        return true
      }
      const arrival = nextArrival(target, true)
      setSavedDeckState((current) => {
        const index = current.items.findIndex((item) => item.id === target.id)
        if (index >= 0) {
          return { ...current, frontIndex: index, arrival: { ...arrival, key: current.items[index]!.key } }
        }
        const front = current.frontIndex
        const dismissed = new Set(current.dismissed)
        dismissed.delete(target.id)
        return {
          ...current,
          items: [...current.items.slice(0, front), target, ...current.items.slice(front)],
          frontIndex: front,
          revealNonce: current.revealNonce + 1,
          arrival,
          dismissed,
        }
      })
      return true
    },
    [collapseOtherExpandedDecks, nextArrival, raiseSaved, savedPos]
  )

  // the presented card finished its archive drop. related task cards return
  // to their recorded parent even if a new share has taken the next slot.
  const archiveCard = useCallback(
    (id: string, durable: boolean) => {
      const leaving = itemsRef.current.find((candidate) => candidate.id === id)
      // a card that was covering the screen hands the full-screen presentation
      // to whatever takes its place; a docked one just leaves the fan alone.
      const wasExpanded = pos.frontMorph.get() < 0.5
      let arrivingExpandedId: string | undefined
      if (wasExpanded) {
        const snapshot = itemsRef.current
        const curFront = frontIndexRef.current
        const idx = snapshot.findIndex((candidate) => candidate.id === id)
        if (idx === curFront) {
          const rest = snapshot.filter((candidate) => candidate.id !== id)
          const removed = snapshot[idx]
          const presentedTask = removed?.kind === 'task' ? removed : undefined
          const parentIdx = presentedTask?.parentCardId
            ? rest.findIndex((candidate) => candidate.id === presentedTask.parentCardId)
            : -1
          const leavingRootTask = Boolean(presentedTask && !presentedTask.parentCardId)
          if (!leavingRootTask && rest.length > 0) {
            const nextFront = parentIdx >= 0 ? parentIdx : curFront % rest.length
            arrivingExpandedId = rest[nextFront]?.id
          }
        }
      }
      setDeck((current) => {
        const index = current.items.findIndex((candidate) => candidate.id === id)
        if (index < 0) return current
        const next = current.items.filter((candidate) => candidate.id !== id)
        const removed = current.items[index]
        const presentedTask = index === current.frontIndex && removed.kind === 'task' ? removed : undefined
        const parentIndex = presentedTask?.parentCardId
          ? next.findIndex((candidate) => candidate.id === presentedTask.parentCardId)
          : -1
        const leavingRootTask = presentedTask && !presentedTask.parentCardId
        const slide = index < current.frontIndex ? 1 : 0
        const presented = parentIndex >= 0
          ? parentIndex
          : next.length > 0 ? (current.frontIndex - slide) % next.length : 0
        // a card leaving from behind the presented one, as one zooming back while a
        // newer card opened, leaves that card presented as it is.
        if (index !== current.frontIndex) return { ...current, items: next, frontIndex: presented }
        const arriving = next[presented]
        return {
          ...current,
          items: next,
          frontIndex: presented,
          arrival: arriving ? nextArrival(arriving, wasExpanded && !leavingRootTask) : current.arrival,
        }
      })
      // clear the leaving card's expanded/action state and carry expanded to
      // the arriving card in the same batch so the control band never drops.
      setExpandedCardIds((prev) => {
        const hadLeaving = prev.has(id)
        const needsArriving = !!arrivingExpandedId && !prev.has(arrivingExpandedId)
        if (!hadLeaving && !needsArriving) return prev
        const next = new Set(prev)
        next.delete(id)
        if (arrivingExpandedId) next.add(arrivingExpandedId)
        return next
      })
      if (leaving && itemsRef.current.length <= 1) setDeckActionsState(null)
      if (leaving) {
        // defer feed/persistence writes past the card-removal frame so Zero and
        // feed subscribers do not stall the deck commit.
        const leavingEntry = leaving.kind === 'share' ? (feedRef.current.get(id) ?? leaving.entry) : undefined
        requestAnimationFrame(() => {
          recordClosedItems([{ item: leaving, durable }])
          if (durable && leaving.kind === 'share') clearFeedEntry(id, leavingEntry)
        })
      }
    },
    [nextArrival, pos, recordClosedItems]
  )

  // insert behind the presented card so it stays in place.
  const placeItem = useCallback(
    (
      current: {
        items: FloatingPipItem[]
        frontIndex: number
        revealNonce: number
        arrival: { key: number; nonce: number; expanded: boolean } | null
      },
      next: FloatingPipItem,
      parentCardId?: string,
      announced?: { key: number; nonce: number; expanded: boolean },
    ): {
      items: FloatingPipItem[]
      frontIndex: number
      revealNonce: number
      arrival: { key: number; nonce: number; expanded: boolean } | null
    } => {
      const revealNonce = current.items.length > 0 ? current.revealNonce + 1 : current.revealNonce
      const arrival = announced ?? current.arrival
      if (parentCardId) {
        const withoutChild = current.items.filter((item) => item.id !== next.id)
        const parentIndex = withoutChild.findIndex((item) => item.id === parentCardId)
        if (parentIndex >= 0) {
          return {
            items: [...withoutChild.slice(0, parentIndex), next, ...withoutChild.slice(parentIndex)],
            frontIndex: parentIndex,
            revealNonce,
            arrival,
          }
        }
      }
      const existingIndex = current.items.findIndex((item) => item.id === next.id)
      // the visible docked card becomes the peek when a feed tile opens above it.
      if (next.origin?.source && !next.initiallyMinimized && existingIndex !== current.frontIndex) {
        const rest = current.items.filter((item) => item.id !== next.id)
        const frontIndex = current.frontIndex - Number(existingIndex >= 0 && existingIndex < current.frontIndex)
        return {
          items: [...rest.slice(0, frontIndex), next, ...rest.slice(frontIndex)],
          frontIndex,
          revealNonce,
          arrival,
        }
      }
      if (existingIndex >= 0) {
        const replaced = current.items.slice()
        replaced[existingIndex] = next
        // present the selected share at the front of the deck.
        return {
          items: replaced,
          frontIndex: !next.initiallyMinimized ? existingIndex : current.frontIndex,
          revealNonce,
          arrival,
        }
      }
      const presentedExpanded = current.items.length > 0 && pos.frontMorph.get() < 0.5
      if (next.initiallyMinimized && presentedExpanded) {
        const behind = Math.min(current.items.length, current.frontIndex + 1)
        return {
          items: [...current.items.slice(0, behind), next, ...current.items.slice(behind)],
          frontIndex: current.frontIndex,
          revealNonce,
          arrival,
        }
      }
      // the new card is the presented one; the row's index says so too.
      return {
        items: [next, ...current.items],
        frontIndex: 0,
        revealNonce,
        arrival,
      }
    },
    [pos]
  )

  const openSite = useCallback((site: Site, options?: FloatingPipOpenOptions & { proxyUrl?: string }) => {
    const minimized = options?.presentation === 'minimized'
    if (!minimized) {
      dismissKeyboard()
      collapseOtherExpandedDecks('share')
    }
    const id = `site:${site.id}`
    const apply = () => {
      raiseShares()
      setDeck((current) => {
        const existing = current.items.find((item) => item.id === id)
        const next: FloatingPipItem = {
          // opening from a source is an explicit presentation request. a fresh key
          // resets a card that may already be minimized so the requested mode wins.
          key: nextKey.current++,
          id,
          kind: 'site',
          site,
          proxyUrl: options?.proxyUrl,
          origin: minimized ? (existing ? undefined : options?.origin) : options?.origin,
          initiallyMinimized: minimized,
        }
        return placeItem(current, next)
      })
    }
    if (minimized) startTransition(apply)
    else apply()
  }, [collapseOtherExpandedDecks, placeItem, raiseShares])

  const openFile = useCallback((file: ChangedFile, options?: { projectName?: string; origin?: PipOrigin }) => {
    raiseShares()
    dismissKeyboard()
    collapseOtherExpandedDecks('share')
    const id = `file:${options?.projectName ?? ''}:${file.path}`
    setDeck((current) => {
      const existing = current.items.find((item) => item.id === id)
      let key: number
      if (existing !== undefined) {
        key = existing.key
      } else {
        key = nextKey.current
        nextKey.current += 1
      }
      const next: FloatingPipItem = {
        key,
        id,
        kind: 'file',
        file,
        projectName: options?.projectName,
        origin: existing ? undefined : options?.origin,
      }
      return placeItem(current, next)
    })
  }, [collapseOtherExpandedDecks, placeItem, raiseShares])

  const openCloseReason = useStableCallback((reason: PipCloseReason) => {
    raiseShares()
    collapseOtherExpandedDecks('share')
    setDeck((current) => placeItem(current, {
      key: nextKey.current++,
      id: reason.id,
      kind: 'close-reason',
      reason,
    }))
  })

  const openTask = useStableCallback((taskId: string, parentCardId?: string) => {
    raiseShares()
    collapseOtherExpandedDecks('share')
    setDeck((current) => {
      const key = nextKey.current++
      // each visit owns its scroll position, including a link back to an ancestor.
      return placeItem(current, { key, id: `task:${key}`, kind: 'task', taskId, parentCardId }, parentCardId)
    })
  })

  // an open screen keeps its key, so asking for it again presents the same live
  // connection instead of signing in again.
  const openScreen = useCallback(
    (host: string, options?: FloatingPipOpenOptions) => {
      const minimized = options?.presentation === 'minimized'
      if (!minimized) {
        dismissKeyboard()
        collapseOtherExpandedDecks('share')
      }
      const id = `screen:${host}`
      const apply = () => {
        raiseShares()
        setDeck((current) => {
          const existing = current.items.find((candidate) => candidate.id === id)
          let key: number
          if (existing !== undefined) {
            key = existing.key
          } else {
            key = nextKey.current
            nextKey.current += 1
          }
          const next: FloatingPipItem = {
            key,
            id,
            kind: 'screen',
            host,
            origin: minimized ? (existing ? undefined : options?.origin) : options?.origin,
            initiallyMinimized: minimized,
          }
          return placeItem(current, next)
        })
      }
      if (minimized) startTransition(apply)
      else apply()
    },
    [collapseOtherExpandedDecks, placeItem, raiseShares]
  )

  // the feed button: deal every card in ONE deck update, the first presented
  // expanded and the rest docked behind it. opening them one by one re-fronted
  // the deck two dozen times in a tick and left it drawing nothing.
  const openFeed = useCallback(
    (cards: readonly FeedEntry[], options?: { presentation?: FloatingPipPresentation }) => {
      if (cards.length === 0) return
      const front = options?.presentation ?? 'expanded'
      const minimized = front === 'minimized'
      if (!minimized) {
        raiseShares()
        dismissKeyboard()
        collapseOtherExpandedDecks('share')
      }
      const dealt: FloatingPipItem[] = []
      const pinned = pinsRef.current
      for (const card of cards) {
        if (card.saved || pinned.has(card.key)) continue
        const presentation = dealt.length === 0 ? front : 'minimized'
        if (dealt.some((existing) => existing.id === card.key)) continue
        const next = feedDeckItem(feedRef.current.get(card.key) ?? card, { presentation }, nextKey.current++)
        dealt.push(next)
      }
      if (dealt.length === 0) return
      if (!minimized) setExpandedCardIds(cardCoverage(dealt[0]!.id, true))
      // background mounts yield to active scrolling. an open card keeps its place
      // and arrivals queue behind it; a docked deck shows the newest.
      const apply = () => {
        setDeck((current) => ({
          ...current,
          ...placeFeedCards(current, dealt, minimized && pos.frontMorph.get() < 0.5),
          revealNonce: current.items.length > 0 ? current.revealNonce + 1 : current.revealNonce,
        }))
      }
      if (minimized) startTransition(apply)
      else apply()
    },
    [collapseOtherExpandedDecks, feedRef, pinsRef, raiseShares]
  )

  const openFeedEntry = useCallback(
    (entry: FeedEntry, options?: FloatingPipOpenOptions & { parentCardId?: string }) => {
      const minimized = options?.presentation === 'minimized'
      if (!minimized && !options?.parentCardId && savedPipEnabled.get() && (entry.saved || pinsRef.current.has(entry.key)) && openSaved(entry.key)) {
        return true
      }
      const card = feedDeckItem(entry, options, nextKey.current++)
      const nonce = ++arrivalCount.current
      if (!minimized) {
        // transfer coverage with the front card so the shared controls stay mounted.
        setExpandedCardIds(cardCoverage(card.id, true))
        dismissKeyboard()
        collapseOtherExpandedDecks('share')
      }
      const apply = () => {
        raiseShares()
        setDeck((current) => {
          const existing = current.items.find((candidate) => candidate.id === card.id)
          const reuse = existing?.kind === card.kind && !card.initiallyMinimized
          const origin = card.initiallyMinimized && existing ? undefined : options?.origin
          const next = {
            ...card,
            key: reuse ? existing.key : card.key,
            origin,
          }
          return placeItem(current, next, options?.parentCardId, reuse ? { key: next.key, nonce, expanded: true } : undefined)
        })
      }
      if (minimized) startTransition(apply)
      else apply()
      return true
    },
    [collapseOtherExpandedDecks, openSaved, pinsRef, placeItem, raiseShares]
  )

  const openShare = useStableCallback((item: ShareItem, options?: FloatingPipOpenOptions & { parentCardId?: string }) => {
    if (!shareFloatingSurface(item)) return false
    recordDiagnosticEvent('share.pip_open', {
      shareId: item.id,
      kind: item.kind,
      createdAtMs: item.createdAtMs,
      presentation: options?.presentation ?? 'expanded',
    })
    return openFeedEntry(feedRef.current.get(sharePipIdentity(item)) ?? feedEntryForShare(item), options)
  })

  // what a relaunch restores: the cards that are not live-only views, which one
  // is presented, and whether it covers the screen.
  const shareExpanded = expandedCardIds.size > 0
  useEffect(() => {
    const cards = items.flatMap((item): SavedDeckCard[] => {
      switch (item.kind) {
        case 'share':
          return [{ key: item.key, id: item.id, kind: 'share', entry: item.entry }]
        case 'task':
          return [{ key: item.key, id: item.id, kind: 'task', taskId: item.taskId, parentCardId: item.parentCardId }]
        case 'screen':
          return [{ key: item.key, id: item.id, kind: 'screen', host: item.host }]
        default:
          return []
      }
    })
    savedDeck.set({ cards, front: items[frontIndexState]?.id ?? '', expanded: shareExpanded })
  }, [frontIndexState, items, shareExpanded])

  // Used by callers outside the deck (a site card's own dismiss) that want the
  // card they are showing to go away. It takes the PRESENTED card, not the first
  // one in the array, and it skips the archive drop: the caller is not animating.
  const closeFront = useCallback(() => {
    const presented = itemsRef.current[frontIndexRef.current]
    if (presented) archiveCard(presented.id, true)
  }, [archiveCard])

  // press and hold close: the deck and the whole feed behind it are cleared, so
  // the feed button's count drops to nothing, it does not deal any of it back,
  // and a relaunch does not restore the cards. clearing only the dealt cards
  // left the rest of a long unread backlog to come back 24 at a time.
  const closeAll = useStableCallback(() => {
    const leaving = itemsRef.current
    if (leaving.length === 0) return
    void One.Haptics.impact('soft')
    const front = frontIndexRef.current
    const ordered = leaving.filter((_, i) => i !== front)
    if (leaving[front]) ordered.push(leaving[front])
    recordClosedItems(ordered.map((item) => ({ item, durable: true })))
    const entries = new Map(feedNeedsYou([...feedRef.current.values()], getFeedCleared()).map((entry) => [entry.key, entry]))
    for (const item of leaving) {
      if (item.kind === 'share') entries.set(item.id, feedRef.current.get(item.id) ?? item.entry)
    }
    setFeedCleared([...entries.keys()])
    markInboxRead([...new Set([...entries.values()].flatMap((entry) => entry.unreadInboxIds))])
    setExpandedCardIds((prev) => (prev.size === 0 ? prev : new Set()))
    setDeckActionsState(null)
    setDeck((current) => ({ ...current, items: [], frontIndex: 0 }))
  })

  // press and hold Hide: bring back the most recently closed card to the front of the deck.
  const restoreLastClosed = useStableCallback(() => {
    const entry = closedHistoryRef.current.pop()
    setCanRestoreClosed(closedHistoryRef.current.length > 0)
    if (!entry) return
    void One.Haptics.impact('medium')
    raiseShares()
    dismissKeyboard()
    collapseOtherExpandedDecks('share')
    if (entry.durable) {
      const feedKey = feedKeyOf(entry.item)
      if (feedKey) unmarkFeedCleared(feedKey)
    }
    const restored: FloatingPipItem = {
      ...entry.item,
      key: nextKey.current++,
      origin: undefined,
      initiallyMinimized: false,
    }
    setExpandedCardIds(cardCoverage(restored.id, true))
    setDeck((current) => placeItem(current, restored, undefined, nextArrival(restored, true)))
  })

  // the session terminal/chat float is its own one-card deck, so registering it is
  // just publishing the descriptor — it never joins the share deck's order.
  const registerSessionPip = useCallback((descriptor: SessionPipDescriptor | null) => {
    const nextId = descriptor?.sessionId ?? null
    if (nextId && nextId !== registeredSessionId.current) raiseSession()
    registeredSessionId.current = nextId
    setSessionDescriptor(descriptor)
  }, [raiseSession])

  // Standard edge-tuck spring animation hiding the deck offscreen to the side
  const hideDeck = useCallback(
    (deckPosition: FloatingPipStackPosition) => {
      if (deckPosition.hiddenSide.get() !== HIDDEN_NONE) {
        return
      }
      const corner = deckPosition.dockedCorner.get()
      const side = corner === 'tl' || corner === 'bl' ? HIDDEN_LEFT : HIDDEN_RIGHT
      const slot = computeTuckedSlotTarget(deckPosition, side, screen, dockInsets)
      Values.batch(() => {
        deckPosition.hiddenSide.set(side)
        deckPosition.returnHiddenSide.set(HIDDEN_NONE)
        deckPosition.dockedCorner.set(slot.corner)
        deckPosition.tuckedTargetStoredY.set(slot.storedY)
        deckPosition.dragX.set(0)
        deckPosition.dragY.set(0)
        void deckPosition.cornerX.setSource(Values.spring(slot.x, DOCK_SPRING))
        void deckPosition.cornerY.setSource(Values.spring(slot.storedY, DOCK_SPRING))
      })
    },
    [dockInsets, screen]
  )

  const hidePip = useCallback(
    (targetDeck: 'all' | 'session' | 'share' | 'saved' = 'all') => {
      if (targetDeck === 'all' || targetDeck === 'session') {
        hideDeck(sessionPos)
      }
      if (targetDeck === 'all' || targetDeck === 'share') {
        hideDeck(pos)
      }
      if (targetDeck === 'all' || targetDeck === 'saved') {
        hideDeck(savedPos)
      }
    },
    [hideDeck, pos, savedPos, sessionPos]
  )

  // the api reaches its handlers through stable callbacks, so the context value never changes
  // and its consumers (the whole overview list among them) do not re-render on deck state
  const openSiteLatest = useStableCallback(openSite)
  const openFileLatest = useStableCallback(openFile)
  const openShareLatest = useStableCallback(openShare)
  const openFolderChild = useStableCallback((item: ShareItem, parentCardId: string) => {
    openShare(item, { parentCardId })
  })
  const openFeedEntryLatest = useStableCallback(openFeedEntry)
  const openFeedLatest = useStableCallback(openFeed)
  const openSavedLatest = useStableCallback(openSaved)
  const openScreenLatest = useStableCallback(openScreen)
  const closeFrontLatest = useStableCallback(closeFront)
  const hidePipLatest = useStableCallback(hidePip)
  const registerSessionPipLatest = useStableCallback(registerSessionPip)
  const api = useMemo<FloatingPipApi>(
    () => ({
      openSite: openSiteLatest,
      openFile: openFileLatest,
      openShare: openShareLatest,
      openFeedEntry: openFeedEntryLatest,
      openCloseReason,
      openTask,
      openFeed: openFeedLatest,
      openSaved: openSavedLatest,
      openScreen: openScreenLatest,
      closeFront: closeFrontLatest,
      hidePip: hidePipLatest,
      registerSessionPip: registerSessionPipLatest,
      registerShareStage: noop,
    }),
    [
      closeFrontLatest,
      hidePipLatest,
      openCloseReason,
      openFileLatest,
      openFeedLatest,
      openSavedLatest,
      openFeedEntryLatest,
      openScreenLatest,
      openShareLatest,
      openSiteLatest,
      openTask,
      registerSessionPipLatest,
    ]
  )

  const savedExpanded = savedDeckActive && savedExpandedIds.size > 0
  const overlayItems = useMemo(
    () => windowItemsForDeck(items, frontIndexState, shareExpanded),
    [frontIndexState, items, shareExpanded]
  )
  const savedOverlayItems = useMemo(
    () => (savedDeckActive ? windowItemsForDeck(savedItems, savedFrontIndexState, savedExpanded) : []),
    [savedDeckActive, savedExpanded, savedFrontIndexState, savedItems]
  )
  const presentedItem = items[frontIndexState]
  const presentedSavedItem = savedDeckActive ? savedItems[savedFrontIndexState] : undefined

  // keep each card's handlers stable across sibling adds/closes via FloatingDeckItem.
  const archiveCardLatest = useStableCallback(archiveCard)
  const setCardExpandedLatest = useStableCallback(setCardExpanded)
  const saveCardLatest = useStableCallback((id: string) => {
    const current = items.find((candidate) => candidate.id === id)
    const feedKey = current && feedKeyOf(current)
    if (!feedKey) return
    if (pins.has(feedKey)) {
      setFeedPinned(feedKey, false)
      return
    }
    saveFeedEntry(feedKey, feedRef.current.get(feedKey) ?? (current?.kind === 'share' ? current.entry : undefined))
    archiveCard(id, false)
  })
  const dismissSavedCardLatest = useStableCallback((id: string, _durable: boolean) => dismissSavedCard(id))
  const setSavedCardExpandedLatest = useStableCallback(setSavedCardExpanded)
  const unsaveCardLatest = useStableCallback((id: string) => {
    dismissSavedCard(id)
    setFeedPinned(id, false)
  })

  // AX-modal ONLY when a card actually COVERS the screen: an expanded share/saved
  // card or the session card focused fullscreen. A docked/fanned deck must NOT
  // hide the session behind it from VoiceOver.
  const anyExpanded = expandedCardIds.size > 0 || savedExpanded || !!sessionDescriptor?.focused
  const hiddenByScreen = Object.values(avoidances).some((avoidance) => avoidance.edge === 'hide') || feedPanelOpen
  const overlayModal = !hiddenByScreen && anyExpanded
  const isExpanded = useStableCallback(() => overlayModal)
  useEffect(() => registerPipDismiss(minimizeAllExpandedDecks, isExpanded), [isExpanded, minimizeAllExpandedDecks])
  const rankBaseZ = (deck: DeckKind) => (deckOrder.indexOf(deck) + 1) * 10000
  const shareBaseZ = expandedCardIds.size > 0 ? 40000 : rankBaseZ('share')
  const savedBaseZ = savedExpanded ? 40000 : rankBaseZ('saved')
  const backdropMotion = useMemo(() => createBackdropMotion(pos), [pos])
  const savedBackdropMotion = useMemo(() => createBackdropMotion(savedPos), [savedPos])
  const sessionRestingZ = sessionDescriptor?.focused ? 45000 : rankBaseZ('session')
  const focusSessionCard = useCallback(() => {
    raiseSession()
    collapseOtherExpandedDecks('session')
    sessionDescriptor?.onFocus()
  }, [collapseOtherExpandedDecks, raiseSession, sessionDescriptor])
  // The owning session route publishes its native swipe-back progress; the session
  // card fades with it INSIDE its own animated style (see FloatingSessionCard), not
  // in a wrapper here. A wrapping opacity layer forced offscreen compositing that
  // flattened the card's shadow, and swapping its zIndex on focus tore the card out
  // of the native view order for a frame — the maximize/minimize flicker.
  // publish coverage to the shared composer provider (which sits ABOVE this one)
  // so the composer + session content behind the teleported overlay drop out of
  // VoiceOver. The overlay itself teleports higher, so it stays reachable. This
  // is the working modal path; the sibling cards are hidden per-card inside
  // FloatingPipCard's own accessibilityViewIsModal.
  useReportPipOverlayModal(overlayModal && !openDuo)

  // a share's urls come from the live connection and the sites it exposes, so a
  // card restored at launch shows its frame at once and its content once they arrive.
  const connectionReady = connection.status === 'live' || connection.status === 'fixture'
  const sitesReady = connectionReady && sitesResult.type === 'complete'
  const shareOptionsCacheRef = useRef<{
    connection: typeof connection
    sites: typeof sites
    entries: Map<string, { item: ShareItem; options: ResolvedSharePipOptions }>
  } | null>(null)
  const shareOptions = useMemo(() => {
    const out = new Map<string, ResolvedSharePipOptions>()
    if (!connectionReady) {
      shareOptionsCacheRef.current = null
      return out
    }
    const prev = shareOptionsCacheRef.current
    const prevEntries =
      prev && prev.connection === connection && prev.sites === sites ? prev.entries : null
    const nextEntries = new Map<string, { item: ShareItem; options: ResolvedSharePipOptions }>()
    const allItems = savedDeckActive ? [...items, ...savedItems] : items
    for (const item of allItems) {
      const share = item.kind === 'share' ? item.entry.share : undefined
      if (!share || out.has(item.id)) continue
      const cached = prevEntries?.get(item.id)
      const options = cached?.item === share ? cached.options : resolveSharePipOptions({ connection, sites, item: share })
      nextEntries.set(item.id, { item: share, options })
      out.set(item.id, options)
    }
    shareOptionsCacheRef.current = { connection, sites, entries: nextEntries }
    return out
  }, [connection, connectionReady, items, savedDeckActive, savedItems, sites])
  // cards and the action band only branch on single vs multi-card deck, so
  // capping the prop at 2 avoids re-rendering surviving cards and rebuilding
  // band motion bindings on every close in a deeper stack.
  const deckStackCount = items.length > 1 ? 2 : 1
  const savedDeckStackCount = savedItems.length > 1 ? 2 : 1

  return (
    <PipAvoidanceContext.Provider value={setAvoidance}>
    <FloatingPipContext.Provider value={api}>
    <PipCardFaceContext.Provider value={cardFace}>
      <FeedMirror feedRef={feedRef} onSavedEntriesChange={syncSavedItems} />
      {children}
      {items.length > 0 || savedDeckActive || sessionDescriptor || trashOverlay.active ? (
        <Portal hostName="team-machine-pip" name="team-machine-floating-pip">
          {/* one stable child under the root teleport host: native reparenting does
              not honor React child re-ordering reliably enough for card promotion, so
              a plain layer owns card stacking instead. */}
          <PipDeckHiddenContext.Provider value={hiddenByScreen}>
          {/* a tucked card's body sits past the window edge; the layer clips it so
              only its peek shows. hidden keeps every card mounted, so the decks
              come back as they were. */}
          <div className="tm-pip-deck-layer" data-hidden={hiddenByScreen || undefined}>
            {/* keep the backdrop mounted while the next card takes over. */}
            {items.length > 0 && !openDuo ? (
              <div
                className="tm-pip-backdrop"
                style={{ zIndex: shareBaseZ - 100 }}
                motion={backdropMotion}
              />
            ) : null}
            {savedDeckActive && !openDuo ? (
              <div
                className="tm-pip-backdrop"
                style={{ zIndex: savedBaseZ - 100 }}
                motion={savedBackdropMotion}
              />
            ) : null}
            {/* the session terminal/chat card is its own one-card deck (stackCount 1),
                so its band drag never cycles. which deck covers the other is decided by
                restingZ (last presented wins), not by this child order. */}
            {sessionDescriptor ? (
              <FloatingSessionCard
                key={SESSION_PIP_ID}
                openCloseReason={openCloseReason}
                sessionId={sessionDescriptor.sessionId}
                surface={sessionDescriptor.surface}
                focused={sessionDescriptor.focused}
                onClose={sessionDescriptor.onClose}
                onCollapse={sessionDescriptor.onCollapse}
                onFocus={focusSessionCard}
                onInteract={raiseSession}
                screen={screen}
                dockInsets={dockInsets}
                pos={sessionPos}
                stackIndex={0}
                stackCount={1}
                stackDepth={0}
                stackActive
                onStackActivate={noop}
                stackKey={SESSION_PIP_ID_KEY}
                onArchive={noop}
                // the session deck holds exactly one card, so the row never pages
                // and nothing ever arrives at it from a handoff. The card reads
                // these anyway (they are part of the shared slot); zeros keep its
                // arrival effect inert, which is what the one-card deck wants.
                arrival={0}
                arrivalExpanded={false}
                onPage={noop}
                restingZ={sessionRestingZ}
              />
            ) : null}
            {overlayItems.map(({ item, step }) => {
              const feedKey = feedKeyOf(item)
              const isArriving = item.key === arrival?.key
              return (
                <FloatingDeckItem
                  key={item.key}
                  item={item}
                  screen={screen}
                  dockInsets={dockInsets}
                  beside={beside}
                  pos={pos}
                  stackCount={deckStackCount}
                  step={step}
                  onInteract={raiseShares}
                  baseZ={shareBaseZ}
                  minimizeTrigger={shareMinimizeTrigger}
                  arrival={isArriving ? arrival.nonce : 0}
                  arrivalExpanded={isArriving && arrival.expanded}
                  onPage={pageDeck}
                  onArchiveCard={archiveCardLatest}
                  onExpandedChangeCard={setCardExpandedLatest}
                  onSaveCard={saveCardLatest}
                  onCloseAll={items.length > 1 ? closeAll : undefined}
                  onPrevious={items.length > 1 ? stepDeck : undefined}
                  setPresentedActions={setDeckActions}
                  deckExpanded={shareExpanded}
                  hasFeedKey={!!feedKey}
                  saved={!!feedKey && pins.has(feedKey)}
                  shareOption={item.kind === 'share' ? shareOptions.get(item.id) : undefined}
                  sitesReady={item.kind === 'share' && shareFloatingSurface(item.entry.share) === 'web' && sitesReady}
                  openTask={openTask}
                  openFolderChild={openFolderChild}
                />
              )
            })}
            {presentedItem && expandedCardIds.has(presentedItem.id) && deckActions ? (
              <FloatingDeckBand
                screen={screen}
                dockInsets={dockInsets}
                beside={beside}
                pos={pos}
                stackKey={presentedItem.key}
                stackCount={deckStackCount}
                actions={deckActions}
                onPage={pageDeck}
                onArchive={archiveCard}
                onClearAll={items.length > 1 ? closeAll : undefined}
                onRestoreLast={canRestoreClosed ? restoreLastClosed : undefined}
                cardId={presentedItem.id}
              />
            ) : null}
            {savedOverlayItems.map(({ item, step }) => {
              const feedKey = feedKeyOf(item)
              const isArriving = item.key === savedArrival?.key
              return (
                <FloatingDeckItem
                  key={item.key}
                  item={item}
                  screen={screen}
                  dockInsets={dockInsets}
                  beside={savedBeside}
                  pos={savedPos}
                  stackCount={savedDeckStackCount}
                  step={step}
                  onInteract={raiseSaved}
                  baseZ={savedBaseZ}
                  expandTrigger={savedExpandTrigger}
                  minimizeTrigger={savedMinimizeTrigger}
                  arrival={isArriving ? savedArrival.nonce : 0}
                  arrivalExpanded={isArriving && savedArrival.expanded}
                  onPage={pageSavedDeck}
                  onArchiveCard={dismissSavedCardLatest}
                  onExpandedChangeCard={setSavedCardExpandedLatest}
                  onSaveCard={unsaveCardLatest}
                  onCloseAll={savedItems.length > 1 ? clearAllSavedCards : undefined}
                  onPrevious={savedItems.length > 1 ? stepSavedDeck : undefined}
                  setPresentedActions={setSavedDeckActions}
                  deckExpanded={savedExpanded}
                  hasFeedKey={!!feedKey}
                  saved
                  shareOption={item.kind === 'share' ? shareOptions.get(item.id) : undefined}
                  sitesReady={item.kind === 'share' && shareFloatingSurface(item.entry.share) === 'web' && sitesReady}
                  openTask={openTask}
                  openFolderChild={openFolderChild}
                />
              )
            })}
            {presentedSavedItem && savedExpandedIds.has(presentedSavedItem.id) && savedDeckActions ? (
              <FloatingDeckBand
                screen={screen}
                dockInsets={dockInsets}
                beside={savedBeside}
                pos={savedPos}
                stackKey={presentedSavedItem.key}
                stackCount={savedDeckStackCount}
                actions={savedDeckActions}
                onPage={pageSavedDeck}
                onArchive={dismissSavedCardLatest}
                onClearAll={savedItems.length > 1 ? clearAllSavedCards : undefined}
                cardId={presentedSavedItem.id}
              />
            ) : null}
          </div>
          </PipDeckHiddenContext.Provider>
        </Portal>
      ) : null}
      {trashOverlay.active ? (
        <Portal hostName="team-machine-pip-trash" name="team-machine-pip-trash-overlay">
          {trashOverlay.overlay}
        </Portal>
      ) : null}
    </PipCardFaceContext.Provider>
    </FloatingPipContext.Provider>
    </PipAvoidanceContext.Provider>
  )
}

const closeReasonContent = style(column, fill, {
  padding: 'var(--c-space-5)',
  gap: 'var(--c-space-2)',
})
const closeReasonHeading = style(textSize[4], { fontWeight: '600' })
const closeReasonRecipients = style(textSize[3], { color: 'var(--color10)' })

const CloseReasonCard = memo(function CloseReasonCard({ reason, onClose, ...stack }: {
  reason: PipCloseReason
} & FloatingPipStackProps) {
  const send = useCallback(async (text: string) => {
    await reason.send(text)
    onClose()
  }, [onClose, reason])

  return (
    <FloatingPipCard
      {...stack}
      onClose={onClose}
      compactTitle="Close reason"
      bandTitle={{ title: 'Close reason', subtitle: `To ${reason.recipients}` }}
      bandReply={send}
      bandReplyOnly
    >
      {() => (
        <div {...closeReasonContent}>
          <span {...closeReasonHeading}>Ended {reason.sessions}</span>
          <span {...closeReasonRecipients}>To {reason.recipients} on their next wake</span>
        </div>
      )}
    </FloatingPipCard>
  )
})

// the edge the deck is docked on, read only while its open card sits beside the app.
function useCardSide(pos: FloatingPipStackPosition, enabled: boolean): CardSide | undefined {
  const subscribe = useCallback(
    (listener: () => void) => (enabled ? pos.dockedCorner.subscribe(listener) : noop),
    [enabled, pos],
  )
  const left = useSyncExternalStore(subscribe, () => isLeftCorner(pos.dockedCorner.get()))
  return enabled ? (left ? 'left' : 'right') : undefined
}

function createBackdropMotion(pos: FloatingPipStackPosition) {
  const { clamp, derive, min, multiply, subtract } = Values
  const { archiveKey, archiveProgress, droppedKey, frontEnter, frontMorph, order, pullY, trashFade } = pos
  const hasCard = derive(() => {
    const dropped = droppedKey.get()
    return Number(order.get().some((key) => key !== dropped))
  })
  const lastCard = derive(() => Number(order.get().length === 1))
  const closingLast = derive(() => {
    const keys = order.get()
    return Number(keys.length === 1 && keys[0] === archiveKey.get())
  })
  const expanded = subtract(1, clamp(frontMorph, 0, 1))
  const entry = subtract(1, multiply(lastCard, subtract(1, clamp(frontEnter, 0, 1))))
  const pull = pipPullProgress(subtract(pullY, PULL_DETACH_DISTANCE))
  const closingFade = subtract(1, multiply(closingLast, archiveProgress))
  const pullFade = multiply(subtract(1, multiply(0.7, pull)), subtract(1, trashFade))
  return {
    opacity: multiply(multiply(hasCard, multiply(0.7, min(expanded, entry))), multiply(closingFade, pullFade)),
  }
}

function commitPipRow(pos: FloatingPipStackPosition, items: readonly FloatingPipItem[], frontIndex: number, tileEntry = false) {
  const keys = items.map((item) => item.key)
  const previousOrder = pos.order.get()
  const previousIndex = pos.frontIndex.get()
  const previousFront = previousOrder[previousIndex]
  const changedFront = previousFront !== keys[frontIndex]
  const leaving = pos.archiveKey.get()
  const paging = pos.pageX.get() !== 0
  const dropped = pos.droppedKey.get()
  const returnedToPeek = dropped !== NO_ARCHIVE_KEY && keys.length > 1 &&
    keys[(frontIndex + 1) % keys.length] === dropped
  const swapReturningPeek = paging && returnedToPeek && leaving === dropped
  Values.batch(() => {
    if (tileEntry || changedFront) {
      const dockCards = tileEntry && changedFront && previousFront !== undefined ? [previousFront] : []
      if (dockCards.length && previousOrder.length > 1) dockCards.push(previousOrder[(previousIndex + 1) % previousOrder.length]!)
      pos.entryDockCards.set(dockCards)
    }
    if (swapReturningPeek) pos.returningPeekBlend.set(0)
    pos.order.set(keys)
    pos.frontIndex.set(frontIndex)
    if (leaving !== NO_ARCHIVE_KEY && (leaving !== keys[frontIndex] || (paging && keys.length < 2))) {
      resetPipRowMotion(pos)
    }
  })
  if (swapReturningPeek) {
    // exchange preview and live glass without drawing both fully opaque.
    void pos.returningPeekBlend.setSource(ease(1, RETURNING_PEEK_HANDOFF_MS)).then((finished) => {
      if (finished && pos.droppedKey.get() === dropped) pos.droppedKey.set(NO_ARCHIVE_KEY)
    })
  }
  if (dropped === NO_ARCHIVE_KEY || returnedToPeek) return
  // release the outgoing card after the new stacking order has painted.
  const frame = requestAnimationFrame(() => {
    if (pos.archiveKey.get() === NO_ARCHIVE_KEY) pos.droppedKey.set(NO_ARCHIVE_KEY)
  })
  return () => cancelAnimationFrame(frame)
}

function windowItemsForDeck(deckItems: readonly FloatingPipItem[], presentedIndex: number, expanded: boolean) {
  const count = deckItems.length
  if (count === 0) return []
  const window: { item: FloatingPipItem; step: number }[] = []
  const seen = new Set<number>()
  // keep the next peek ready for a close; expanded cards can also swipe back.
  const steps = expanded ? [0, 1, -1, 2] : [0, 1, 2]
  for (const step of steps) {
    const index = ((presentedIndex + step) % count + count) % count
    if (seen.has(index)) continue
    seen.add(index)
    const item = deckItems[index]
    if (item) window.push({ item, step })
  }
  deckItems.forEach((item, index) => {
    if (item.kind === 'screen' && !seen.has(index)) {
      window.push({ item, step: MAX_VISIBLE_STACK_DEPTH + 1 })
    }
  })
  // the card's depth controls paint order; keep mounted cards in key order.
  return window.sort((a, b) => a.item.key - b.item.key)
}

// per-card memo wrapper keeps each card's archive/close/expand/save closures
// referentially stable when sibling cards are added to or closed from the deck.
const FloatingDeckItem = memo(function FloatingDeckItem({
  item,
  screen,
  dockInsets,
  beside,
  pos,
  stackCount,
  step,
  onInteract,
  baseZ,
  expandTrigger,
  minimizeTrigger,
  arrival,
  arrivalExpanded,
  onPage,
  onArchiveCard,
  onExpandedChangeCard,
  onSaveCard,
  onCloseAll,
  onPrevious,
  setPresentedActions,
  deckExpanded,
  hasFeedKey,
  saved,
  shareOption,
  sitesReady,
  openTask,
  openFolderChild,
}: {
  item: FloatingPipItem
  screen: FloatingDeckSlot['screen']
  dockInsets: FloatingDeckSlot['dockInsets']
  beside?: CardSide
  pos: FloatingPipStackPosition
  stackCount: number
  step: number
  onInteract: () => void
  baseZ: number
  expandTrigger?: number
  minimizeTrigger: number
  arrival: number
  arrivalExpanded: boolean
  onPage: (direction: 1 | -1) => void
  onArchiveCard: (id: string, durable: boolean) => void
  onExpandedChangeCard: (id: string, expanded: boolean) => void
  onSaveCard: (id: string) => void
  onCloseAll?: () => void
  onPrevious?: () => void
  setPresentedActions: FloatingDeckSlot['setPresentedActions']
  deckExpanded: boolean
  hasFeedKey: boolean
  saved: boolean
  shareOption?: ResolvedSharePipOptions
  sitesReady: boolean
  openTask: (taskId: string, parentCardId?: string) => void
  openFolderChild: (item: ShareItem, parentCardId: string) => void
}) {
  const id = item.id
  const onArchive = useCallback(() => onArchiveCard(id, true), [id, onArchiveCard])
  const onClose = useCallback(() => onArchiveCard(id, false), [id, onArchiveCard])
  const onExpandedChange = useCallback((expanded: boolean) => onExpandedChangeCard(id, expanded), [id, onExpandedChangeCard])
  const onSave = useCallback(() => onSaveCard(id), [id, onSaveCard])
  const cardProps: FloatingPipStackProps = {
    screen,
    dockInsets,
    beside,
    pos,
    stackCount,
    stackDepth: Math.abs(step),
    stackActive: step === 0,
    onStackActivate: noop,
    onInteract,
    // in a three-card deck the previous card is also the rear peek during clear.
    // preload it as a neighbor, but paint it below the advancing next card.
    baseZ: step === -1 ? baseZ - 1 : baseZ,
    expandTrigger,
    minimizeTrigger,
    stackKey: item.key,
    arrival,
    arrivalExpanded,
    onPage,
    onArchive,
    onClose,
    onCloseAll,
    onPrevious,
    setPresentedActions,
    deckExpanded,
    origin: item.origin,
    initiallyMinimized: item.initiallyMinimized,
    onExpandedChange,
    onSave: hasFeedKey ? onSave : undefined,
    saved,
  }
  if (item.kind === 'site') {
    return (
      <FloatingWebCard
        site={item.site}
        proxyUrl={item.proxyUrl}
        owningSessionId={item.site.sessionId.trim() || undefined}
        {...cardProps}
      />
    )
  }
  if (item.kind === 'file') {
    return <FloatingFileCard file={item.file} projectName={item.projectName} {...cardProps} />
  }
  if (item.kind === 'close-reason') {
    return <CloseReasonCard reason={item.reason} {...cardProps} />
  }
  if (item.kind === 'screen') {
    return <FloatingScreenCard host={item.host} {...cardProps} />
  }
  if (item.kind === 'task') {
    return <FloatingTaskCard taskId={item.taskId} cardId={item.id} onOpenTask={openTask} {...cardProps} />
  }
  return <LiveFeedCard item={item} shareOption={shareOption} sitesReady={sitesReady} openFolderChild={openFolderChild} {...cardProps} />
})

function feedDeckItem(entry: FeedEntry, options: FloatingPipOpenOptions | undefined, key: number): Extract<FloatingPipItem, { kind: 'share' }> {
  return {
    key,
    id: entry.key,
    kind: 'share',
    entry,
    origin: options?.origin,
    initiallyMinimized: options?.presentation === 'minimized',
  }
}

// the deck a relaunch left, as live cards: the presented one covers the screen
// again if it did, the rest wait docked behind it.
function restoreDeck(): { items: FloatingPipItem[]; front: number; nextKey: number } {
  const saved = savedDeck.get()
  const cards: SavedDeckCard[] = []
  let front = 0
  for (const stored of saved.cards) {
    const card = restoreSavedDeckCard(stored)
    if (!card || cards.some((each) => each.id === card.id)) continue
    if ((stored as { id: string }).id === saved.front) front = cards.length
    cards.push(card)
  }
  const items = cards.map((card, index): FloatingPipItem => {
    if (card.kind === 'task') return card
    return { ...card, initiallyMinimized: !(saved.expanded && index === front) }
  })
  const nextKey = cards.reduce((max, card) => Math.max(max, card.key + 1), 0)
  return { items, front, nextKey }
}

// subscribes to the feed without making FloatingPipProvider a subscriber.
// insertion effect runs before the bridge's effects and before a tap can
// read the map.
function FeedMirror({
  feedRef,
  onSavedEntriesChange,
}: {
  feedRef: RefObject<Map<string, FeedEntry>>
  onSavedEntriesChange: (entries: readonly FeedEntry[], loaded: boolean) => void
}) {
  const { entries, loaded } = useFeedState(true)
  useInsertionEffect(() => {
    const map = feedRef.current
    map.clear()
    for (const entry of entries) map.set(entry.key, entry)
  }, [entries, feedRef])
  useEffect(() => {
    onSavedEntriesChange(feedSaved(entries), loaded)
  }, [entries, loaded, onSavedEntriesChange])
  return null
}

const LiveFeedCard = memo(function LiveFeedCard({
  item,
  shareOption,
  sitesReady,
  openFolderChild,
  ...cardProps
}: {
  item: Extract<FloatingPipItem, { kind: 'share' }>
  shareOption?: ResolvedSharePipOptions
  sitesReady: boolean
  openFolderChild: (item: ShareItem, parentCardId: string) => void
} & FloatingPipStackProps) {
  const entry = useFeedEntry(item.id) ?? item.entry
  const share = item.entry.share ?? entry.share
  const surface = shareFloatingSurface(share)
  const caption = useMemo(() => feedShareCaption(entry, share, surface), [entry, share, surface])
  const webSite = useMemo(
    () => (share && surface === 'web' ? shareOption?.site ?? siteForShareUrl(share) : undefined),
    [share, shareOption?.site, surface]
  )
  if (!share || !surface) return <FloatingFeedCard entry={entry} {...cardProps} />
  if (surface === 'web' && webSite) {
    return (
      <FloatingWebCard
        site={webSite}
        proxyUrl={shareOption?.proxyUrl}
        resolving={!sitesReady}
        owningSessionId={share.sessionId?.trim() || webSite.sessionId.trim() || undefined}
        sharedAtMs={share.createdAtMs}
        inboxQuestionId={share.inboxQuestionId}
        caption={caption}
        {...cardProps}
      />
    )
  }
  if (surface === 'folder') {
    return <FloatingShareFolderCard item={share} cardId={item.id} onOpenChild={openFolderChild} caption={caption} {...cardProps} />
  }
  return <FloatingShareFileCard item={share} viewUrl={shareOption?.viewUrl} resolving={!shareOption} caption={caption} {...cardProps} />
})

function feedKeyOf(item: FloatingPipItem): string | undefined {
  return item.kind === 'share' ? item.id : undefined
}

export function useFloatingPip(): FloatingPipApi {
  const ctx = useContext(FloatingPipContext)
  if (!ctx) throw new Error('useFloatingPip must be used within a <FloatingPipProvider>')
  return ctx
}

// bottom controls declare their height above the safe area while visible, and
// whether they rise with the keyboard.
export function usePipBottomAvoidance(height: number, active: boolean, { includeSafeArea = true, ridesKeyboard = false } = {}) {
  const avoidance = useMemo<PipAvoidance | null>(
    () => active ? { edge: 'bottom', height, includeSafeArea, ridesKeyboard } : null,
    [active, height, includeSafeArea, ridesKeyboard],
  )
  useRegisterPipAvoidance(avoidance)
}

export function usePipTopAvoidance(height: number, active: boolean, left = -Infinity, right = Infinity) {
  const avoidance = useMemo<PipAvoidance | null>(() => active ? { edge: 'top', height, left, right } : null, [active, height, left, right])
  useRegisterPipAvoidance(avoidance)
}

// height is measured from the window bottom and includes the safe area.
export function usePipSheetAvoidance(height: number, active: boolean) {
  const avoidance = useMemo<PipAvoidance | null>(() => active ? { edge: 'sheet', height } : null, [active, height])
  useRegisterPipAvoidance(avoidance)
}

// how many buttons the page keeps in the Duo's side column
export function usePipRailAvoidance(buttons: number, active: boolean) {
  const avoidance = useMemo<PipAvoidance | null>(() => active ? { edge: 'rail', buttons } : null, [active, buttons])
  useRegisterPipAvoidance(avoidance)
}

const HIDDEN_AVOIDANCE = { edge: 'hide' } as const

export function usePipHidden(active: boolean) {
  useRegisterPipAvoidance(active ? HIDDEN_AVOIDANCE : null)
}

export function usePipLeftAvoidance(width: number, active: boolean) {
  const avoidance = useMemo<PipAvoidance | null>(() => active ? { edge: 'left', width } : null, [active, width])
  useRegisterPipAvoidance(avoidance)
}

export function usePipRegionAvoidance(rect: Rect, active: boolean) {
  const { x, y, w, h } = rect
  const avoidance = useMemo<PipAvoidance | null>(() => active && w > 0 && h > 0
    ? { edge: 'region', rect: { x, y, w, h } }
    : null, [active, h, w, x, y])
  useRegisterPipAvoidance(avoidance)
}

function useRegisterPipAvoidance(avoidance: PipAvoidance | null) {
  const setAvoidance = useContext(PipAvoidanceContext)
  const id = useId()
  if (!setAvoidance) throw new Error('PiP avoidance requires FloatingPipProvider')
  useLayoutEffect(() => setAvoidance(id, avoidance), [avoidance, id, setAvoidance])
  useLayoutEffect(() => () => setAvoidance(id, null), [id, setAvoidance])
}

