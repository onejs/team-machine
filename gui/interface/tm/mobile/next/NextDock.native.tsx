import { One, style, systemColor, useIsFocused, useRouter, type Href, type SFSymbolName } from 'one'
import { iOS } from 'one/ios'
import { Activity, useCallback, useLayoutEffect, useRef, useState } from 'react'
import * as UI from 'one/ui'
import { DOCK_SHEET_MIN, DOCK_SHEET_MIN_HEIGHT, DockSheetContent, setDockSheetDetent, useDockSheetDetent } from './DockSheet.native'
import { column, fill, row } from '~/interface/layout'
import { useDockSheetColumn } from './dockSheetColumn'
import { BoardTasks } from './BoardTasks.native'
import { CodeView } from './CodeView.native'
import { Fleet } from './Fleet.native'
import { FeedList } from './FeedList.native'
import { WidgetDashboard } from './widgets/WidgetDashboard.native'
import { reselectTab } from '../tabReselect'

// the phone's dock: its five places. a chat's dock (FocusedChat) adds that
// chat's own views as a last page.
export type DockId = 'home' | 'dashboard' | 'tasks' | 'code' | 'fleet'
type DockItem = { id: DockId; label: string; symbol: string; selectedSymbol?: string; href: Href }

const DOCK_ITEMS: readonly DockItem[] = [
  { id: 'home', label: 'Home', symbol: 'bubble.left.and.bubble.right', selectedSymbol: 'bubble.left.and.bubble.right.fill', href: '/' },
  { id: 'dashboard', label: 'Dashboard', symbol: 'gauge.with.dots.needle.67percent', href: '/dashboard' },
  { id: 'tasks', label: 'Tasks', symbol: 'checklist', href: '/tasks' },
  { id: 'code', label: 'Code', symbol: 'chevron.left.forwardslash.chevron.right', href: '/code' },
  { id: 'fleet', label: 'Fleet', symbol: 'server.rack', href: '/fleet' },
]
const RESELECT_TAB = { home: 'chats', dashboard: 'dashboard', tasks: 'tasks', code: 'code', fleet: 'fleet' } as const

const Swift = iOS
const VIEW_BAR_HEIGHT = 44
const BAR_TOP = 5
const BAR_BOTTOM = 4
export const DOCK_MIN_HEIGHT = DOCK_SHEET_MIN_HEIGHT
// the floating sheet's side inset at its resting height
export const DOCK_SIDE_INSET = 28
// how far the resting sheet's top sits below the safe area plus its detent
export const DOCK_SAFE_AREA_OVERLAP = 14
const DOCK_MIN = DOCK_SHEET_MIN

// a touch-down names the icon the finger started on, so a drag that raises
// the sheet opens on it.
function DockRow({ selected, onPressStart, onPress }: {
  selected: DockId | undefined
  onPressStart: (item: DockItem) => void
  onPress: (item: DockItem) => void
}) {
  return (
    <div {...viewBar} role="tablist">
      {DOCK_ITEMS.map((item) => (
        <DockButton key={item.id} item={item} selected={item.id === selected} onPressStart={onPressStart} onPress={onPress} />
      ))}
    </div>
  )
}

function DockButton({ item, selected, onPressStart, onPress }: {
  item: DockItem
  selected: boolean
  onPressStart: (item: DockItem) => void
  onPress: (item: DockItem) => void
}) {
  return (
    <div
      {...(selected ? viewButtonSelected : viewButton)}
      data-testid={`next-dock-${item.id}`}
      role="tab"
      aria-label={item.label}
      aria-selected={selected}
      onPointerDown={() => onPressStart(item)}
      onClick={() => onPress(item)}
    >
      <Swift.Image
        systemName={(selected && item.selectedSymbol ? item.selectedSymbol : item.symbol) as SFSymbolName}
        style={VIEW_SYMBOL}
        swiftStyle={{
          imageScale: 'medium',
          fontSize: 19,
          foregroundStyle: selected ? systemColor.label : systemColor.secondaryLabel,
          frameWithWidthAndHeightAndAlignment: { width: 28, height: 28, alignment: 'center' },
        }}
      />
    </div>
  )
}

// the phone's tab bar is the dock sheet (DockSheet.native.tsx). at rest it is the dock; a tap on a
// page's icon raises that page full height over Chats, a drag up raises the page under the finger,
// and a tap on a raised page's icon lowers it again.
export function HomeDockSheet({ current, raise }: { current: DockId; raise: { id: DockId } | undefined }) {
  const router = useRouter()
  const detent = useDockSheetDetent()
  const setDetent = setDockSheetDetent
  const [view, setView] = useState<DockId>(current)
  const [mounted, setMounted] = useState<readonly DockId[]>([])
  // each new raise request raises its pane; one already seen at mount does not
  const [raiseSeen] = useState(raise)
  useLayoutEffect(() => {
    if (!raise || raise === raiseSeen) return
    setView(raise.id)
    setDetent('large')
  }, [raise, raiseSeen, setDetent])
  const raised = detent !== DOCK_MIN
  // over the open Duo's list the sheet clears the side column, so its panes read their own insets
  const beside = useDockSheetColumn() > 0
  const PaneArea = beside ? UI.SafeArea.Provider : 'div'
  // a page opened from a raised pane (a chat, a task, a machine) pushes under the sheet, so the sheet lowers for it
  const focused = useIsFocused()
  const wasFocused = useRef(focused)
  useLayoutEffect(() => {
    if (wasFocused.current && !focused) setDetent(DOCK_MIN)
    wasFocused.current = focused
  }, [focused, setDetent])
  // a pane mounts once raised, or on the touch-down that may drag it up
  if (raised && !mounted.includes(view)) setMounted([...mounted, view])
  const onPressStart = useCallback((item: DockItem) => {
    // at rest the touch-down picks the page a drag will raise; a tap navigates instead.
    if (detent !== DOCK_MIN) return
    setView(item.id)
    setMounted((list) => (list.includes(item.id) ? list : [...list, item.id]))
  }, [detent])
  const openRoute = useCallback((route: string) => {
    const item = DOCK_ITEMS.find((entry) => entry.href === route)
    if (!item || item.id === 'home') return false
    setView(item.id)
    setMounted((list) => (list.includes(item.id) ? list : [...list, item.id]))
    setDetent('large')
    return true
  }, [setDetent])
  const onPress = useCallback((item: DockItem) => {
    void One.Haptics.selection()
    if (!raised) {
      // Chats is the one root: every other page opens over it in the full sheet
      if (item.id === current) reselectTab(RESELECT_TAB[item.id])
      else if (item.id === 'home') router.navigate(item.href)
      else openRoute(item.href as string)
      return
    }
    if (item.id === view) setDetent(DOCK_MIN)
    else setView(item.id)
  }, [current, openRoute, raised, router, view, setDetent])
  return (
    <DockSheetContent name="home" initial={DOCK_MIN} openRoute={openRoute}>
      <div {...sheetPage} data-testid="next-dock-sheet">
        <div style={beside ? { marginBlock: 1.5 } : { marginTop: BAR_TOP, marginBottom: BAR_BOTTOM }}>
          {/* at rest Chats is the page underneath, so no icon reads as selected */}
          <DockRow selected={raised ? view : undefined} onPressStart={onPressStart} onPress={onPress} />
        </div>
        <PaneArea {...paneArea}>
          {mounted.map((id) => (
            <Activity key={id} mode={id === view ? 'visible' : 'hidden'}>
              <DockPane id={id} active={raised && id === view} />
            </Activity>
          ))}
        </PaneArea>
      </div>
    </DockSheetContent>
  )
}

function DockPane({ id, active }: { id: DockId; active: boolean }) {
  switch (id) {
    case 'dashboard':
      return <WidgetDashboard active={active} />
    case 'tasks':
      return <BoardTasks active={active} warm />
    case 'code':
      return <CodeView active={active} warm />
    case 'fleet':
      return <Fleet active={active} />
    case 'home':
      return <FeedList active={active} warm filter="all" />
  }
}

const sheetPage = style(column, fill)
const paneArea = style(column, fill)
const viewBar = style(row, {
  flexShrink: 0,
  height: VIEW_BAR_HEIGHT,
  alignItems: 'center',
  justifyContent: 'center',
  gap: 10,
  paddingInline: 8,
  userSelect: 'none',
})
const viewButton = style(column, {
  position: 'relative',
  width: 56,
  flexShrink: 1,
  height: VIEW_BAR_HEIGHT,
  borderRadius: 14,
  alignItems: 'center',
  justifyContent: 'center',
  userSelect: 'none',
  opacity: { default: 1, active: 0.5 },
  '--one-hit-slop-top': 10,
  '--one-hit-slop-bottom': 8,
  '--one-hit-slop-left': 5,
  '--one-hit-slop-right': 5,
})
const viewButtonSelected = style(viewButton, { backgroundColor: systemColor.tertiarySystemFill })
const VIEW_SYMBOL = { width: 28, height: 28 }
