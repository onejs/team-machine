import { Values, useValue } from 'one/values'
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef } from 'react'
import { type PipTrashController } from './PipTrashOverlay.native'
import { uiState, type UiState } from './uiState'
import {
  DOCK_SPRING,
  MINI_H,
  MINI_MARGIN,
  MINI_W,
  NO_ARCHIVE_KEY,
  computeTuckedSlotTarget,
  type FloatingPipPeerPosition,
  type FloatingPipStackPosition,
} from './floatingPipStack'
import {
  HIDDEN_LEFT,
  HIDDEN_NONE,
  HIDDEN_RIGHT,
  type Corner,
  type HiddenSide,
  type Insets,
  type Screen,
  bottomDockLift,
  cornerOrigin,
} from './floatingCardGeometry'

// the deck's dock corner persists across app launches (same secure-store lane as
// overviewSortPref — this app has no AsyncStorage). in-memory cache is the session
// source of truth; hydrated once at provider mount, written through on change.
// each deck keeps its own corner, because the two decks are now independently
// draggable and a shared corner would silently move one when you moved the other.
// where each deck rests and whether it is tucked off an edge, kept across
// launches (specs/mobile-ui-state.md). new decks rest on the right just above
// the composer, where a thumb reaches them.
type DeckPlacement = { corner: Corner; hidden: HiddenSide }
const DOCK_CORNERS: readonly Corner[] = ['tl', 'ml', 'bl', 'tr', 'mr', 'br']
const HIDDEN_SIDES: readonly HiddenSide[] = [HIDDEN_LEFT, HIDDEN_NONE, HIDDEN_RIGHT]
const isDeckPlacement = (stored: unknown): stored is DeckPlacement =>
  !!stored &&
  typeof stored === 'object' &&
  DOCK_CORNERS.includes((stored as DeckPlacement).corner) &&
  HIDDEN_SIDES.includes((stored as DeckPlacement).hidden)
export const sharePlacement = uiState<DeckPlacement>('pipDeck.share', { corner: 'br', hidden: HIDDEN_NONE }, isDeckPlacement)
export const savedPlacement = uiState<DeckPlacement>('pipDeck.savedDeck', { corner: 'tr', hidden: HIDDEN_NONE }, isDeckPlacement)
export const sessionPlacement = uiState<DeckPlacement>('pipDeck.session', { corner: 'br', hidden: HIDDEN_NONE }, isDeckPlacement)

export type DeckKind = 'share' | 'saved' | 'session'

export function useDeckCore(placement: UiState<DeckPlacement>, active: boolean) {
  const initialPlacement = placement.get()
  const initialCorner = initialPlacement.corner
  const initialOrigin = { x: -1000, y: -1000 }
  const isHydrated = useValue(0)
  const cornerX = useValue(initialOrigin.x)
  const cornerY = useValue(initialOrigin.y)
  const dragX = useValue(0)
  const dragY = useValue(0)
  const hiddenSide = useValue<HiddenSide>(initialPlacement.hidden)
  const returnHiddenSide = useValue<HiddenSide>(HIDDEN_NONE)
  const dockedCorner = useValue<Corner>(initialCorner)
  const activeVal = useValue(active ? 1 : 0)
  const tuckedTargetStoredY = useValue(-1000)
  // the provider publishes the presented index with the row's other motion values.
  const frontIndex = useValue(0)
  const order = useValue<number[]>([])
  const frontMorph = useValue(1)
  const frontEnter = useValue(1)
  const entryDockCards = useValue<number[]>([])
  const pageX = useValue(0)
  const pageY = useValue(0)
  const pullY = useValue(0)
  const pullX = useValue(0)
  const archiveProgress = useValue(0)
  const closeProgress = useValue(0)
  const archiveKey = useValue(NO_ARCHIVE_KEY)
  const droppedKey = useValue(NO_ARCHIVE_KEY)
  const returningPeekBlend = useValue(0)
  const trashFade = useValue(0)

  useLayoutEffect(() => {
    activeVal.set(active ? 1 : 0)
  }, [active, activeVal])

  const peer = useMemo<FloatingPipPeerPosition>(
    () => ({
      active: activeVal,
      isHydrated,
      hiddenSide,
      dockedCorner,
      tuckedTargetStoredY,
    }),
    [activeVal, isHydrated, hiddenSide, dockedCorner, tuckedTargetStoredY]
  )

  return {
    isHydrated,
    cornerX,
    cornerY,
    dragX,
    dragY,
    hiddenSide,
    returnHiddenSide,
    dockedCorner,
    activeVal,
    tuckedTargetStoredY,
    frontIndex,
    order,
    frontMorph,
    frontEnter,
    entryDockCards,
    pageX,
    pageY,
    pullY,
    pullX,
    archiveProgress,
    closeProgress,
    archiveKey,
    droppedKey,
    returningPeekBlend,
    trashFade,
    peer,
  }
}

type DeckCore = ReturnType<typeof useDeckCore>

// One deck's shared docked position: a drag on its front card moves every card in
// THAT deck, and each card layers its own fan offset on top.
export function useDeckPosition({
  core,
  placement,
  active,
  screen,
  dockInsets,
  composerLift,
  peers,
  trash,
}: {
  core: DeckCore
  placement: UiState<DeckPlacement>
  active: boolean
  screen: Screen
  dockInsets: Insets
  composerLift: FloatingPipStackPosition['composerLift']
  peers: readonly FloatingPipPeerPosition[]
  trash?: PipTrashController
}): FloatingPipStackPosition {
  const {
    isHydrated,
    cornerX,
    cornerY,
    dragX,
    dragY,
    hiddenSide,
    returnHiddenSide,
    dockedCorner,
    activeVal,
    tuckedTargetStoredY,
    frontIndex,
    order,
    frontMorph,
    frontEnter,
    entryDockCards,
    pageX,
    pageY,
    pullY,
    pullX,
    archiveProgress,
    closeProgress,
    archiveKey,
    droppedKey,
    returningPeekBlend,
    trashFade,
  } = core

  // place the deck at its saved corner and tuck the first time it has a card;
  // reset when it empties so the next open starts at its default placement.
  const seededRef = useRef(false)
  useEffect(() => {
    if (!active) {
      // a deck that emptied forgets transient tuck.
      if (seededRef.current) placement.set({ corner: placement.get().corner, hidden: HIDDEN_NONE })
      seededRef.current = false
      isHydrated.set(0)
      hiddenSide.set(HIDDEN_NONE)
      returnHiddenSide.set(HIDDEN_NONE)
      tuckedTargetStoredY.set(-1000)
      dragX.set(0)
      dragY.set(0)
      // the deck emptied: the next card to arrive is the presented one again.
      frontIndex.set(0)
      order.set([])
      frontMorph.set(1)
      frontEnter.set(1)
      pageX.set(0)
      pageY.set(0)
      pullY.set(0)
      pullX.set(0)
      archiveProgress.set(0)
      closeProgress.set(0)
      archiveKey.set(NO_ARCHIVE_KEY)
      droppedKey.set(NO_ARCHIVE_KEY)
      returningPeekBlend.set(0)
      trashFade.set(0)
      return
    }
    if (seededRef.current || screen.w <= 0 || screen.h <= 0) return
    seededRef.current = true
    activeVal.set(1)
    const { corner, hidden } = placement.get()
    const lifts = composerLift.get()
    const origin = cornerOrigin(corner, screen, dockInsets, MINI_W, MINI_H, MINI_MARGIN, bottomDockLift(corner, lifts.left, lifts.right))
    if (hidden === HIDDEN_NONE) {
      cornerX.set(origin.x)
      cornerY.set(origin.y)
      dockedCorner.set(corner)
      hiddenSide.set(HIDDEN_NONE)
      returnHiddenSide.set(HIDDEN_NONE)
      tuckedTargetStoredY.set(-1000)
    } else {
      const slot = computeTuckedSlotTarget({ peers, composerLift, dockedCorner, cornerY }, hidden, screen, dockInsets, origin.y)
      cornerX.set(slot.x)
      cornerY.set(slot.storedY)
      dockedCorner.set(slot.corner)
      hiddenSide.set(hidden)
      returnHiddenSide.set(HIDDEN_NONE)
      tuckedTargetStoredY.set(slot.storedY)
    }
    isHydrated.set(1)
  }, [active, activeVal, archiveKey, archiveProgress, closeProgress, composerLift, cornerX, cornerY, dockInsets, dockedCorner, dragX, dragY, droppedKey, frontEnter, frontIndex, frontMorph, hiddenSide, isHydrated, order, pageX, pageY, peers, placement, pullX, pullY, returningPeekBlend, returnHiddenSide, screen, trashFade, tuckedTargetStoredY])

  // a fold or rotation changes the window while the deck stays mounted. keep
  // the chosen corner (and any edge tuck) in the new window's coordinates.
  const previousDockGeometry = useRef({ screen, dockInsets })
  useLayoutEffect(() => {
    const previous = previousDockGeometry.current
    previousDockGeometry.current = { screen, dockInsets }
    if (previous.screen === screen && previous.dockInsets === dockInsets) return
    if (!active || !seededRef.current) return
    const corner = dockedCorner.get()
    const lifts = composerLift.get()
    const origin = cornerOrigin(corner, screen, dockInsets, MINI_W, MINI_H, MINI_MARGIN, bottomDockLift(corner, lifts.left, lifts.right))
    const side = hiddenSide.get()
    dragX.set(0)
    dragY.set(0)
    if (side === HIDDEN_NONE) {
      void cornerX.setSource(Values.spring(origin.x, DOCK_SPRING))
      void cornerY.setSource(Values.spring(origin.y, DOCK_SPRING))
      return
    }
    const slot = computeTuckedSlotTarget({ peers, composerLift, dockedCorner, cornerY }, side, screen, dockInsets, origin.y)
    dockedCorner.set(slot.corner)
    tuckedTargetStoredY.set(slot.storedY)
    void cornerX.setSource(Values.spring(slot.x, DOCK_SPRING))
    void cornerY.setSource(Values.spring(slot.storedY, DOCK_SPRING))
  }, [active, screen, dockInsets, cornerX, cornerY, dockedCorner, dragX, dragY, hiddenSide, composerLift, peers, tuckedTargetStoredY])

  // write the placement through whenever a drag re-docks or tucks this deck.
  //
  // the reaction calls into JS with NO arguments on purpose. Passing the corner
  // crossed the worklet boundary with a string, which is converted through the
  // worklets proxy (toOptimizedObject -> utf8(String)); that conversion is where
  // the TestFlight crash landed, with a garbage string cell. The JS side reads
  // the shared value itself instead, so no runtime object is shared at all.
  const persistPlacement = useCallback(() => {
    if (!seededRef.current) return
    const currentHidden = hiddenSide.get()
    const persistedHidden = currentHidden !== HIDDEN_NONE ? currentHidden : returnHiddenSide.get()
    placement.set({ corner: dockedCorner.get(), hidden: persistedHidden })
  }, [placement, dockedCorner, hiddenSide, returnHiddenSide])
  useEffect(() => {
    const placed = Values.derive(() => `${dockedCorner.get()}:${hiddenSide.get()}:${returnHiddenSide.get()}`)
    let previous = placed.get()
    return placed.subscribe(() => {
      const next = placed.get()
      if (next === previous) return
      previous = next
      persistPlacement()
    })
  }, [dockedCorner, hiddenSide, persistPlacement, returnHiddenSide])

  return useMemo<FloatingPipStackPosition>(
    () => ({
      cornerX,
      cornerY,
      dragX,
      dragY,
      hiddenSide,
      returnHiddenSide,
      dockedCorner,
      composerLift,
      active: activeVal,
      tuckedTargetStoredY,
      peers,
      frontIndex,
      order,
      frontMorph,
      frontEnter,
      entryDockCards,
      pageX,
      pageY,
      pullY,
      pullX,
      archiveProgress,
      closeProgress,
      archiveKey,
      droppedKey,
      returningPeekBlend,
      trashFade,
      isHydrated,
      trash,
    }),
    [
      activeVal,
      cornerX,
      cornerY,
      dragX,
      dragY,
      hiddenSide,
      returnHiddenSide,
      dockedCorner,
      composerLift,
      tuckedTargetStoredY,
      peers,
      frontIndex,
      order,
      frontMorph,
      frontEnter,
      entryDockCards,
      pageX,
      pageY,
      pullY,
      pullX,
      archiveProgress,
      closeProgress,
      archiveKey,
      droppedKey,
      returningPeekBlend,
      trashFade,
      isHydrated,
      trash,
    ]
  )
}
