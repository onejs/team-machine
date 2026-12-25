// constants and types for the unified floating PiP stack.
import type { One, Value } from 'one'
import type { useGesture } from 'one/gestures'
import type { Dispatch, SetStateAction } from 'react'
import type { PipCloseReason } from './mobile/sessionCloseReason'
import type { PipTrashController } from './PipTrashOverlay.native'
import { playbackTime } from './textUtils'
import {
  bottomDockLift,
  expandedFrame,
  hiddenSlotOrigin,
  tuckedCornerForY,
  type Corner,
  type HiddenSide,
  type Insets,
  type Rect,
  type Screen,
} from './floatingCardGeometry'

export const EXP_MARGIN = 12
const COVER_MARGIN = 6
// the expanded deck's actions are a glass sheet tucked under
// the card, the card's width, with flat cells edge to edge. two rows of
// labeled cells; one thin row of icons in a window too short for them, a phone on its side.
const COMPACT_MAX_HEIGHT = 500
export const DECK_ACTION_CELL_H = 50
export const DECK_ACTION_COMPACT_H = 44
// the sheet's rounded bottom corners eat into the last row, so the sheet runs a
// little past the buttons to keep that row reading as tall as the first.
const DECK_SHEET_FOOT = 6
export const DECK_ACTIONS_H = DECK_ACTION_CELL_H + DECK_SHEET_FOOT
// the outer glass rounds about 15% less than the card.
export const DECK_SHEET_RADIUS = 27
export function pipDeckHost(stackKey: number, part: 'actions' | 'reply') {
  return `pip-deck-${stackKey}-${part}`
}
export function deckActionsCompact(screen: Screen) {
  return screen.w > screen.h && screen.h < COMPACT_MAX_HEIGHT
}
export function deckActionsHeight(screen: Screen) {
  return deckActionsCompact(screen) ? DECK_ACTION_COMPACT_H : DECK_ACTION_CELL_H
}
export function deckSheetFoot(screen: Screen) {
  return deckActionsCompact(screen) ? 0 : DECK_SHEET_FOOT
}
// the actions stay a thumb's reach above the screen's bottom edge, and at least
// a small gap above a bottom safe area that already rises past that.
const EXP_BAND_BOTTOM_REACH = 64
const EXP_BAND_BOTTOM_GAP = 8
// the reply composer's side inset from the screen edge: the card's own margin
// plus the even inset inside the card on left, right, and bottom.
export const DECK_COMPOSER_CARD_INSET = 12
export const DECK_COMPOSER_SIDE_INSET = EXP_MARGIN + DECK_COMPOSER_CARD_INSET
// the expanded card covers the overview's bottom controls, so it clears only the
// device safe area; the rows sit just above the home indicator.
// the expanded card's title, agent and session details sit
// in a glass header the card's width that runs down behind the card's top,
// mirroring the action sheet under it.
export const DECK_HEADER_H = 68
export const DECK_HEADER_COMPACT_H = 40
export function deckHeaderHeight(screen: Screen) {
  return deckActionsCompact(screen) ? DECK_HEADER_COMPACT_H : DECK_HEADER_H
}
// the open Duo has room for the app beside an open card, so the card keeps the
// feed's narrower shape against the edge it is docked on.
export const BESIDE_CARD_W = 340
const BESIDE_MARGIN = 16
export type CardSide = 'left' | 'right'
export function deckExpandedFrame(screen: Screen, insets: Insets, beside?: CardSide): Rect {
  const bottom = insets.safeBottom ?? insets.bottom
  if (beside) {
    const y = Math.max(insets.safeTop ?? insets.top, BESIDE_MARGIN) + deckHeaderHeight(screen)
    return {
      x: beside === 'left' ? insets.left + MINI_MARGIN : screen.w - insets.right - MINI_MARGIN - BESIDE_CARD_W,
      y,
      w: BESIDE_CARD_W,
      h: screen.h - y - deckActionsHeight(screen) - deckSheetFoot(screen) - Math.max(bottom, BESIDE_MARGIN),
    }
  }
  // the Duo's cover display keeps its status and tabs in a side rail, with no
  // bar above or below, so its card takes the height beside the rail, down to the
  // bottom safe area: the system takes touches there from the last row of buttons.
  if (screen.w < screen.h && (insets.left > 0 || insets.right > 0)) {
    const y = COVER_MARGIN + deckHeaderHeight(screen)
    return {
      x: insets.left + COVER_MARGIN,
      y,
      w: screen.w - insets.left - insets.right - COVER_MARGIN * 2,
      h: screen.h - y - deckActionsHeight(screen) - deckSheetFoot(screen) - Math.max(bottom, COVER_MARGIN),
    }
  }
  const full = expandedFrame(screen, { ...insets, top: insets.safeTop ?? insets.top, bottom }, EXP_MARGIN)
  const gap = deckActionsCompact(screen) ? EXP_BAND_BOTTOM_GAP : Math.max(EXP_BAND_BOTTOM_GAP, EXP_BAND_BOTTOM_REACH - bottom)
  const actions = deckActionsHeight(screen) + deckSheetFoot(screen) + gap
  // the header starts just under the safe area, where the card's top margin was.
  const header = deckHeaderHeight(screen) - EXP_MARGIN + 4
  return {
    ...full,
    y: full.y + header,
    h: full.h - actions - header,
  }
}
// the mini deck card — kept compact (the "small" site size the design likes). Every
// card in the deck (site/file/share AND the session terminal/chat card) docks at
// this ONE size so the fan reads as a single consistent deck.
export const MINI_W = 132
// Every card in the deck docks at this ONE size — the site/file/share cards and
// the session terminal card alike. 158 rather than the original 188: a terminal
// preview only needs its tail rows, and the extra height was eating vertical
// space for nothing.
export const MINI_H = 158
export const MINI_MARGIN = 14

// how much of a tucked deck still hangs off the screen edge. shared because the
// keyboard auto-tuck has to land the deck in exactly the same resting place a
// hand tuck does, or the two disagree about where "hidden" is.
export const EDGE_PEEK = 18

// docked spring shared by every card so a drag/dock feels identical across the deck.
export const DOCK_SPRING = { damping: 24, stiffness: 240, mass: 0.7 }

// screen point (and optional source card bounds) of the press that opened a card.
export type PipOrigin = { x: number; y: number; width?: number; height?: number; source?: PipZoomSource }

// the row a card zooms out of, as a native zoom transition's source view: it
// hides while the card stands in for it and is measured again when the card
// zooms back into it.
export type PipZoomSource = { opacity: Value<number>; measure: () => PipOrigin | undefined }

// press locations can arrive as client coordinates, native page coordinates, or absolute gesture coordinates.
export type PipPressEvent = {
  clientX?: number
  clientY?: number
  nativeEvent?: unknown
  absoluteX?: number
  absoluteY?: number
}

// extract the press point from a press event. explicit per-call-site plumbing,
// not global touch sniffing: native-stack headers live in a separate native
// subtree, so a provider-level touch listener never sees their taps.
export function pipPressOrigin(event?: PipPressEvent): PipOrigin | undefined {
  const touch = event?.nativeEvent
  if (
    touch &&
    typeof touch === 'object' &&
    'pageX' in touch && typeof touch.pageX === 'number' &&
    'pageY' in touch && typeof touch.pageY === 'number'
  ) {
    return { x: touch.pageX, y: touch.pageY }
  }
  if (typeof event?.absoluteX === 'number' && typeof event?.absoluteY === 'number') {
    return { x: event.absoluteX, y: event.absoluteY }
  }
  if (
    typeof event?.clientX === 'number' &&
    typeof event?.clientY === 'number' &&
    (event.clientX !== 0 || event.clientY !== 0)
  ) {
    return { x: event.clientX, y: event.clientY }
  }
  return undefined
}

export const STACK_STEP = 4

// how many cards the deck keeps mounted around the presented one: one step ahead
// (the card a forward page slides in) and this many behind. Drawn or not, a
// mounted share card keeps its WebView alive, so the window is about preserving
// playback across a page, not about how many the stack shows — the stack draws
// exactly one card behind.
export const MAX_VISIBLE_STACK_DEPTH = 4

// The deck behind the presented card, as ONE flat stack. Every card behind sits
// at the same offset, unrotated and unscaled, and only the first one is drawn.
// That is the whole point: the previous fan gave each rank its own step, rotation
// and scale, and sprung the rank between them, so a page had to animate every
// card in the deck through a spring and the row dragged as many animated nodes as
// the deck was deep. With a flat stack a page moves the presented card and
// nothing else — the cards behind do not change position at all, because their
// offset does not depend on their rank, only on whether they are behind.
//
// `collapse` is 0..1 (0 = docked on screen, 1 = tucked off the edge). Hiding the
// deck still tightens the stack so the sliver hanging off the edge reads as one
// object rather than a stepped pile.
export function stackOffsetForStep(step: number, collapse = 0, corner: Corner = 'tr') {
  const behind = step > 0 ? 1 : 0
  const flat = Math.min(Math.max(collapse, 0), 1)
  const spread = behind * (1 - flat)
  // away from the nearest edges: a left-docked deck piles to the right, a
  // bottom-docked one piles upward.
  const towardX = corner === 'tl' || corner === 'ml' || corner === 'bl' ? 1 : -1
  const towardY = corner === 'bl' || corner === 'br' ? -1 : 1
  return {
    x: spread * STACK_STEP * towardX,
    y: spread * STACK_STEP * towardY,
    // exactly one card shows behind the presented one. the rest stay mounted
    // (their WebView keeps running) but are not drawn.
    opacity: step === 1 ? 1 : 0,
  }
}

// --- the deck as a row ---
//
// The deck is ONE ordered row of cards. Exactly one is PRESENTED at a time,
// addressed by `frontIndex` (its position in that order) rather than by moving
// cards around the array: paging is a change of which index is presented, so no
// card's identity, key, mounted state, or WebView ever changes underneath it.
// The docked fan and the expanded full-screen row are the two layouts of the
// same row, and a card's horizontal step from the presented card is the only
// thing either layout needs.
//
// `pageX`/`pageY` are the finger's live offset on the PRESENTED card. The
// expanded deck is a stack, not a pager: only the presented card moves, the one
// neighbor in the direction of paging comes forward as the presented card is thrown, and
// nothing else in the deck animates at all. A committed throw carries the card
// offscreen and holds the last frame until the incoming card commits. the provider
// then publishes `frontIndex` and resets the offsets together.
export const PAGE_SPRING = { damping: 26, stiffness: 260, mass: 0.7 }
// snap using physical travel on the current screen.
export const THROW_CORNER = 108
export const THROW_EDGE = 24
export const THROW_EDGE_HEIGHT = 150
// travel before a drag on a corner handle is a throw: just enough that a tap on
// the handle stays a tap.
export const CORNER_ACTIVATE_DISTANCE = 2
export const THROW_COMMIT_DISTANCE = 84
export const THROW_COMMIT_VELOCITY = 450
// overscroll-to-minimize thresholds when pulling down past the top of an expanded card.
// stage 1 tucks the header and footer under the card; past PULL_DETACH_DISTANCE the card detaches.
export const PULL_DETACH_DISTANCE = 44
export const PULL_MINIMIZE_DISTANCE = 96
export const PULL_MINIMIZE_VELOCITY = 550
// travel at which the card behind has come fully forward. Longer than the commit
// distance so a committed throw still has somewhere to go.
export const THROW_REVEAL_DISTANCE = 150
// the released card still has visible travel after the finger lets go.
export const THROW_EXIT_MS = 192
export const RETURNING_PEEK_HANDOFF_MS = 80
// a drag shorter than this in either axis is a tap, not a gesture.
export const ROW_ACTIVATE_OFFSET = 10
// only a touch that STARTS inside these edge strips may arm the page/throw
// gesture. The expanded card is nearly the whole screen, and a whole-card drag
// region means any touch on the content risks moving the deck instead. The
// middle belongs to the content; the edges page the cards.
export const PAGE_EDGE_WIDTH = 100

// Signed step from the presented card to `index`, wrapped to the shorter way
// round: 0 is the presented card, 1 is the next one (it comes in from the
// right), -1 is the previous one (from the left). Wrapping is what makes the
// row a deck rather than a list — paging past either end continues into the
// other, so a two-card deck alternates instead of dead-ending.
//
// A card exactly half the deck away is equally the next one and the previous
// one, and the tie resolves FORWARD (`<= -half`). That is not cosmetic: the
// stack draws only step 1, so in a two-card deck, where the other card is
// always exactly half away, a tie resolved backwards left the deck with nothing
// behind the presented card on every other page — the pile visibly stopped
// being a pile depending on which of the two you happened to be looking at.
export function rowStepForIndex(index: number, frontIndex: number, count: number): number {
  if (count <= 0) return 0
  let step = index - Math.round(frontIndex)
  const half = count / 2
  if (step > half) step -= count
  else if (step <= -half) step += count
  return step
}

// a card's step read from the deck's shared order rather than from its react
// props. a card that has left the order (dropped, still unmounting) is past
// every drawn step. see `order` on FloatingPipStackPosition.
export const OFF_DECK_STEP = 1000
export function rowStepForKey(key: number, order: readonly number[], frontIndex: number): number {
  const index = order.indexOf(key)
  if (index < 0) return OFF_DECK_STEP
  return rowStepForIndex(index, frontIndex, order.length)
}

export function placeFeedCards<Card extends { id: string }>(
  deck: { items: readonly Card[]; frontIndex: number },
  dealt: readonly Card[],
  preserveFront: boolean,
): { items: Card[]; frontIndex: number } {
  const presented = preserveFront ? deck.items[deck.frontIndex] : undefined
  const incoming = presented ? dealt.filter((card) => card.id !== presented.id) : dealt
  const incomingIds = new Set(incoming.map((card) => card.id))
  const remaining = deck.items.filter((card) => !incomingIds.has(card.id))
  if (!presented) return { items: [...incoming, ...remaining], frontIndex: 0 }

  const frontIndex = remaining.indexOf(presented)
  const after = frontIndex + 1
  return {
    items: [...remaining.slice(0, after), ...incoming, ...remaining.slice(after)],
    frontIndex,
  }
}

// --- throwing the presented card ---
//
// One motion, two outcomes, chosen by the axis the throw commits on. Sideways
// moves the deck on: the card flies off the way it was thrown, fades, and wraps
// to the back, so nothing is lost by browsing. Downward drops the card out of
// the deck for good. Either way the card behind is already in place and simply
// comes forward, which is why only one card ever animates.
//
// `archiveProgress` is 0..1 through whichever of the two is running and
// `archiveKey` names the card doing it, so the card behind can advance in step
// with the card leaving without either one reading the other's state.
export const NO_ARCHIVE_KEY = -1
// the leaving card slips a little sideways as it goes. no drop, no shrink: the
// owner wants the card simply gone, and the next one forward.
export const ARCHIVE_SLIDE_X = 48
export const ARCHIVE_MS = 140

export type SharedRead<T> = { get: () => T }

export type FloatingPipPeerPosition = {
  active: SharedRead<number>
  isHydrated: SharedRead<number>
  hiddenSide: SharedRead<HiddenSide>
  dockedCorner: SharedRead<Corner>
  tuckedTargetStoredY: SharedRead<number>
}

// one docked position for the whole deck: a drag on the front card moves every
// card together; each card layers its own fan offset on top of this base.
export type FloatingPipStackPosition = {
  cornerX: Value<number>
  cornerY: Value<number>
  dragX: Value<number>
  dragY: Value<number>
  hiddenSide: Value<HiddenSide>
  // edge side to restore when minimizing a card that was zoomed open from an edge slot.
  returnHiddenSide: Value<HiddenSide>
  dockedCorner: Value<Corner>
  // each bottom corner clears controls that overlap it, including the live
  // composer and keyboard. the stored dock coordinates remain on the floor.
  composerLift: {
    left: Value<number>
    right: Value<number>
    get(): { left: number; right: number }
  }
  active: Value<number>
  tuckedTargetStoredY: Value<number>
  peers: readonly FloatingPipPeerPosition[]
  // which position in the deck is PRESENTED. Every layout reads this: the fan
  // ranks cards by their step from it, and the expanded row lays them out around
  // it. It is an index into the deck's order, never a re-order of it.
  frontIndex: Value<number>
  // the deck's card keys in order, the order frontIndex indexes. the provider
  // writes it together with frontIndex, and cards read their position from it
  // rather than from their stackIndex prop: a close removed a
  // card and rewrote frontIndex a commit before the cards got their new
  // indexes, so for that commit the card coming forward computed itself as the
  // card behind and dropped back into the pile, then jumped forward.
  order: Value<number[]>
  // the presented card's own docked(1)<->expanded(0) morph. The presented card
  // writes it; the deck writes 0 at a page handoff so the incoming card is
  // already expanded on the frame the row slides it in. Cards behind blend
  // between the docked fan and the expanded row on 1 - frontMorph, which is what
  // makes expanding morph the whole deck rather than switching layouts.
  frontMorph: Value<number>
  // the single-card backdrop follows the card's entry and return zoom.
  frontEnter: Value<number>
  entryDockCards: Value<number[]>
  // the live offset of the PRESENTED card under a throw (0 at rest). Both axes,
  // on either decision: a throw follows the finger, and pinning the off-axis to
  // zero is what made the old pager feel like a rail.
  pageX: Value<number>
  pageY: Value<number>
  // live overscroll-pull offset on the PRESENTED card when pulling past top to minimize (0 at rest).
  pullY: Value<number>
  pullX: Value<number>
  // 0..1 through the presented card's archive drop, plus the stackKey doing it.
  // Deck-wide because the row closes the gap in step with the card falling.
  archiveProgress: Value<number>
  closeProgress: Value<number>
  archiveKey: Value<number>
  // keep the settled card hidden until react removes it or restacks it after a swipe.
  droppedKey: Value<number>
  returningPeekBlend: Value<number>
  // 0..1 as the deck fades out under a trash throw; the throw clears the deck when it lands.
  trashFade: Value<number>
  isHydrated: Value<number>
  // optional controller for the pull-down-left paper-crumple & 3D trashcan toss overlay.
  trash?: PipTrashController
}

export function resetPipRowMotion(pos: FloatingPipStackPosition) {
  pos.pageX.set(0)
  pos.pageY.set(0)
  pos.pullX.set(0)
  pos.pullY.set(0)
  pos.archiveProgress.set(0)
  pos.closeProgress.set(0)
  pos.archiveKey.set(NO_ARCHIVE_KEY)
}

// the deck slot the provider computes for each card (its rank, the shared position,
// and the shared screen/insets every card docks against).
export type FloatingDeckSlot = {
  screen: Screen
  dockInsets: Insets
  pos: FloatingPipStackPosition
  stackIndex: number
  stackCount: number
  // how many steps this card sits from the PRESENTED one (0 = presented). The
  // deck paints and hit-tests by this: cards share one overlay parent, so
  // without a zIndex that falls with depth a back card lands on top of the
  // presented one and swallows its taps.
  stackDepth: number
  stackActive: boolean
  onStackActivate: () => void
  // stable per-card identity (the provider's item key). The deck addresses every
  // role by this rather than by rank, because a page changes which card is
  // presented and a rank-based role would move under the animation.
  stackKey: number
  // Nonzero (and strictly increasing) ONLY on a card the deck just made the
  // presented one by sliding the row onto it, or by archiving the card ahead of
  // it. `arrivalExpanded` says which: a page lands expanded (you were already
  // looking at a full-screen card), an archive leaves the docked fan alone.
  // It is a nonce rather than a flag because the deck re-fronts cards for other
  // reasons too (a fan tap); a plain flag would still be set then and would
  // wrongly expand it. The card applies each nonce exactly once.
  arrival: number
  arrivalExpanded: boolean
  // the presented card's band was dragged sideways onto a neighbour.
  onPage: (direction: 1 | -1) => void
  // the presented card finished its drop. archive is for good (a share is
  // dismissed durably); close only takes the card out of the deck.
  onArchive: () => void
  onClose: () => void
  // clear every card in the deck (press and hold close).
  onCloseAll?: () => void
  // move the deck on by one card (the docked compact band's chevron).
  onPrevious?: () => void
  onDownload?: () => void
  // the deck routes the presented card's shared actions and replies.
  setPresentedActions?: Dispatch<SetStateAction<PipDeckActions | null>>
  onInteract?: () => void
  baseZ?: number
  expandTrigger?: number
  minimizeTrigger?: number
}

export type PipDeckActions = {
  minimize: () => void
  // closes the card back into the row it zoomed out of, when that row is on
  // screen, and then runs `finish`; false when the card has nowhere to return.
  zoomBack?: (finish: () => void) => boolean
  closeLabel: string
  archiveLabel: string
  chatSessionId?: string
  // the shared item a plain reply is about; a dictated reply leads with it.
  subject?: string
  approvalMessage?: string
  // what holding Approve and dragging up sends instead.
  rejectionMessage?: string
  // the visible video player is sampled only when a reply is sent.
  getPlaybackTime?: () => number | undefined
  // where dictation and Approve go instead of a plain message to the chat
  // session: an agent card answers its agent's open question through this.
  reply?: (text: string) => Promise<void> | void
  replyReady?: boolean
  replyOnly?: boolean
  // save for later: the card leaves the deck and is pinned in the feed. on a
  // card that is already saved (the feed button deals those in) it unpins.
  onSave?: () => void
  saved?: boolean
  iconColor?: string
  onDownload?: () => void
  copyText?: string
  // Open takes the content out of the deck: a site to the browser, a file to
  // Quick Look.
  onOpen?: () => void
  openLabel?: string
  // a web card's navigation: the band's top row becomes browser controls and
  // the generic content actions move behind its overflow cell.
  browser?: {
    canGoBack: boolean
    canGoForward: boolean
    onBack: () => void
    onForward: () => void
    onReload: () => void
  }
}

// the stack-wiring every card wrapper threads from the provider into the shell.
export type FloatingPipStackProps = {
  screen: Screen
  dockInsets: Insets
  // the edge an open card sits against on the open Duo, leaving the app usable beside it.
  beside?: CardSide
  pos: FloatingPipStackPosition
  onArchive: () => void
  onClose: () => void
  // empties the whole deck (press and hold close).
  onCloseAll?: () => void
  stackIndex?: number
  stackCount?: number
  stackDepth?: number
  stackActive?: boolean
  // true while the deck's front card is expanded, so the immediate neighbor
  // mounts its real content before a sideways throw reveals it.
  deckExpanded?: boolean
  onStackActivate?: () => void
  stackKey?: number
  arrival?: number
  arrivalExpanded?: boolean
  onPage?: (direction: 1 | -1) => void
  onPrevious?: () => void
  onDownload?: () => void
  onSave?: () => void
  saved?: boolean
  setPresentedActions?: FloatingDeckSlot['setPresentedActions']
  // screen point of the tap that opened this card; the entry animation zooms the
  // card from here to its expanded frame. absent = plain spring-in (auto-opens).
  origin?: PipOrigin
  // report whether this card currently COVERS the screen (expanded, not the docked
  // corner PiP), so the provider can gate AX-modality on real coverage — a docked or
  // fanned card must NOT hide the app behind it from VoiceOver.
  onExpandedChange?: (expanded: boolean) => void
  // auto-presented cards can join the deck without covering the current session.
  // manual opens omit this so tapping a source always opens the full card.
  initiallyMinimized?: boolean
  onInteract?: () => void
  baseZ?: number
  expandTrigger?: number
  minimizeTrigger?: number
}

// a gesture plan a One element attaches with useGesture.
export type PipGesture = Parameters<typeof useGesture>[0]

// config for the shared docked pan/tap hook (useFloatingDock): only the front,
// docked card drives the deck; a front tap expands/focuses, a back-card tap shuffles.
export type FloatingDockConfig = {
  pos: FloatingPipStackPosition
  screen: Screen
  dockInsets: Insets
  panEnabled: boolean
  tapEnabled: boolean
  stackActive: boolean
  onActivate?: () => void
  onInteract?: () => void
  onFrontTap?: () => void
}

// OverviewScreen's stable data descriptor for the session terminal/chat float; the provider
// slots it into the unified deck (see FloatingPip.native registerSessionPip). Data,
// not a live node, so re-registration only happens on surface/focus/visibility change.
export type SessionPipDescriptor = {
  sessionId: string
  surface: 'terminal' | 'chat'
  focused: boolean
  onClose: () => void
  onCollapse: () => void
  onFocus: () => void
}

// props FloatingSessionCard receives: the provider-computed deck slot + the session
// descriptor fields.
export type FloatingSessionCardProps = FloatingDeckSlot &
  SessionPipDescriptor & {
    openCloseReason: (reason: PipCloseReason) => void
    // which of the two z values above this card rests at. the decks are
    // last-presented-wins: entering a session raises the terminal over the shares,
    // a new or promoted share raises the shares back over it.
    restingZ: number
  }

// names a shared item for the agent that shared it, so whatever the user says
// about the card (Approve, Reject, a dictated reply) is tied to the right thing.
export function sharedItemSubject(title: string, shareId: string | number | undefined) {
  return `shared item “${title}” (share ${String(shareId ?? 'unknown')})`
}

// a reply dictated on a card leads with what it is about; an agent juggling
// several shares otherwise edits whichever one it touched last. a video reply
// also names the playhead the comment began at, in plain words: a bare clock
// reads as a label the agent has to guess at.
export function collectOccupiedSlotYs(
  peers: readonly FloatingPipPeerPosition[],
  targetSide: HiddenSide,
  leftLift: number,
  rightLift: number
): number[] {
  const ys: number[] = []
  for (let i = 0; i < peers.length; i++) {
    const peer = peers[i]
    if (peer.active.get() > 0 && peer.isHydrated.get() > 0 && peer.hiddenSide.get() === targetSide) {
      const peerLift = bottomDockLift(peer.dockedCorner.get(), leftLift, rightLift)
      ys.push(peer.tuckedTargetStoredY.get() - peerLift)
    }
  }
  return ys
}

export function computeTuckedSlotTarget(
  pos: {
    peers: readonly FloatingPipPeerPosition[]
    composerLift: SharedRead<{ left: number; right: number }>
    dockedCorner: SharedRead<Corner>
    cornerY: SharedRead<number>
  },
  targetSide: HiddenSide,
  screen: Screen,
  dockInsets: Insets,
  preferredDrawnY?: number
): { x: number; drawnY: number; storedY: number; corner: Corner } {
  const lifts = pos.composerLift.get()
  const sideLift = targetSide < 0 ? lifts.left : lifts.right
  const sideDrawn = { ...dockInsets, bottom: dockInsets.bottom + sideLift }
  const currentLift = bottomDockLift(pos.dockedCorner.get(), lifts.left, lifts.right)
  const prefY = preferredDrawnY ?? (pos.cornerY.get() - currentLift)
  const occupiedYs = collectOccupiedSlotYs(pos.peers, targetSide, lifts.left, lifts.right)
  const target = hiddenSlotOrigin(
    targetSide,
    screen,
    sideDrawn,
    MINI_W,
    MINI_H,
    MINI_MARGIN,
    EDGE_PEEK,
    prefY,
    occupiedYs
  )
  const corner = tuckedCornerForY(targetSide, target.y, screen, sideDrawn, MINI_H, MINI_MARGIN)
  const add = bottomDockLift(corner, lifts.left, lifts.right)
  return {
    x: target.x,
    drawnY: target.y,
    storedY: target.y + add,
    corner,
  }
}

export function sharedItemReply(subject: string | undefined, text: string, seconds?: number) {
  const body =
    seconds !== undefined && Number.isFinite(seconds) && seconds >= 0
      ? `At ${playbackTime(seconds)} in the video: ${text}`
      : text
  return subject ? `About the ${subject}: ${body}` : body
}
