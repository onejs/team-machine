import { One, style, useSafeAreaInsets } from 'one'
import { iOS } from 'one/ios'
import * as UI from 'one/ui'
import { useCallback, useLayoutEffect, useState, useSyncExternalStore, type ReactNode } from 'react'
import { column, fill } from '~/interface/layout'
import { useOpenInvite } from '~/features/tm/access/links.native'
import { useWhatsNewOpen } from '~/interface/platform/ota-update-notification'
import { Portal, PortalHost } from '~/interface/platform/overlayPortals'
import { useFloatingPip, usePipSheetAvoidance } from '~/interface/tm/FloatingPip'
import { dismissMobileKeyboard } from '~/interface/tm/mobile/keyboardControl'
import { usePipOverlayModal } from '~/interface/tm/SharedMobileComposer'
import { useStableCallback } from '~/interface/tm/useStableCallback'
import { dismissExpandedPipCards } from '../pipDismiss'
import { useDockBesideChat } from './dockSheetColumn'
import { useDockSheetPlacement } from './dockSheetPlacement'
import { SheetSides } from '~/interface/platform/SheetSides'

// the phone's one bottom sheet. it is presented once above the root stack, so
// moving between Home's places and a chat never dismisses or re-presents it:
// the screen in front renders its dock into the sheet through DockSheetContent
// and both share one height.
const Swift = iOS
const HOST = 'team-machine-dock-sheet'
const BAR_TOP = 5
const BAR_HEIGHT = 44
const BAR_BOTTOM = 4
export const DOCK_SHEET_MIN_HEIGHT = BAR_TOP + BAR_HEIGHT + BAR_BOTTOM
export const DOCK_SHEET_MIN = { height: DOCK_SHEET_MIN_HEIGHT } as const
const DETENTS = [DOCK_SHEET_MIN, 'medium', 'large'] as const
// over the open Duo's list the resting sheet is as tall as the composer beside it
const COLUMN_MIN_HEIGHT = 47
const COLUMN_DETENTS = [{ height: COLUMN_MIN_HEIGHT }, 'medium', 'large'] as const
export type DockSheetDetent = (typeof DETENTS)[number]
// the native sheet reports its height detent as a fresh object
const canonical = (detent: DockSheetDetent): DockSheetDetent =>
  typeof detent === 'object' ? DOCK_SHEET_MIN : detent

let detent: DockSheetDetent = DOCK_SHEET_MIN
type DockOwner = { name: string; openRoute: (route: string) => boolean }
// the screens holding the sheet, the front one last
let owners: readonly DockOwner[] = []
const listeners = new Set<() => void>()
const emit = () => listeners.forEach((listener) => listener())
const subscribe = (listener: () => void) => {
  listeners.add(listener)
  return () => void listeners.delete(listener)
}
const readDetent = () => detent
const readFront = () => owners.at(-1)?.name

export function setDockSheetDetent(next: DockSheetDetent | ((current: DockSheetDetent) => DockSheetDetent)) {
  const value = canonical(typeof next === 'function' ? next(detent) : next)
  if (value === detent) return
  // a sheet rising from rest takes over from whatever was being typed
  if (detent === DOCK_SHEET_MIN) {
    dismissMobileKeyboard()
    // android draws an opened card over the sheet
    if (One.platform === 'android') dismissExpandedPipCards()
  }
  detent = value
  emit()
}

// opens a dock page in the sheet, or a task as its card: the same routes pushed would open under it
export const openDockRoute = (route: string) => owners.at(-1)?.openRoute(route) ?? false

export function useDockSheetDetent() {
  return useSyncExternalStore(subscribe, readDetent)
}

// the front screen's dock; with `initial` it takes the sheet at that height.
export function DockSheetContent({ name, initial, openRoute, children }: DockOwner & { initial?: DockSheetDetent; children: ReactNode }) {
  const [start] = useState(initial)
  const { openTask } = useFloatingPip()
  const open = useStableCallback((route: string) => {
    const task = route.match(/^\/tasks\/([^/?]+)$/)?.[1]
    if (!task || task === 'new') return openRoute(route)
    openTask(decodeURIComponent(task))
    return true
  })
  useLayoutEffect(() => {
    const owner: DockOwner = { name, openRoute: open }
    owners = [...owners, owner]
    if (start) setDockSheetDetent(start)
    emit()
    return () => {
      owners = owners.filter((entry) => entry !== owner)
      emit()
    }
  }, [name, open, start])
  return (
    <Portal hostName={`${HOST}:${name}`} name={`dock-sheet:${name}`} style={content}>
      {/* the sheet keeps its own edges, not the window's: at half height it clears the Duo's side
          column, and over the open Duo's list it never meets it */}
      <UI.SafeArea.Provider {...page}>{children}</UI.SafeArea.Provider>
    </Portal>
  )
}

const keepPresented = () => {}

export function DockSheet() {
  const height = useDockSheetDetent()
  const front = useSyncExternalStore(subscribe, readFront)
  const owned = front !== undefined
  // the sheet hosts only the front screen's dock; a covered screen can still hold its own
  const [shown, setShown] = useState(front)
  if (owned && shown !== front) setShown(front)
  // a screen hands the sheet to the next across a commit or two; stay presented
  // through the handover so the sheet itself never moves.
  // What's New or an invitation can open before Home does. presented over one, this sheet
  // would shrink it to its own resting height, so it waits for that one to close.
  const whatsNewOpen = useWhatsNewOpen()
  const inviteOpen = !!useOpenInvite()
  const waiting = whatsNewOpen || inviteOpen
  const [presented, setPresented] = useState(owned && !waiting)
  if (owned && !presented && !waiting) setPresented(true)
  useLayoutEffect(() => {
    if (owned || !presented) return
    let frame = requestAnimationFrame(() => {
      frame = requestAnimationFrame(() => setPresented(owners.length > 0))
    })
    return () => cancelAnimationFrame(frame)
  }, [owned, presented])
  const beside = useDockBesideChat()
  const detents = beside ? COLUMN_DETENTS : DETENTS
  useDockSheetPlacement(presented, beside, detents[0].height)
  const onDetent = useCallback((next: unknown) => setDockSheetDetent(next as DockSheetDetent), [])
  // the sheet draws above the pip layer, so the pip stops at its resting top
  usePipSheetAvoidance(DOCK_SHEET_MIN_HEIGHT + useSafeAreaInsets().bottom, presented)
  // and lowers for an opened card, which would otherwise open under it
  const cardOpen = usePipOverlayModal()
  useLayoutEffect(() => {
    if (cardOpen) setDockSheetDetent(DOCK_SHEET_MIN)
  }, [cardOpen])
  // content whose host is missing would draw at the top of the window
  if (!presented) return owned ? <div style={{ display: 'none' }}><PortalHost name={`${HOST}:${shown}`} /></div> : null
  return (
    <Swift.Sheet
      isPresented
      onIsPresentedChange={keepPresented}
      presentationDetents={detents}
      selectedDetent={height === DOCK_SHEET_MIN ? detents[0] : height}
      onSelectedDetentChange={onDetent}
      interactiveDismissDisabled
      presentationBackgroundInteraction={{ enabledUpThrough: beside ? 'large' : DOCK_SHEET_MIN }}
      presentationDragIndicator="hidden"
      presentationContentInteraction="scrolls"
    >
      <div {...page} data-testid="dock-sheet">
        <SheetSides />
        <PortalHost name={`${HOST}:${shown}`} style={content} />
      </div>
    </Swift.Sheet>
  )
}

const page = style(column, fill)
const content = { position: 'absolute', top: 0, right: 0, bottom: 0, left: 0 } as const
