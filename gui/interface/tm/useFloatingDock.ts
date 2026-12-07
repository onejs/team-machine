import { Values } from 'one/values'
import { Gestures } from 'one/gestures'
import { useMemo } from 'react'
import {
  HIDDEN_NONE,
  type Corner,
  type HiddenSide,
  type Point,
  bottomDockLift,
  cornerOrigin,
  hiddenSideForDockedSideRelease,
  nearestCorner,
  projectPoint,
  shouldRevealHiddenSide,
} from './floatingCardGeometry'
import {
  DOCK_SPRING,
  MINI_H,
  MINI_MARGIN,
  MINI_W,
  computeTuckedSlotTarget,
  type FloatingDockConfig,
  type FloatingPipStackPosition,
} from './floatingPipStack'

// One docked pan/tap for the WHOLE deck. Every card (site/file/share + the session
// terminal/chat card) drives the same shared position through this hook, so a drag
// on the front card moves the entire deck together and every card snaps/tucks with
// identical feel. Extracted from the site card so there is exactly ONE copy of the
// two-step edge-tuck (dock-then-offscreen) + corner-snap logic.
const EDGE_DISMISS_OVERSHOOT = 32
const EDGE_REVEAL_DISTANCE = 44
const EDGE_REVEAL_VELOCITY = 650
const PROJECT_LOOKAHEAD = 0.1

export function dockLiftValue(
  corner: FloatingPipStackPosition['dockedCorner'],
  lift: FloatingPipStackPosition['composerLift']
) {
  const { add, derive, multiply } = Values
  const left = derive(() => Number(corner.get() === 'bl'))
  const right = derive(() => Number(corner.get() === 'br'))
  return add(multiply(left, lift.left), multiply(right, lift.right))
}

// 1 once the deck's corner has hydrated from storage and received its settled layout.
// a cold-launched card stays at opacity 0 until then, so a persisted non-default
// corner never flashes the default 'tr' frame first.
export function dockPositionedValue(pos: Pick<FloatingPipStackPosition, 'isHydrated' | 'cornerX' | 'cornerY'>) {
  const { greaterThan, multiply } = Values
  return multiply(
    greaterThan(pos.isHydrated, 0),
    multiply(greaterThan(pos.cornerX, -900), greaterThan(pos.cornerY, -900))
  )
}

export function useFloatingDock(cfg: FloatingDockConfig) {
  const { pos, screen, dockInsets, panEnabled, tapEnabled, stackActive, onActivate, onInteract, onFrontTap } = cfg
  const { cornerX, cornerY, dragX, dragY, hiddenSide, returnHiddenSide, dockedCorner, composerLift, tuckedTargetStoredY } = pos

  return useMemo(() => {
    const pan = Gestures.pan({
      enabled: panEnabled,
      minDist: 1,
      outputs: { translationX: dragX, translationY: dragY },
      onStart: () => onInteract?.(),
      onEnd: (event, success) => {
        if (!success) {
          Values.batch(() => {
            dragX.set(0)
            dragY.set(0)
          })
          return
        }
        // a release reads where the card is drawn. a bottom-docked deck is drawn
        // composerLift above its stored corner (it rides above the composer), so
        // the release point, the corner choice and the tuck clamp all work in
        // drawn coordinates, against corners lifted the same way, and the stored
        // position adds the lift back for a bottom corner. reading the stored
        // corner instead snapped a drop near the composer to the wrong corner
        // and jumped the card by the lift.
        const { translation, velocity } = event
        const lifts = composerLift.get()
        const lift = bottomDockLift(dockedCorner.get(), lifts.left, lifts.right)
        const drawn = { ...dockInsets, bottom: dockInsets.bottom + lift }
        const releaseX = cornerX.get() + dragX.get()
        const releaseY = cornerY.get() + dragY.get() - lift
        const side = hiddenSide.get()
        Values.batch(() => {
          dragX.set(0)
          dragY.set(0)
          const settle = (corner: Corner, target: Point, tucked = false) => {
            const add = bottomDockLift(corner, lifts.left, lifts.right)
            if (tucked) tuckedTargetStoredY.set(target.y + add)
            else returnHiddenSide.set(HIDDEN_NONE)
            cornerX.set(releaseX)
            cornerY.set(releaseY + add)
            void cornerX.setSource(Values.spring(target.x, { ...DOCK_SPRING, velocity: velocity.x }))
            void cornerY.setSource(Values.spring(target.y + add, { ...DOCK_SPRING, velocity: velocity.y }))
          }
          const settleToSlot = (targetSide: HiddenSide) => {
            const slot = computeTuckedSlotTarget(pos, targetSide, screen, dockInsets, releaseY)
            hiddenSide.set(targetSide)
            returnHiddenSide.set(HIDDEN_NONE)
            dockedCorner.set(slot.corner)
            settle(slot.corner, { x: slot.x, y: slot.drawnY }, true)
          }
          const settleToCorner = (corner: Corner) => {
            dockedCorner.set(corner)
            const add = bottomDockLift(corner, lifts.left, lifts.right)
            const target = cornerOrigin(corner, screen, dockInsets, MINI_W, MINI_H, MINI_MARGIN, add)
            settle(corner, { x: target.x, y: target.y - add })
          }
          const center = { x: releaseX + MINI_W / 2, y: releaseY + MINI_H / 2 }
          const projected = projectPoint(center, velocity, PROJECT_LOOKAHEAD)

          if (side !== HIDDEN_NONE) {
            if (shouldRevealHiddenSide(side, translation.x, velocity.x, EDGE_REVEAL_DISTANCE, EDGE_REVEAL_VELOCITY)) {
              hiddenSide.set(HIDDEN_NONE)
              settleToCorner(nearestCorner(projected, screen, dockInsets, MINI_W, MINI_H, MINI_MARGIN, lifts.left, lifts.right))
              return
            }
            settleToSlot(side)
            return
          }

          const hiddenTargetSide = hiddenSideForDockedSideRelease(
            dockedCorner.get(),
            { x: releaseX, y: releaseY },
            projected,
            screen,
            drawn,
            MINI_W,
            EDGE_DISMISS_OVERSHOOT
          )
          if (hiddenTargetSide !== HIDDEN_NONE) {
            settleToSlot(hiddenTargetSide)
            return
          }

          // where the finger lets go picks the corner. Projection is reserved for
          // the deliberate off-edge tuck above, so an ordinary move only re-docks.
          settleToCorner(nearestCorner(center, screen, dockInsets, MINI_W, MINI_H, MINI_MARGIN, lifts.left, lifts.right))
        })
      },
    })

    const tap = Gestures.tap({
      enabled: tapEnabled,
      maxDist: 10,
      onEnd: (_event, success) => {
        if (!success) return
        // a tap on a back card runs its activate: the session deck rises over the
        // shares; a share deck's back card does nothing (it cycles by Next only).
        if (!stackActive) {
          onActivate?.()
          return
        }
        onInteract?.()
        // a tucked-away card pops back to its nearest corner first.
        if (hiddenSide.get() !== HIDDEN_NONE) {
          // drawn coordinates, as in the pan's release above.
          const lifts = composerLift.get()
          const drawnY = cornerY.get() - bottomDockLift(dockedCorner.get(), lifts.left, lifts.right)
          const center = { x: cornerX.get() + MINI_W / 2, y: drawnY + MINI_H / 2 }
          const corner = nearestCorner(center, screen, dockInsets, MINI_W, MINI_H, MINI_MARGIN, lifts.left, lifts.right)
          const add = bottomDockLift(corner, lifts.left, lifts.right)
          const target = cornerOrigin(corner, screen, dockInsets, MINI_W, MINI_H, MINI_MARGIN, add)
          Values.batch(() => {
            hiddenSide.set(HIDDEN_NONE)
            dockedCorner.set(corner)
            dragX.set(0)
            dragY.set(0)
            cornerY.set(drawnY + add)
            void cornerX.setSource(Values.spring(target.x, DOCK_SPRING))
            void cornerY.setSource(Values.spring(target.y, DOCK_SPRING))
          })
          return
        }
        // tapping anywhere on the front card opens / focuses it; the band's
        // Next button is the one way to cycle the docked deck.
        onFrontTap?.()
      },
    })

    return Gestures.exclusive(pan, tap)
  }, [panEnabled, tapEnabled, stackActive, screen, dockInsets, cornerX, cornerY, dragX, dragY, hiddenSide, returnHiddenSide, dockedCorner, composerLift, tuckedTargetStoredY, pos, onActivate, onInteract, onFrontTap])
}
