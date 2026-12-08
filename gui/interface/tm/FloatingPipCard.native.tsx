import { One, type Value, useSystemScheme } from 'one'
import { Values, useKeyboardValues, useValue } from 'one/values'
import { Gestures, useGesture } from 'one/gestures'
import * as UI from 'one/ui'
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react'
import '~/theme/one-ui.css'
import './floating-pip.css'
import { dismissKeyboard, onMobileKeyboardEvent } from '~/interface/tm/mobile/keyboardControl'
import { themes } from '~/theme/themes'
import { ChevronLeft, ChevronUp } from '~/interface/icons/lucide'
import { HIDDEN_LEFT, HIDDEN_NONE } from './floatingCardGeometry'
import type { PipBandTitle } from './PipControlBand'
import {
  ARCHIVE_SLIDE_X,
  DOCK_SPRING,
  MINI_H,
  MINI_W,
  NO_ARCHIVE_KEY,
  PULL_DETACH_DISTANCE,
  PULL_MINIMIZE_DISTANCE,
  PULL_MINIMIZE_VELOCITY,
  THROW_CORNER,
  THROW_EDGE,
  THROW_EDGE_HEIGHT,
  computeTuckedSlotTarget,
  deckExpandedFrame,
  DECK_SHEET_RADIUS,
  deckHeaderHeight,
  deckActionsCompact,
  deckActionsHeight,
  deckSheetFoot,
  pipDeckHost,
  stackOffsetForStep,
  rowStepForKey,
  sharedItemSubject,
  type FloatingPipStackProps,
  type PipDeckActions,
  type PipOrigin,
} from './floatingPipStack'
import { dockLiftValue, dockPositionedValue, useFloatingDock } from './useFloatingDock'
import { useFloatingPipRow } from './useFloatingPipRow'
import { createPipPullGesture } from './pipPullGesture'
import { pipPoof, pipPullProgress } from './pipMotion'
import {
  TRASH_HOLD_MS,
  TRASH_INSTANT_LOCK_PEEK,
  TRASH_PEEK_START_X,
  TRASH_QUICK_THROW_MIN_CRUMPLE,
  isInTrashHoldZone,
  trashDragCrumple,
  trashPeekAmount,
} from './pipTrashModel'
import { useLatestRef, useStableCallback } from './useStableCallback'
import { PortalHost } from '~/interface/platform/overlayPortals'
import { ease } from './ease'
import { PIP_BODY_RADIUS, PipDockedHeader, PipDeckHeader, PipDockClose, PipSheetGlass, PipSheetShadow, ThrowBadges } from './PipCardChrome.native'
const STACK_PEEK_LIFT = 8
const STACK_PEEK_SHRINK = 0.06
const STACK_PEEK_TILT = -0.0175
// softly dim the tilted card behind when expanded without burying it in black
const BEHIND_SCRIM = 0.28
// critically damped soft spring for returning from a pull-down without overshooting zero.
const PULL_SPRING = { damping: 29, stiffness: 240, mass: 0.88 }
const FREE_PULL = 170
const RUBBER_BAND = 110
// soft, non-linear spring curves: gentle settle going back to the dock, near-critically damped coming up without shaking.
const DOCK_MORPH_SPRING = { damping: 22, stiffness: 240, mass: 0.85 }
const EXPAND_SPRING = { damping: 27, stiffness: 240, mass: 0.85 }
const ZOOM_SPRING = { damping: 30, stiffness: 240, mass: 1.05 }
// the share of a return zoom over which the card hands back to its row.
const RETURN_CROSSFADE = 0.3
// the return is within 1% of its row and fully faded here; the spring's own rest test runs 230ms longer.
const ZOOM_RETURN_MS = 380
const ENTRY_CLIP = {
  overflow: 'hidden',
  borderRadius: DECK_SHEET_RADIUS,
} as const
// MORPH_SPRING settles in about 250ms.
const CONTENT_ARM_MS = 350
// the thrown card tilts and turns gently in 3D with the finger, like a card in the hand.
const THROW_TILT = (10 * Math.PI) / 180
const THROW_TILT_Y = (11 * Math.PI) / 180
const THROW_TILT_X = (4.5 * Math.PI) / 180
const TRASH_FADE_MS = 220

export type FloatingPipRenderArgs = {
  minimize: () => void
  // close takes the card out of the deck; archive is the durable removal.
  archive: () => void
  minimized: boolean
}

// how far a card opened from `from` starts from its expanded frame: a rect it
// grows out of, or a press point it scales up from.
function entryGenie(from: PipOrigin, ef: { x: number; y: number; w: number; h: number }, frameTop: number) {
  if (from.width && from.height) {
    return {
      kind: 'rect' as const,
      dx: from.x - (ef.x + ef.w / 2),
      dy: from.y - from.height / 2 - frameTop,
      width: from.width,
      height: from.height,
    }
  }
  return { kind: 'point' as const, dx: from.x - (ef.x + ef.w / 2), dy: from.y - (ef.y + ef.h / 2) }
}

export const FloatingPipCard = memo(function FloatingPipCard({
  children,
  onArchive,
  onClose,
  onCloseAll,
  closeLabel = 'Close floating card',
  archiveLabel = 'Archive floating card',
  instanceKey,
  screen,
  dockInsets,
  pos,
  stackCount = 1,
  stackDepth = 0,
  stackActive = true,
  deckExpanded = false,
  onStackActivate,
  stackKey = 0,
  arrival = 0,
  arrivalExpanded = true,
  onPage,
  onPrevious,
  onDownload,
  onExpandedChange,
  setPresentedActions,
  origin,
  initiallyMinimized = false,
  bandTitle,
  bandBrowser,
  contentControls,
  bandChatSessionId,
  sharedAtMs,
  bandIconColor,
  bandApprovalMessage,
  bandReply,
  bandReplyReady,
  bandReplyOnly,
  bandGetPlaybackTime,
  onSave,
  saved,
  compactTitle,
  copyText,
  onOpen,
  openLabel,
  onInteract,
  baseZ = 10000,
  expandTrigger,
  minimizeTrigger,
  overscrollMinimize = true,
}: FloatingPipStackProps & {
  children: (args: FloatingPipRenderArgs) => ReactNode
  closeLabel?: string
  archiveLabel?: string
  instanceKey?: string | number
  overscrollMinimize?: boolean
  // what this card contributes to the shared bottom control band: an identity
  // block, and the session that shared it. The band builds the row from these,
  // so every kind's controls are the same and only the content differs.
  bandTitle?: PipBandTitle
  bandBrowser?: PipDeckActions['browser']
  // optional content actions float above the shared reply controls.
  contentControls?: ReactNode
  bandChatSessionId?: string
  sharedAtMs?: number
  bandIconColor?: string
  // a card that is not a share (a flag card) words its own approval and routes
  // replies itself; shares keep the default approval line.
  bandApprovalMessage?: string
  bandGetPlaybackTime?: () => number | undefined
  bandReply?: (text: string) => Promise<void> | void
  bandReplyReady?: boolean
  bandReplyOnly?: boolean
  // one-line label on the docked mini card's band so an auto-presented card is
  // identifiable at a glance.
  compactTitle?: string
  onDownload?: () => void
  copyText?: string
  onOpen?: () => void
  openLabel?: string
}) {
  const scheme = useSystemScheme()
  const dark = scheme === 'dark' ? 1 : 0
  const { color12 } = themes[scheme]
  const ef = useMemo(() => deckExpandedFrame(screen, dockInsets), [screen, dockInsets])
  const expandedTitle = bandTitle ?? compactTitle
  const headerH = expandedTitle ? deckHeaderHeight(screen) : 0
  const frameTop = ef.y - headerH
  const bodyBottom = headerH + ef.h
  const actionH = deckActionsHeight(screen)
  const footerH = actionH + deckSheetFoot(screen)
  const frameH = bodyBottom + footerH
  const miniScale = Math.min(MINI_W / ef.w, MINI_H / bodyBottom)
  const miniWidth = ef.w * miniScale
  const miniHeight = Math.min(frameH * miniScale, MINI_H)
  const bodyCutoff = frameH - miniHeight / miniScale
  const dockIconSize = deckActionsCompact(screen) ? 26 : 15 / miniScale
  const dismissRegions = useMemo(
    () => [
      { top: 0, left: dockInsets.left, width: screen.w - dockInsets.left - dockInsets.right, height: frameTop },
      { top: frameTop, left: dockInsets.left, width: ef.x - dockInsets.left, height: frameH },
      {
        top: frameTop,
        left: ef.x + ef.w,
        width: Math.max(0, screen.w - dockInsets.right - (ef.x + ef.w)),
        height: frameH,
      },
      {
        top: frameTop + frameH,
        left: dockInsets.left,
        width: screen.w - dockInsets.left - dockInsets.right,
        height: Math.max(0, screen.h - (frameTop + frameH)),
      },
    ],
    [dockInsets.left, dockInsets.right, ef.w, ef.x, frameH, frameTop, screen.h, screen.w]
  )

  // A card inserted behind the presented one must be born docked. Waiting for
  // the stackActive effect paints one expanded frame first (most visibly the
  // auto-registered task card when entering a session), then looks like a
  // remount as it snaps into the fan.
  const [minimized, setMinimized] = useState(initiallyMinimized || !stackActive)
  // the incoming card takes its deck presentation in the same commit as removal.
  const [lastArrival, setLastArrival] = useState(0)
  if (arrival && arrival !== lastArrival) {
    setLastArrival(arrival)
    setMinimized(!arrivalExpanded)
  }
  // keep expanded-only chrome and behind-card content unmounted while settled
  // docked. always start behind cards un-preloaded so closing/swiping in an
  // expanded deck never mounts a brand-new neighbor card's body synchronously on
  // the close frame; preload the immediate behind card (stackDepth === 1) once
  // the expand/close transition settles (~220ms).
  const wantsBehindPreload = deckExpanded && !stackActive && stackDepth === 1
  const [behindPreloaded, setBehindPreloaded] = useState(false)
  useEffect(() => {
    if (!wantsBehindPreload) {
      if (behindPreloaded) setBehindPreloaded(false)
      return
    }
    if (behindPreloaded) return
    const timer = setTimeout(() => setBehindPreloaded(true), 220)
    return () => clearTimeout(timer)
  }, [behindPreloaded, wantsBehindPreload])
  const wantsExpandedTree = !minimized || (wantsBehindPreload && behindPreloaded)
  const [keepExpandedTree, setKeepExpandedTree] = useState(wantsExpandedTree)
  if (wantsExpandedTree && !keepExpandedTree) setKeepExpandedTree(true)
  useEffect(() => {
    if (wantsExpandedTree || !keepExpandedTree) return
    const timer = setTimeout(() => setKeepExpandedTree(false), 320)
    return () => clearTimeout(timer)
  }, [keepExpandedTree, wantsExpandedTree])
  const expandedTree = wantsExpandedTree || keepExpandedTree
  const expandedHeader = expandedTree || (deckExpanded && stackDepth <= 1)
  // keep at most two Liquid Glass sheets mounted (front + immediate behind card)
  // so 3+ card clears never stack a third full-screen UIGlassEffect behind the
  // animating pair, and defer glass on a card promoting into depth 1 until the
  // close commit settles so ContentLensingView init stays off the close frame.
  const [behindSheetReady, setBehindSheetReady] = useState(stackDepth === 0)
  useEffect(() => {
    if (stackDepth === 0) {
      if (!behindSheetReady) setBehindSheetReady(true)
      return
    }
    if (stackDepth > 1) {
      if (behindSheetReady) setBehindSheetReady(false)
      return
    }
    if (behindSheetReady) return
    const timer = setTimeout(() => setBehindSheetReady(true), 220)
    return () => clearTimeout(timer)
  }, [behindSheetReady, stackDepth])
  const showSheet = stackDepth === 0 || (stackDepth === 1 && behindSheetReady)
  const showBody = stackActive || expandedTree
  const [presentedOnce, setPresentedOnce] = useState(stackActive)
  if (stackActive && !presentedOnce) setPresentedOnce(true)
  // the content takes touches only once the card has settled open, so a tap that
  // lands while the card grows under the finger cannot press an answer.
  const [contentArmed, setContentArmed] = useState(false)
  useEffect(() => {
    if (minimized) {
      setContentArmed(false)
      return
    }
    dismissKeyboard()
    const timer = setTimeout(() => setContentArmed(true), CONTENT_ARM_MS)
    return () => clearTimeout(timer)
  }, [minimized])
  const expandedAtRef = useRef(0)

  // publish incoming coverage before paint so the deck keeps its reply composer
  // through a handoff. defer teardown until the minimize spring settles.
  const onExpandedChangeRef = useLatestRef(onExpandedChange)
  const didReportInitialExpandRef = useRef(false)
  useLayoutEffect(() => {
    if (!didReportInitialExpandRef.current) {
      didReportInitialExpandRef.current = true
      onExpandedChangeRef.current?.(!minimized)
      return
    }
    // the presented card reports expansion immediately so the deck's control
    // row accepts touches right away. minimizing and background cards defer
    // until the morph spring lands so FloatingPipProvider and SharedMobileComposer
    // do zero React teardown work mid-flight.
    if (stackActive && !minimized) {
      onExpandedChangeRef.current?.(true)
      return
    }
    const timer = setTimeout(() => {
      onExpandedChangeRef.current?.(!minimized)
    }, 220)
    return () => clearTimeout(timer)
  }, [minimized, stackActive])
  useEffect(() => () => onExpandedChangeRef.current?.(false), [])

  // the card's docked(1)<->expanded(0) position.
  const mini = useValue(stackActive && !initiallyMinimized ? 0 : 1)
  // the docked position (cornerX/cornerY/dragX/dragY/hiddenSide/dockedCorner) is
  // shared across the whole stack — the provider owns it so every card moves
  // together. Only the front card's pan writes to it.
  const {
    cornerX,
    cornerY,
    dragX,
    dragY,
    hiddenSide,
    returnHiddenSide,
    dockedCorner,
    composerLift,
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
    isHydrated,
  } = pos
  // the provider rebuilds its per-card callbacks every render. publishing a new
  // onSave would re-run the publish effect, whose publish sets provider state:
  // an update loop. the row gets one stable wrapper, and only whether the card
  // can be saved is a dependency.
  const onSaveRef = useLatestRef(onSave)
  const canSave = !!onSave
  const save = useStableCallback(() => onSaveRef.current?.())

  const { rowPan, archive: close } = useFloatingPipRow({
    enabled: stackActive,
    fullCard: overscrollMinimize,
    stackKey,
    pos,
    screen,
    cardWidth: ef.w,
    bodyTop: headerH,
    bodyHeight: ef.h,
    stackCount,
    onPage,
    onArchive: onClose,
  })
  const archive = useCallback(() => close(onArchive), [close, onArchive])

  // the zoom entry. a card opened from a tapped card grows out of its rect: the
  // sheet is clipped to the card's bounds and the clip springs open to the full
  // frame. a card already in the deck can replay the zoom with its contents mounted.
  const [returning, setReturning] = useState<{ origin: PipOrigin; finish: () => void }>()
  const entryOrigin = returning?.origin ?? origin
  const genie = useMemo(() => entryOrigin && entryGenie(entryOrigin, ef, frameTop), [ef, entryOrigin, frameTop])
  const [settledOrigin, setSettledOrigin] = useState(stackActive ? undefined : origin)
  const clipping = genie?.kind === 'rect' && (!!returning || settledOrigin !== origin)
  const enter = useValue(origin && stackActive ? 0 : 1)
  const enterFade = useValue(stackActive ? (origin ? 0.35 : 0) : 1)
  const lastEntry = useRef<PipOrigin | null | undefined>(undefined)
  useLayoutEffect(() => {
    const entry = origin ?? null
    if (!stackActive && entry && enter.get() !== 1) {
      enter.set(1)
      enterFade.set(1)
      setSettledOrigin(entry)
    }
    if (entry === lastEntry.current) return
    const first = lastEntry.current === undefined
    lastEntry.current = entry
    if (!stackActive) return
    if (!entry) {
      enter.set(1)
      if (!first) enterFade.set(1)
      void enterFade.setSource(ease(1, 160))
      return
    }
    Values.batch(() => {
      enter.set(0)
      enterFade.set(0.35)
    })
    const start = () => Values.batch(() => {
      void enterFade.setSource(ease(1, 115))
      void enter.setSource(Values.spring(1, ZOOM_SPRING)).then((finished) => {
        if (finished && lastEntry.current === entry) setSettledOrigin(entry)
      })
    })
    if (!entry.width || !entry.height) {
      start()
      return
    }
    // let the source rect and docked deck paint before advancing either spring.
    let frame = requestAnimationFrame(() => { frame = requestAnimationFrame(start) })
    return () => cancelAnimationFrame(frame)
  }, [enter, enterFade, origin, stackActive])
  // the row the card grew out of hides while the card stands in for it, as a
  // native zoom hides its source view, and shows again once the card docks or
  // leaves.
  const zoomSource = origin?.source
  useLayoutEffect(() => () => zoomSource?.opacity.set(1), [zoomSource])
  useLayoutEffect(() => {
    if (!zoomSource) return
    if (stackActive && !minimized) zoomSource.opacity.set(0)
    else if (zoomSource.opacity.get() < 1) void zoomSource.opacity.setSource(ease(1, 160))
  }, [minimized, stackActive, zoomSource])
  const zoomBack = useStableCallback((finish: () => void) => {
    if (returning) return true
    const to = !minimized && stackActive ? zoomSource?.measure() : undefined
    if (!to?.width || !to.height || to.y + to.height / 2 <= 0 || to.y - to.height / 2 >= screen.h) return false
    if (archiveKey.get() !== NO_ARCHIVE_KEY) return false
    setReturning({ origin: to, finish })
    return true
  })
  useEffect(() => {
    if (!returning || !zoomSource) return
    const { clamp, multiply, subtract } = Values
    // the row comes back under the card through the last stretch of the move.
    Values.batch(() => {
      if (stackCount > 1) {
        archiveKey.set(stackKey)
        void archiveProgress.setSource(subtract(1, clamp(enter, 0, 1)))
      }
      void zoomSource.opacity.setSource(clamp(subtract(1, multiply(enter, 1 / RETURN_CROSSFADE)), 0, 1))
      void enter.setSource(Values.spring(0, { ...ZOOM_SPRING, restMs: ZOOM_RETURN_MS })).then((finished) => {
        if (!finished) return
        zoomSource.opacity.set(1)
        returning.finish()
      })
    })
  }, [archiveKey, archiveProgress, enter, returning, stackCount, stackKey, zoomSource])
  const [enterMotion, enterContentsMotion] = useMemo(() => {
    if (!genie) return [{ opacity: enterFade }, undefined] as const
    const { add, clamp, divide, max, multiply, subtract } = Values
    const remaining = subtract(1, enter)
    const x = multiply(remaining, genie.dx)
    const y = multiply(remaining, genie.dy)
    const opacity = returning ? clamp(multiply(enter, 1 / RETURN_CROSSFADE), 0, 1) : enterFade
    if (genie.kind === 'rect') {
      const initialScaleX = Math.min(1, genie.width / ef.w)
      const initialScaleY = Math.min(1, genie.height / frameH)
      const scaleX = max(0.01, add(initialScaleX, multiply(enter, 1 - initialScaleX)))
      const scaleY = max(0.01, add(initialScaleY, multiply(enter, 1 - initialScaleY)))
      // outer clip matches the exact source tile rect on the compositor; inner contents
      // scale uniformly at scaleX (zero aspect distortion) while clipping cleanly in Y.
      return [{ opacity: returning ? opacity : undefined, x, y, scaleX, scaleY }, { scaleY: divide(scaleX, scaleY) }] as const
    }
    return [{ opacity, x, y, scale: add(0.35, multiply(enter, 0.65)) }, undefined] as const
  }, [ef.w, enter, enterFade, frameH, genie, returning])

  // cards behind blend their fan and row layouts with the presented card's morph.
  const morphTo = useCallback(
    (to: number) => {
      const spring = to > 0.5 ? DOCK_MORPH_SPRING : EXPAND_SPRING
      if (stackActive) void frontMorph.setSource(Values.spring(to, spring))
      void mini.setSource(Values.spring(to, spring))
    },
    [frontMorph, mini, stackActive]
  )

  const presentMorph = useCallback(() => {
    void frontEnter.setSource(enter)
    const docked = frontMorph.get()
    if (origin && mini.get() === 0 && docked > 0 && enter.get() < 1) {
      // the covered card leaves the dock with the entering card's spring.
      const { clamp, multiply, subtract } = Values
      void frontMorph.setSource(multiply(docked, subtract(1, clamp(enter, 0, 1))))
    } else {
      // linked rather than copied: this runs again when the entry changes, which
      // can land while mini is still springing, and a copy would hold the band
      // and reply composer at that partial fade.
      void frontMorph.setSource(mini)
    }
  }, [enter, frontEnter, frontMorph, mini, origin])
  useEffect(() => {
    if (stackActive) return
    setMinimized(true)
    void mini.setSource(Values.spring(1, DOCK_MORPH_SPRING))
  }, [mini, stackActive])

  // the deck stepped onto this card, or archived the one ahead of it. Take the
  // presentation directly rather than springing from wherever the card was: the
  // row slide is already the visible motion, and a second animation on top of it
  // reads as a stutter. Applied once per arrival — the deck re-fronts cards for
  // other reasons (a fan tap) and those must not expand it.
  const appliedArrival = useRef(0)
  useLayoutEffect(() => {
    if (!arrival || arrival === appliedArrival.current) {
      if (stackActive) presentMorph()
      return
    }
    appliedArrival.current = arrival
    const to = arrivalExpanded ? 0 : 1
    Values.batch(() => {
      hiddenSide.set(HIDDEN_NONE)
      mini.set(to)
      if (stackActive) presentMorph()
    })
  }, [arrival, arrivalExpanded, hiddenSide, mini, presentMorph, stackActive])

  const minimizeWith = useCallback(
    (release?: { x: number; y: number }) => {
      const returnSide = returnHiddenSide.get()
      Values.batch(() => {
        if (release) {
          void pullX.setSource(Values.spring(0, { ...DOCK_MORPH_SPRING, velocity: release.x }))
          void pullY.setSource(Values.spring(0, { ...DOCK_MORPH_SPRING, velocity: Math.max(0, release.y) }))
        }
        if (returnSide !== HIDDEN_NONE) {
          const slot = computeTuckedSlotTarget(pos, returnSide, screen, dockInsets)
          returnHiddenSide.set(HIDDEN_NONE)
          hiddenSide.set(returnSide)
          dockedCorner.set(slot.corner)
          tuckedTargetStoredY.set(slot.storedY)
          dragX.set(0)
          dragY.set(0)
          void cornerX.setSource(Values.spring(slot.x, DOCK_SPRING))
          void cornerY.setSource(Values.spring(slot.storedY, DOCK_SPRING))
        } else {
          hiddenSide.set(HIDDEN_NONE)
        }
        morphTo(1)
      })
      setMinimized(true)
    },
    [cornerX, cornerY, dockInsets, dockedCorner, dragX, dragY, hiddenSide, morphTo, pos, pullX, pullY, returnHiddenSide, screen, tuckedTargetStoredY]
  )

  const minimize = useCallback(() => minimizeWith(), [minimizeWith])

  const pullPivotX = useValue(0)
  const pullPivotY = useValue(0)
  // binary UIKit visibility handoff when the real 3D mesh takes over (0 = UIKit card, 1 = 3D mesh)
  const card3DActive = useValue(0)
  // the card's pixels for the crumple mesh, captured once per pull; a newer count drops one in flight.
  const fillRef = useRef<Element | null>(null)
  const captureCount = useRef(0)
  const captureRequested = useRef(false)
  const dropCapture = () => {
    if (!captureRequested.current) return
    captureRequested.current = false
    captureCount.current++
  }
  const pullDetached = useRef(false)
  const pullArmed = useRef(false)
  const trashArmedRef = useRef(false)
  const trashThrowingRef = useRef(false)
  const trashDragging3DRef = useRef(false)
  const trashSeedRef = useRef(1)
  const lastCrumpleTargetRef = useRef(0)
  const lastFingerRef = useRef({ x: 0, y: 0, t: 0 })
  const smoothVelRef = useRef({ vx: 0, vy: 0 })
  const snapshotMetaRef = useRef<{
    ready: boolean
    scale: number
    offsetX: number
    offsetY: number
  }>({ ready: false, scale: 1, offsetX: 0, offsetY: 0 })
  const hideUiKitRafRef = useRef<number | undefined>(undefined)
  const trashHoldTimerRef = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const headerTuckPts = Math.min(headerH, 40)
  const footerTuckPts = Math.min(footerH, 40)
  // the pull captures the card at y >= 24 (tuck = 24/28 = 0.857); match that exact tucked frame so the
  // top glass edge and header align to 0px with zero clipping on the 3D handoff frame.
  const captureTopPts = Math.round(headerTuckPts * 0.85)
  const tuckedCardH = Math.max(40, frameH - captureTopPts - Math.round(footerTuckPts * 0.85))

  const clearHideUiKitRaf = useCallback(() => {
    if (hideUiKitRafRef.current !== undefined) {
      cancelAnimationFrame(hideUiKitRafRef.current)
      hideUiKitRafRef.current = undefined
    }
  }, [])

  useEffect(
    () => () => {
      if (trashHoldTimerRef.current !== undefined) clearTimeout(trashHoldTimerRef.current)
      clearHideUiKitRaf()
    },
    [clearHideUiKitRaf],
  )
  const { visible: keyboardVisible } = useKeyboardValues()
  const keyboardPullDistance = useRef(0)
  const pullMinimizeThreshold = PULL_DETACH_DISTANCE + PULL_MINIMIZE_DISTANCE

  const computePulledTuckedFrame = useStableCallback(() => {
    const curPullY = Math.max(0, pullY.get())
    const curPullX = pullX.get()
    const tuck = Math.min(1, curPullY / PULL_DETACH_DISTANCE)
    const engaged = Math.max(0, curPullY - PULL_DETACH_DISTANCE)
    const excess = Math.max(0, engaged - FREE_PULL)
    const curTravel =
      tuck * 4 + (engaged - excess) + RUBBER_BAND * (1 - Math.exp(-excess / RUBBER_BAND))
    const curDrift = curPullX * 0.28 * tuck
    const curPullProgress = 1 - Math.exp(-engaged / 108)
    const curShrink = curPullProgress * 0.18
    const curScale = 1 - curShrink
    const tuckedCenterLocalY = captureTopPts + tuckedCardH * 0.5
    return {
      centerX: ef.x + ef.w * 0.5 + curDrift + curShrink * (pullPivotX.get() - ef.w * 0.5),
      centerY:
        frameTop +
        frameH * 0.5 +
        curTravel +
        curShrink * (pullPivotY.get() - frameH * 0.5) +
        curScale * (tuckedCenterLocalY - frameH * 0.5),
      scale: curScale,
    }
  })

  const engage3DCard = useStableCallback(
    (
      peek: number,
      crumpleTarget: number,
      armed: boolean,
      fingerX: number,
      fingerY: number,
      pullXVal: number,
      pullYVal: number,
    ) => {
      if (!pos.trash || !snapshotMetaRef.current.ready) return
      const pulled = computePulledTuckedFrame()
      const meta = snapshotMetaRef.current
      const baseX = pulled.centerX + meta.offsetX
      const baseY = pulled.centerY + meta.offsetY
      const followFinger = armed ? 1 : crumpleTarget * crumpleTarget
      const centerX = baseX + (fingerX - baseX) * followFinger
      const centerY = baseY + (fingerY - baseY) * followFinger
      const relScale = pulled.scale / Math.max(0.05, meta.scale)
      const { vx, vy } = smoothVelRef.current
      const bendX = Math.max(-1.5, Math.min(1.5, -vx / 880 + Math.max(-0.75, Math.min(0.75, pullXVal / 155))))
      const bendY = Math.max(-1.5, Math.min(1.5, -vy / 880 + Math.max(-0.5, Math.min(0.7, (pullYVal - 36) / 210))))
      const rotY = Math.max(-0.36, Math.min(0.36, vx / 3400 + pullXVal / 700))
      const rotX = Math.max(-0.26, Math.min(0.26, -vy / 4000))
      const rotZ = Math.max(-0.28, Math.min(0.22, pullXVal / 660))

      const was3D = trashDragging3DRef.current
      trashDragging3DRef.current = true
      lastCrumpleTargetRef.current = crumpleTarget
      pos.trash.updateCardDrag(
        {
          peek,
          crumpleTarget,
          armed,
          centerX,
          centerY,
          scale: relScale,
          bendX,
          bendY,
          rotX,
          rotY,
          rotZ,
        },
        !was3D
          ? () => {
              // fires inside Scene.View's onFrame RIGHT AFTER Metal presents the opaque 3D card
              // pixel-for-pixel on top of UIKit -> literally ZERO blank frames and ZERO cross-fade!
              if (trashDragging3DRef.current || trashThrowingRef.current) {
                card3DActive.set(1)
              }
            }
          : undefined,
      )
    },
  )

  const lockIntoTrashWad = useStableCallback(() => {
    if (archiveKey.get() === stackKey || trashThrowingRef.current || trashArmedRef.current) return
    trashArmedRef.current = true
    void One.Haptics.impact('medium')
    const f = lastFingerRef.current
    engage3DCard(1, 1, true, f.x, f.y, pullX.get(), pullY.get())
  })

  const handleCardSnapshot = useStableCallback(
    (image: ImageBitmap, { x: rx, y: ry, width: rw, height: rh }: { x: number; y: number; width: number; height: number }) => {
      if (!pos.trash || trashThrowingRef.current || archiveKey.get() === stackKey) {
        image.close()
        return
      }
      const pulled = computePulledTuckedFrame()
      const seed = Math.floor(Math.random() * 900) + 1
      trashSeedRef.current = seed
      snapshotMetaRef.current = {
        ready: true,
        scale: pulled.scale,
        offsetX: rx + rw * 0.5 - pulled.centerX,
        offsetY: ry + rh * 0.5 - pulled.centerY,
      }
      pos.trash.setCardSnapshot(
        image,
        { x: rx, y: ry, w: rw, h: rh },
        DECK_SHEET_RADIUS * pulled.scale,
        seed,
      )
      // if the user already crossed into the trash drag zone while the snapshot was encoding,
      // engage real 3D deformation immediately on the very next tick!
      const px = pullX.get()
      const py = pullY.get()
      const peek = trashPeekAmount(px, py)
      if (trashArmedRef.current || peek > 0.005) {
        const f = lastFingerRef.current
        const target = trashArmedRef.current ? 1 : trashDragCrumple(px, py)
        engage3DCard(trashArmedRef.current ? 1 : peek, target, trashArmedRef.current, f.x, f.y, px, py)
      }
    },
  )

  const requestCardCapture = useStableCallback(() => {
    if (captureRequested.current || !fillRef.current || !pos.trash || card3DActive.get() !== 0) return
    captureRequested.current = true
    pos.trash.prepare()
    const count = ++captureCount.current
    void UI.captureElement(fillRef.current, {
      rect: { x: 0, y: captureTopPts, width: ef.w, height: tuckedCardH },
    }).then((shot) => {
      if (!shot) return
      if (count === captureCount.current) handleCardSnapshot(shot.image, shot.bounds)
      else shot.image.close()
    })
  })

  // pre-capture the card snapshot, GPU texture, and 3D crumple mesh off the gesture
  // path right after expand settles so pulling into the trash never stalls mid-drag.
  useEffect(() => {
    if (!stackActive || minimized || !contentArmed || !pos.trash) {
      dropCapture()
      snapshotMetaRef.current.ready = false
      return
    }
    const timer = setTimeout(() => {
      if (!trashDragging3DRef.current && !trashThrowingRef.current && pullY.get() === 0) {
        requestCardCapture()
      }
    }, 420)
    return () => clearTimeout(timer)
  }, [contentArmed, minimized, pos.trash, pullY, requestCardCapture, stackActive])

  const handlePull = useStableCallback((x: number, y: number, pivotX: number, pivotY: number) => {
    if (archiveKey.get() === stackKey || trashThrowingRef.current) return
    if (keyboardPullDistance.current > 0 || (pullY.get() === 0 && keyboardVisible.get())) {
      keyboardPullDistance.current = y
      return
    }
    const now = performance.now()
    const fingerX = ef.x + pivotX + x
    const fingerY = frameTop + pivotY + y
    const prevF = lastFingerRef.current
    const dtSec = prevF.t > 0 ? Math.max(0.004, Math.min(0.05, (now - prevF.t) / 1000)) : 0.016
    const instVx = prevF.t > 0 ? (fingerX - prevF.x) / dtSec : 0
    const instVy = prevF.t > 0 ? (fingerY - prevF.y) / dtSec : 0
    smoothVelRef.current = {
      vx: smoothVelRef.current.vx * 0.55 + instVx * 0.45,
      vy: smoothVelRef.current.vy * 0.55 + instVy * 0.45,
    }
    lastFingerRef.current = { x: fingerX, y: fingerY, t: now }

    // once locked into the full 3D UI paper wad, route all finger motion directly to the wad
    if (trashArmedRef.current) {
      engage3DCard(1, 1, true, fingerX, fingerY, x, y)
      return
    }

    // fallback if the user starts dragging before the post-expand pre-capture finishes.
    if (!captureRequested.current && y >= 12 && x <= -4) {
      requestCardCapture()
    }
    Values.batch(() => {
      pullPivotX.set(pivotX)
      pullPivotY.set(pivotY)
      pullX.set(x)
      pullY.set(y)
    })
    if (y >= PULL_DETACH_DISTANCE && !pullDetached.current) {
      pullDetached.current = true
      void One.Haptics.impact('soft')
    } else if (y < PULL_DETACH_DISTANCE * 0.7) {
      pullDetached.current = false
    }
    if (y >= pullMinimizeThreshold && !pullArmed.current) {
      pullArmed.current = true
      void One.Haptics.selection()
    } else if (y < PULL_DETACH_DISTANCE + PULL_MINIMIZE_DISTANCE * 0.75) {
      pullArmed.current = false
    }

    if (pos.trash) {
      if (x < TRASH_PEEK_START_X + 8 && y >= PULL_DETACH_DISTANCE) {
        pos.trash.prepare()
      }
      const peek = trashPeekAmount(x, y)
      const dragCrumple = trashDragCrumple(x, y)
      if (peek > 0.005) {
        if (peek >= TRASH_INSTANT_LOCK_PEEK && snapshotMetaRef.current.ready) {
          if (trashHoldTimerRef.current !== undefined) {
            clearTimeout(trashHoldTimerRef.current)
            trashHoldTimerRef.current = undefined
          }
          lockIntoTrashWad()
          return
        }
        const inZone = isInTrashHoldZone(x, y, trashArmedRef.current)
        if (inZone) {
          if (!trashArmedRef.current && trashHoldTimerRef.current === undefined) {
            trashHoldTimerRef.current = setTimeout(() => {
              trashHoldTimerRef.current = undefined
              lockIntoTrashWad()
            }, TRASH_HOLD_MS)
          }
        } else if (trashHoldTimerRef.current !== undefined) {
          clearTimeout(trashHoldTimerRef.current)
          trashHoldTimerRef.current = undefined
        }
        engage3DCard(peek, dragCrumple, false, fingerX, fingerY, x, y)
      } else {
        if (trashHoldTimerRef.current !== undefined) {
          clearTimeout(trashHoldTimerRef.current)
          trashHoldTimerRef.current = undefined
        }
        if (trashDragging3DRef.current) {
          trashDragging3DRef.current = false
          lastCrumpleTargetRef.current = 0
          clearHideUiKitRaf()
          pos.trash.cancelCardDrag(() => {
            if (!trashDragging3DRef.current && !trashThrowingRef.current) {
              card3DActive.set(0)
            }
          })
        }
      }
    }
  })

  const handlePullRelease = useStableCallback((x: number, y: number, cancelled: boolean) => {
    pullDetached.current = false
    pullArmed.current = false
    if (trashHoldTimerRef.current !== undefined) {
      clearTimeout(trashHoldTimerRef.current)
      trashHoldTimerRef.current = undefined
    }
    const wasTrashArmed = trashArmedRef.current
    const wasDragging3D = trashDragging3DRef.current
    const releaseCrumple = lastCrumpleTargetRef.current
    const hadSnapshot = snapshotMetaRef.current.ready
    trashArmedRef.current = false
    trashDragging3DRef.current = false
    lastCrumpleTargetRef.current = 0
    lastFingerRef.current.t = 0
    smoothVelRef.current = { vx: 0, vy: 0 }
    clearHideUiKitRaf()

    const keyboardDistance = keyboardPullDistance.current
    keyboardPullDistance.current = 0
    const quickThrow =
      wasDragging3D && hadSnapshot && releaseCrumple >= TRASH_QUICK_THROW_MIN_CRUMPLE
    if (
      keyboardDistance === 0 &&
      !cancelled &&
      (wasTrashArmed || quickThrow) &&
      !trashThrowingRef.current &&
      archiveKey.get() !== stackKey &&
      pos.trash
    ) {
      dropCapture()
      snapshotMetaRef.current.ready = false
      trashThrowingRef.current = true
      const alreadyPresented = card3DActive.get() > 0
      const hideUiKitForThrow = () => {
        if (!trashThrowingRef.current) return
        card3DActive.set(1)
        // the throw clears the whole deck: the stack and its backdrop fade as the ball leaves the hand.
        void pos.trashFade.setSource(ease(1, TRASH_FADE_MS))
      }
      if (alreadyPresented) hideUiKitForThrow()
      const finger = lastFingerRef.current
      void One.Haptics.impact('soft')
      pos.trash.launchThrow({
        startX: finger.x,
        startY: finger.y,
        vx: x,
        vy: y,
        onPresented: alreadyPresented ? undefined : hideUiKitForThrow,
        onSettled: () => {
          trashThrowingRef.current = false
          droppedKey.set(stackKey)
          const finish = onCloseAll ?? onArchive ?? onClose
          finish()
        },
      })
      return
    }
    if (wasTrashArmed || wasDragging3D) {
      pos.trash?.cancelCardDrag(() => {
        if (!trashDragging3DRef.current && !trashThrowingRef.current) {
          card3DActive.set(0)
        }
      })
    } else {
      card3DActive.set(0)
    }
    const distance = keyboardDistance || pullY.get()
    const committed = !cancelled && archiveKey.get() !== stackKey &&
      (distance >= pullMinimizeThreshold ||
        (y >= PULL_MINIMIZE_VELOCITY && distance >= PULL_DETACH_DISTANCE + 24))
    if (keyboardDistance > 0) {
      if (committed) dismissKeyboard()
      return
    }
    if (committed) {
      minimizeWith({ x, y })
      return
    }
    if (distance <= 0.5) {
      Values.batch(() => {
        pullX.set(0)
        pullY.set(0)
      })
      return
    }
    // clamp upward fling velocity below the critical overshoot threshold (-wn * distance)
    // so a fast upward flick never slams past zero and rebounds back into pull-tuck.
    const vy = Math.max(y, -Math.min(680, distance * 14))
    const vx = Math.max(-500, Math.min(500, x))
    Values.batch(() => {
      void pullX.setSource(Values.spring(0, { ...PULL_SPRING, velocity: vx }))
      void pullY.setSource(Values.spring(0, { ...PULL_SPRING, velocity: vy }))
    })
  })
  const isTrashLocked = useStableCallback(() => trashArmedRef.current)
  const pullPan = useMemo(
    () =>
      createPipPullGesture({
        enabled: stackActive && !minimized && overscrollMinimize,
        bodyBottom,
        isLocked: isTrashLocked,
        onPull: handlePull,
        onRelease: handlePullRelease,
      }),
    [bodyBottom, handlePull, handlePullRelease, isTrashLocked, minimized, overscrollMinimize, stackActive]
  )
  const pageRef = useGesture(Gestures.race(pullPan, rowPan))
  const setFill = useCallback(
    (element: Element | null) => {
      fillRef.current = element
      pageRef(element)
    },
    [pageRef]
  )

  const expand = useCallback(() => {
    expandedAtRef.current = Date.now()
    onInteract?.()
    const currentHidden = hiddenSide.get()
    Values.batch(() => {
      pullY.set(0)
      pullX.set(0)
      if (currentHidden !== HIDDEN_NONE) {
        returnHiddenSide.set(currentHidden)
        hiddenSide.set(HIDDEN_NONE)
      }
      morphTo(0)
    })
    setMinimized(false)
  }, [hiddenSide, morphTo, onInteract, pullX, pullY, returnHiddenSide])

  const pendingTap = useRef<ReturnType<typeof setTimeout> | undefined>(undefined)
  const expandCurrent = useStableCallback(() => {
    if (stackActive) expand()
  })
  const expandFromTap = useCallback(() => {
    if (pendingTap.current !== undefined) return
    pendingTap.current = setTimeout(() => {
      pendingTap.current = undefined
      expandCurrent()
    }, 0)
  }, [expandCurrent])
  useEffect(() => () => clearTimeout(pendingTap.current), [])

  const lastExpandTrigger = useRef(expandTrigger ?? 0)
  useEffect(() => {
    if (expandTrigger === undefined || expandTrigger === lastExpandTrigger.current) return
    lastExpandTrigger.current = expandTrigger
    if (stackActive) expand()
  }, [expand, expandTrigger, stackActive])

  const lastMinimizeTrigger = useRef(minimizeTrigger ?? 0)
  useEffect(() => {
    if (minimizeTrigger === undefined || minimizeTrigger === lastMinimizeTrigger.current) return
    lastMinimizeTrigger.current = minimizeTrigger
    if (stackActive && !minimized) minimize()
  }, [minimize, minimizeTrigger, minimized, stackActive])

  const handleBackdropDismiss = useCallback(() => {
    if (Date.now() - expandedAtRef.current < 260) return
    minimize()
  }, [minimize])

  // the tuck collapses the fan flat, animated so the flatten rides out with the
  // slide rather than snapping the instant the gesture commits.
  const [fanCollapse] = useState(() => Values.value(hiddenSide.get() === HIDDEN_NONE ? 0 : 1))
  useEffect(() => {
    let target = fanCollapse.get()
    return hiddenSide.subscribe(() => {
      const next = hiddenSide.get() === HIDDEN_NONE ? 0 : 1
      if (next === target) return
      target = next
      void fanCollapse.setSource(Values.spring(next, DOCK_MORPH_SPRING))
    })
  }, [fanCollapse, hiddenSide])

  // animate the card's alignment within the MINI_W x MINI_H dock box along the
  // same dock spring as cornerX/cornerY so tucking or crossing edges never jumps
  // by (MINI_W - miniWidth) on the release frame.
  const [alignRightAnim] = useState(() =>
    Values.value(
      Number(hiddenSide.get() === HIDDEN_LEFT || (hiddenSide.get() === HIDDEN_NONE && dockedCorner.get().endsWith('r')))
    )
  )
  const [alignBottomAnim] = useState(() => Values.value(Number(dockedCorner.get().startsWith('b'))))
  useEffect(() => {
    let hydrated = isHydrated.get() > 0
    let rightTarget = alignRightAnim.get()
    let bottomTarget = alignBottomAnim.get()
    const sync = (snap: boolean) => {
      const hidden = hiddenSide.get()
      const corner = dockedCorner.get()
      const nextRight = Number(hidden === HIDDEN_LEFT || (hidden === HIDDEN_NONE && corner.endsWith('r')))
      const nextBottom = Number(corner.startsWith('b'))
      if (nextRight !== rightTarget) {
        rightTarget = nextRight
        if (snap) alignRightAnim.set(nextRight)
        else void alignRightAnim.setSource(Values.spring(nextRight, DOCK_SPRING))
      }
      if (nextBottom !== bottomTarget) {
        bottomTarget = nextBottom
        if (snap) alignBottomAnim.set(nextBottom)
        else void alignBottomAnim.setSource(Values.spring(nextBottom, DOCK_SPRING))
      }
    }
    const onState = () => sync(!hydrated)
    const unsubHidden = hiddenSide.subscribe(onState)
    const unsubCorner = dockedCorner.subscribe(onState)
    const unsubHydrated = isHydrated.subscribe(() => {
      if (!hydrated && isHydrated.get() > 0) {
        hydrated = true
        sync(true)
      }
    })
    onState()
    return () => {
      unsubHidden()
      unsubCorner()
      unsubHydrated()
    }
  }, [alignBottomAnim, alignRightAnim, dockedCorner, hiddenSide, isHydrated])

  // Keep `panEnabled: stackActive` and `tapEnabled: true` (touch hit-testing is
  // gated by the docked hit area's `pointer-events`) so expanding or minimizing
  // never remounts the pan/tap recognizers. docked, the whole card is the dock's
  // to drag; expanded, the content has every touch and the throw lives on the
  // edge handles.
  const dockRef = useGesture(
    useFloatingDock({
      pos,
      screen,
      dockInsets,
      panEnabled: stackActive,
      tapEnabled: true,
      stackActive,
      onActivate: onStackActivate,
      onInteract,
      onFrontTap: expandFromTap,
    })
  )

  const motion = useMemo(() => {
    const { abs, add, clamp, derive, divide, exp, greaterThan, max, multiply, subtract, value } = Values
    const mix = (from: number | Value<number>, to: number | Value<number>, amount: Value<number>) =>
      add(from, multiply(subtract(to, from), amount))
    const step = derive(() => rowStepForKey(stackKey, order.get(), frontIndex.get()))
    const presented = derive(() => Number(step.get() === 0))
    const previousBehind = derive(() => Number(step.get() === -1))
    const nextBehind = derive(() => Number(step.get() === 1))
    const canShowPrevious = derive(() => Number(order.get().length > 2))
    const movingRight = greaterThan(pageX, 0)
    const movingLeft = greaterThan(0, pageX)
    const towardsPrevious = multiply(canShowPrevious, movingRight)
    const behind = mix(nextBehind, previousBehind, towardsPrevious)
    const nextRear = derive(() => {
      const keys = order.get()
      return Number(keys.length > 2 && keys[(frontIndex.get() + 2) % keys.length] === stackKey)
    })
    const archiveRunning = derive(() => Number(archiveKey.get() !== NO_ARCHIVE_KEY))
    const closingForward = multiply(archiveRunning, subtract(1, max(movingLeft, movingRight)))
    const revealingNextRear = multiply(nextRear, max(movingLeft, closingForward))
    const dockedEntry = multiply(clamp(frontMorph, 0, 1), subtract(1, clamp(frontEnter, 0, 1)))
    const outgoingFront = derive(() => Number(entryDockCards.get()[0] === stackKey))
    const outgoingPeek = multiply(multiply(nextRear, dockedEntry), derive(() => Number(entryDockCards.get()[1] === stackKey)))
    // the peek follows the drag's progress, including a canceled throw.
    const rearReveal = clamp(multiply(subtract(archiveProgress, 0.15), 2.4), 0, 1)
    const archiveMatches = derive(() => Number(archiveKey.get() === stackKey))
    const progress = returning ? value(0) : multiply(archiveMatches, archiveProgress)
    const advance = multiply(behind, multiply(archiveRunning, archiveProgress))

    // drive active vs behind morph from the live UI-thread `presented` node so
    // promoting the arriving card on close never tears down and rebuilds the
    // card's entire one/values motion graph.
    const morph = mix(multiply(mini, frontMorph), clamp(mini, 0, 1), presented)
    const expanded = subtract(1, morph)
    // the pull carries the whole expanded stack; cards behind ride it while the deck is open.
    const pulled = add(presented, multiply(subtract(1, presented), expanded))
    const pullStage = multiply(expanded, clamp(multiply(pullY, 1 / PULL_DETACH_DISTANCE), 0, 1))
    // stage 1: top header and bottom action band slide under the card body before
    // the card itself detaches, avoiding an abrupt jump at the top of a scroll.
    const pullTuck = multiply(presented, pullStage)
    const engagedPull = max(subtract(pullY, PULL_DETACH_DISTANCE), 0)
    const pullProgress = multiply(pulled, pipPullProgress(engagedPull))
    const headerTuck = Math.min(headerH, 40)
    const footerTuck = Math.min(footerH, 40)
    const excess = max(subtract(engagedPull, FREE_PULL), 0)
    const pullTravel = add(
      multiply(pullStage, 4),
      multiply(
        pulled,
        add(
          subtract(engagedPull, excess),
          multiply(RUBBER_BAND, subtract(1, exp(multiply(excess, -1 / RUBBER_BAND))))
        )
      )
    )
    const pullDrift = multiply(pulled, multiply(pullX, multiply(0.28, pullStage)))
    const px = multiply(presented, pageX)
    const py = multiply(presented, pageY)
    const pxNorm = clamp(multiply(px, 1 / screen.w), -1, 1)
    const pyNorm = clamp(multiply(py, 1 / screen.h), -1, 1)
    const expX = add(ef.x, px)
    const expY = add(frameTop, multiply(py, 0.35))
    const behindActive = add(subtract(behind, advance), revealingNextRear)
    // lift the whole header by the same amount even when its title wraps.
    const expandedStackLift = multiply(behindActive, -STACK_PEEK_LIFT)
    const dockSpread = multiply(
      subtract(1, clamp(fanCollapse, 0, 1)),
      subtract(1, max(multiply(advance, closingForward), multiply(outgoingFront, dockedEntry))),
    )
    const stack = derive(() => stackOffsetForStep(revealingNextRear.get() || outgoingPeek.get() ? 1 : step.get(), 0, dockedCorner.get()))
    const lift = dockLiftValue(dockedCorner, composerLift)
    const dockedX = add(add(cornerX, dragX), multiply(derive(() => stack.get().x), dockSpread))
    const dockedY = subtract(add(add(cornerY, dragY), multiply(derive(() => stack.get().y), dockSpread)), lift)
    const closing = multiply(archiveMatches, closeProgress)
    const poof = pipPoof(closing)
    const pageProgress = subtract(progress, closing)
    const slide = subtract(multiply(pageProgress, ARCHIVE_SLIDE_X), dockInsets.left)
    const x = add(mix(expX, add(dockedX, multiply(alignRightAnim, MINI_W - miniWidth)), morph), slide)
    const y = mix(expY, add(dockedY, multiply(alignBottomAnim, MINI_H - miniHeight)), morph)

    const positioned = dockPositionedValue({ isHydrated, cornerX, cornerY })
    const dockHidden = multiply(greaterThan(morph, 0.5), subtract(1, positioned))
    const thrown = greaterThan(max(abs(px), abs(py)), 0)
    const uiCardVisible = multiply(subtract(1, card3DActive), subtract(1, trashFade))
    const fade = multiply(
      multiply(poof.opacity, uiCardVisible),
      subtract(1, multiply(subtract(1, thrown), pageProgress)),
    )
    const rearVisibility = add(behind, max(multiply(revealingNextRear, rearReveal), outgoingPeek))
    const opacity = multiply(add(presented, rearVisibility), multiply(subtract(1, dockHidden), fade))

    const behindScale = subtract(1, multiply(behindActive, multiply(expanded, STACK_PEEK_SHRINK)))
    const baseScale = multiply(mix(1, miniScale, morph), behindScale)
    const shrink = multiply(baseScale, multiply(pullProgress, 0.18))
    const scale = subtract(baseScale, shrink)
    const pop = multiply(scale, poof.expansion)
    const finalScale = add(scale, pop)
    const cutoff = multiply(bodyCutoff, morph)
    const bodyHeight = subtract(ef.h, cutoff)
    const sheetHeight = subtract(frameH, cutoff)
    const tuckedSheetHeight = subtract(sheetHeight, multiply(pullTuck, headerTuck + footerTuck))
    const radius = add(PIP_BODY_RADIUS, multiply(pullProgress, 22))
    const chromeOpacity = multiply(presented, expanded)
    const notDropped = derive(() => Number(droppedKey.get() !== stackKey))
    // a right throw (or either way in a two-card deck) returns the outgoing
    // card behind the new front. reveal its chrome before it finishes leaving.
    const pagingBack = multiply(presented, add(movingRight, multiply(movingLeft, subtract(1, canShowPrevious))))
    const heldPeek = multiply(nextBehind, subtract(1, notDropped))
    // compensate for overlapping translucent glass during the exchange.
    const previewGlassOpacity = divide(subtract(1, returningPeekBlend), subtract(1, multiply(0.5, returningPeekBlend)))
    return {
      card: {
        x: add(
          add(x, pullDrift),
          add(multiply(shrink, pullPivotX), multiply(subtract(scale, 1), ef.w / 2)),
        ),
        y: add(
          add(add(add(y, multiply(expandedStackLift, expanded)), pullTravel), poof.drop),
          add(multiply(shrink, pullPivotY),
            add(multiply(subtract(finalScale, 1), frameH / 2), multiply(pop, multiply(sheetHeight, -0.5))))
        ),
        scale: finalScale,
        rotate: add(
          multiply(multiply(pxNorm, THROW_TILT), expanded),
          multiply(behindActive, multiply(expanded, STACK_PEEK_TILT)),
        ),
        rotateY: multiply(multiply(pxNorm, THROW_TILT_Y), expanded),
        rotateX: multiply(multiply(pyNorm, -THROW_TILT_X), expanded),
        opacity,
      },
      sheet: {
        y: multiply(pullTuck, headerTuck),
        // scale the glass sheet on the compositor so pulling down never triggers
        // per-frame layout or UISDFView relayout passes.
        scaleY: max(0.01, divide(tuckedSheetHeight, frameH)),
      },
      header: {
        y: multiply(pullTuck, headerTuck),
        opacity: subtract(1, multiply(pullTuck, 0.92)),
      },
      bodyClip: { height: bodyHeight, borderRadius: radius },
      bodySurface: { height: bodyHeight, opacity: expanded, borderRadius: radius },
      dockGesture: { height: subtract(bodyBottom, cutoff) },
      footer: {
        // shift the footer on the compositor instead of animating layout `top`
        // (static style already anchors top at bodyBottom).
        y: subtract(multiply(pullTuck, -footerTuck), cutoff),
        opacity: subtract(1, multiply(pullTuck, 0.65)),
      },
      dropped: { opacity: add(notDropped, multiply(heldPeek, returningPeekBlend)) },
      returningPeek: {
        x: value(ef.x - dockInsets.left - STACK_PEEK_SHRINK * ef.w / 2),
        y: value(frameTop - STACK_PEEK_LIFT - STACK_PEEK_SHRINK * frameH / 2),
        scale: value(1 - STACK_PEEK_SHRINK),
        rotate: value(STACK_PEEK_TILT),
        opacity: multiply(
          add(multiply(pagingBack, rearReveal), multiply(heldPeek, previewGlassOpacity)),
          subtract(1, frontMorph)
        ),
      },
      scrim: {
        opacity: multiply(expanded, multiply(behindActive, BEHIND_SCRIM)),
        height: bodyHeight,
        borderRadius: radius,
      },
      compactBand: { opacity: multiply(presented, morph) },
      expandedChrome: { opacity: chromeOpacity },
      throwHandles: { opacity: multiply(presented, clamp(subtract(1, multiply(morph, 4)), 0, 1)) },
    }
  }, [
    alignBottomAnim,
    alignRightAnim,
    archiveKey,
    archiveProgress,
    closeProgress,
    card3DActive,
    bodyBottom,
    bodyCutoff,
    composerLift,
    cornerX,
    cornerY,
    dockInsets.left,
    dockedCorner,
    dragX,
    dragY,
    droppedKey,
    ef,
    fanCollapse,
    footerH,
    frameH,
    frameTop,
    frontIndex,
    frontMorph,
    frontEnter,
    entryDockCards,
    headerH,
    isHydrated,
    mini,
    order,
    pageX,
    pageY,
    pullX,
    pullY,
    returningPeekBlend,
    returning,
    trashFade,
    pullPivotX,
    pullPivotY,
    miniHeight,
    miniScale,
    miniWidth,
    screen.h,
    screen.w,
    stackKey,
  ])

  const approvalLabel =
    typeof expandedTitle === 'string'
      ? expandedTitle
      : expandedTitle
        ? [expandedTitle.title, expandedTitle.subtitle].filter(Boolean).join(' — ')
        : ''

  // the deck keeps its action and reply state when the presented card changes;
  // publish in layout phase so the band never paints an empty frame during a handoff.
  useLayoutEffect(() => {
    if (!stackActive || !setPresentedActions) return
    const subject = bandChatSessionId && approvalLabel ? sharedItemSubject(approvalLabel, instanceKey) : undefined
    const actions: PipDeckActions = {
      minimize,
      zoomBack: zoomSource ? zoomBack : undefined,
      closeLabel,
      archiveLabel,
      chatSessionId: bandChatSessionId,
      subject,
      approvalMessage: bandApprovalMessage ?? (subject ? `I approve this ${subject}.` : undefined),
      rejectionMessage: bandApprovalMessage ? 'Rejected.' : subject ? `I reject this ${subject}.` : undefined,
      reply: bandReply,
      replyReady: bandReplyReady,
      replyOnly: bandReplyOnly,
      getPlaybackTime: bandGetPlaybackTime,
      onSave: canSave ? save : undefined,
      saved,
      iconColor: bandIconColor,
      onDownload,
      copyText,
      onOpen,
      openLabel,
      browser: bandBrowser,
    }
    setPresentedActions(actions)
    // the incoming card can publish before the outgoing card cleans up.
    return () => setPresentedActions((current) => current === actions ? null : current)
  }, [
    stackActive,
    setPresentedActions,
    minimize,
    zoomSource,
    zoomBack,
    closeLabel,
    archiveLabel,
    bandChatSessionId,
    approvalLabel,
    instanceKey,
    bandIconColor,
    bandApprovalMessage,
    bandReply,
    bandReplyReady,
    bandReplyOnly,
    bandGetPlaybackTime,
    canSave,
    save,
    saved,
    onDownload,
    copyText,
    onOpen,
    openLabel,
    bandBrowser,
  ])


  // the keyboard lifts the reply composer but the card stays put, so content
  // also clears the part of the card the keyboard covers to scroll to its end.
  const [keyboardTop, setKeyboardTop] = useState(Infinity)
  useEffect(() => {
    if (!stackActive || minimized) {
      setKeyboardTop(Infinity)
      return
    }
    const show = onMobileKeyboardEvent('keyboardWillShow', (e) => setKeyboardTop(e.endCoordinates.screenY))
    const hide = onMobileKeyboardEvent('keyboardWillHide', () => setKeyboardTop(Infinity))
    return () => {
      show()
      hide()
    }
  }, [minimized, stackActive])
  const keyboardOverlap = minimized ? 0 : Math.max(0, ef.y + ef.h - keyboardTop)

  const renderedChildren = useMemo(
    () => (showBody ? children({ minimize, archive, minimized: false }) : null),
    [archive, children, minimize, showBody]
  )
  const live = minimized ? 'none' : 'auto'
  const viewportStyle = { left: dockInsets.left, right: dockInsets.right }
  const cardStyle = { width: ef.w, height: frameH }
  const sheetStyle = { height: frameH, borderRadius: DECK_SHEET_RADIUS, overflow: 'hidden' } as const
  const headerStyle = { height: headerH }
  const surfaceStyle = { top: headerH, height: ef.h, borderRadius: PIP_BODY_RADIUS }
  const compactHeader = deckActionsCompact(screen)
  const deckHeader = expandedHeader && expandedTitle ? (
    <PipDeckHeader
      title={expandedTitle}
      sessionId={bandChatSessionId}
      sharedAtMs={sharedAtMs}
      compact={compactHeader}
    />
  ) : null
  const returningPeek = presentedOnce && expandedTree && deckExpanded && stackCount > 1 ? (
    <div className="tm-pip-host" style={{ zIndex: baseZ - 3 }} aria-hidden>
      <div className="tm-pip-viewport" style={viewportStyle}>
        <div className="tm-pip-card" style={cardStyle} motion={motion.returningPeek}>
          <PipSheetShadow height={frameH} />
          <div
            className="tm-pip-sheet"
            style={{
              ...sheetStyle,
              backgroundColor: dark ? 'rgba(56, 56, 62, 0.46)' : 'rgba(255, 255, 255, 0.65)',
              borderWidth: 1,
              borderStyle: 'solid',
              borderColor: dark ? 'rgba(255, 255, 255, 0.14)' : 'rgba(0, 0, 0, 0.08)',
            }}
          />
          {deckHeader ? <div className="tm-pip-sheet-header" style={headerStyle}>{deckHeader}</div> : null}
          <div className="tm-pip-content-surface" style={surfaceStyle} />
          <div className="tm-pip-scrim" style={{ ...surfaceStyle, opacity: BEHIND_SCRIM }} />
        </div>
      </div>
    </div>
  ) : null

  const card = (
    <div
      className="tm-pip-host"
      style={{ zIndex: baseZ - stackDepth }}
      motion={motion.dropped}
      aria-modal={!minimized && stackActive}
    >
      {stackActive && !minimized
        ? dismissRegions.map((region, index) => (
            <div
              key={index}
              className="tm-pip-dismiss"
              style={{ ...region, pointerEvents: live }}
              onClick={handleBackdropDismiss}
              aria-hidden
            />
          ))
        : null}

      <div className="tm-pip-viewport" style={viewportStyle}>
        <div className="tm-pip-card" style={cardStyle} motion={motion.card}>
          <div className="tm-pip-entry" style={genie?.kind === 'rect' ? { transformOrigin: 'top center' } : undefined} motion={enterMotion}>
            <PipSheetShadow height={frameH} motion={motion.sheet} />
            <div className="tm-pip-entry" style={clipping ? ENTRY_CLIP : undefined}>
            <div ref={setFill} className="tm-pip-fill" motion={enterContentsMotion}>
              <div
                className="tm-pip-sheet"
                style={{
                  ...sheetStyle,
                  backgroundColor: showSheet ? undefined : dark ? 'rgba(56, 56, 62, 0.46)' : 'rgba(255, 255, 255, 0.65)',
                  borderWidth: showSheet ? 0 : 1,
                  borderStyle: 'solid',
                  borderColor: dark ? 'rgba(255, 255, 255, 0.14)' : 'rgba(0, 0, 0, 0.08)',
                }}
                motion={motion.sheet}
              >
                {showSheet ? <PipSheetGlass /> : null}
              </div>
              {expandedTitle && showSheet ? (
                <div className="tm-pip-sheet-header" style={headerStyle} motion={motion.header} aria-hidden={!stackActive}>
                  {deckHeader ?? <PipDockedHeader title={expandedTitle} compact={compactHeader} />}
                </div>
              ) : null}
              {expandedHeader ? (
                <div className="tm-pip-sheet" style={{ ...sheetStyle, zIndex: 2 }}>
                  <div className="tm-pip-content-surface" style={surfaceStyle} motion={motion.bodySurface} />
                </div>
              ) : null}
              {showBody ? (
                <div className="tm-pip-clip" style={surfaceStyle} motion={motion.bodyClip}>
                  <div
                    className="tm-pip-content"
                    style={{ width: ef.w, height: ef.h, paddingBottom: keyboardOverlap, pointerEvents: contentArmed ? 'auto' : 'none' }}
                  >
                    {renderedChildren}
                  </div>
                  {stackActive && expandedTree && contentControls ? (
                    <div className="tm-pip-content-controls" motion={motion.expandedChrome}>
                      <div className="tm-pip-pass" style={{ pointerEvents: contentArmed ? 'auto' : 'none' }}>
                        {contentControls}
                      </div>
                    </div>
                  ) : null}
                  {stackActive && !minimized && stackCount > 1 ? (
                    <div className="tm-pip-throw-layer" motion={motion.throwHandles}>
                      <div className="tm-pip-edge" style={{ left: 0, width: THROW_EDGE, height: THROW_EDGE_HEIGHT, pointerEvents: live }} aria-hidden />
                      <div className="tm-pip-edge" style={{ right: 0, width: THROW_EDGE, height: THROW_EDGE_HEIGHT, pointerEvents: live }} aria-hidden />
                      <div className="tm-pip-corner" style={{ left: 0, width: THROW_CORNER, height: THROW_CORNER, pointerEvents: live }} aria-hidden />
                      <div className="tm-pip-corner" style={{ right: 0, width: THROW_CORNER, height: THROW_CORNER, pointerEvents: live }} aria-hidden />
                    </div>
                  ) : null}
                </div>
              ) : null}
              {!stackActive && expandedHeader ? <div className="tm-pip-scrim" style={{ top: headerH }} motion={motion.scrim} /> : null}
              {stackActive ? (
                <>
                  <div className="tm-pip-sheet-footer" style={{ top: bodyBottom, height: footerH }} motion={motion.footer}>
                    {expandedTree ? (
                      <PortalHost
                        name={pipDeckHost(stackKey, 'actions')}
                        style={{ position: 'absolute', top: 0, left: 0, width: ef.w, height: footerH }}
                      />
                    ) : null}
                    <div
                      className="tm-pip-dock-actions"
                      style={{ pointerEvents: minimized ? 'auto' : 'none' }}
                      motion={motion.compactBand}
                      aria-hidden={!minimized}
                    >
                      <div className="tm-pip-dock-action" role="button" aria-label={onPrevious ? 'Next floating card' : 'Expand floating card'} onClick={onPrevious ?? expandFromTap}>
                        {onPrevious ? <ChevronLeft size={dockIconSize} color={color12} /> : <ChevronUp size={dockIconSize} color={color12} />}
                      </div>
                      <div className="tm-pip-dock-divider" aria-hidden />
                      <PipDockClose label={closeLabel} onClose={close} onCloseAll={onCloseAll} live={minimized} color={color12} size={dockIconSize} />
                    </div>
                  </div>
                  {/* keep the composer's keyboard geometry in screen coordinates. */}
                  {expandedTree ? (
                    <PortalHost
                      name={pipDeckHost(stackKey, 'reply')}
                      style={{ position: 'absolute', top: headerH - ef.y, left: -ef.x, width: screen.w, height: screen.h, zIndex: 4 }}
                    />
                  ) : null}
                  {!minimized && stackCount > 1 ? <ThrowBadges pos={pos} /> : null}
                </>
              ) : null}
              <div
                ref={dockRef}
                className="tm-pip-dock-gesture"
                style={{ height: bodyBottom, pointerEvents: minimized ? 'auto' : 'none' }}
                motion={motion.dockGesture}
              />
            </div>
            </div>
          </div>
        </div>
      </div>
    </div>
  )
  return <>{returningPeek}{card}</>
})

