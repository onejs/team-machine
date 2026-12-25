import { style, systemColor, useSafeAreaInsets, useSizeClass } from 'one'
import { iOS } from 'one/ios'
import * as UI from 'one/ui'
import { createContext, useCallback, useContext, useId, useLayoutEffect, useMemo, useState, type ReactNode } from 'react'
import { column, fill } from '~/interface/layout'
import { useSize } from '~/interface/useSize'
import { useCoverDisplay } from '../coverDisplay'
import { useDockBesideChat } from './dockSheetColumn'
import { closeChatSidePage, openChatSidePage, useChatSidePage, type SheetPage } from './chatSidePage'
import { setDockSheetDetent } from './DockSheet.native'
import { closeFeedPanel } from './feedPanelState'

const Swift = iOS

// the text margin every page of a sheet keeps on both sides
export const SHEET_EDGE = 20

// that margin past whatever the window's own edges take, as the Duo's side column does
export function useSheetEdges() {
  const { left, right } = useSafeAreaInsets()
  return useMemo(() => ({ paddingLeft: left + SHEET_EDGE, paddingRight: right + SHEET_EDGE }), [left, right])
}

const PushPage = createContext<((page: SheetPage) => void) | null>(null)

// opens a page inside the sheet that holds the caller, or null when the caller sits on a route of its own.
export const useSheetPush = () => useContext(PushPage)

const PageOpen = createContext(false)

// a list's tapped row stays selected while the page it opened is up, as it does on a route.
export function useSheetSelection() {
  const inSheet = useSheetPush() !== null
  const open = useContext(PageOpen)
  const [key, select] = useState<string | null>(null)
  return { selectedKey: inSheet ? (open ? key : null) : undefined, select }
}

const PageTop = createContext(0)

// the height of the bar over a page in a sheet, which its content starts below and scrolls under.
export const useSheetPageTop = () => useContext(PageTop)

// pages that slide in over a sheet's own content, under a native bar with a back button and
// the system's swipe back. the sheet keeps its height and what it covers stays put.
export function SheetStack({ children }: { children: ReactNode }) {
  return (
    <Swift.NavigationStack style={STACK} swiftStyle={ROOT_BAR}>
      {/* the native stack already keeps its first page clear of the Duo's side column */}
      <UI.SafeArea.Provider {...level}>
        <SheetLevel>{children}</SheetLevel>
      </UI.SafeArea.Provider>
    </Swift.NavigationStack>
  )
}

// pages opened from here on slide in where they are, on the chat's side too
const OnChatSide = createContext(false)

function SheetLevel({ children }: { children: ReactNode }) {
  const [height, setHeight] = useState(0)
  const measure = useSize((_, next) => setHeight(next))
  const [open, setOpen] = useState(false)
  // the page outlives the pop, so its content stays drawn while it slides away
  const [page, setPage] = useState<SheetPage>()
  const id = useId()
  const inSheet = !useContext(OnChatSide)
  const besideChat = useDockBesideChat() && inSheet
  const split = useSplitShown()
  const chatSide = useChatSidePage()
  const openBeside = chatSide.open && chatSide.opener === id
  const push = useCallback((next: SheetPage) => {
    if (besideChat && next.reading) {
      closeFeedPanel()
      openChatSidePage(next, id)
      return
    }
    setPage(next)
    setOpen(true)
  }, [besideChat, id])
  // folding the Duo brings the page being read into the sheet, and unfolding puts it back
  const moved = split ? (besideChat && open && page?.reading ? page : undefined) : openBeside ? chatSide.page : undefined
  useLayoutEffect(() => {
    if (!moved) return
    if (split) {
      openChatSidePage(moved, id)
      setOpen(false)
    } else {
      setPage(moved)
      setOpen(true)
      closeChatSidePage()
      setDockSheetDetent('large')
    }
  }, [id, moved, split])
  return (
    <div {...level} ref={measure}>
      <PushPage.Provider value={push}>
        <PageOpen.Provider value={open || openBeside}>{children}</PageOpen.Provider>
      </PushPage.Provider>
      <PageSlot open={open} onOpenChange={setOpen} page={page} height={height} />
    </div>
  )
}

// a page's place on the chat's side of the open Duo: it slides in over the chat and back off it.
export function ChatSidePages({ ground, divider }: { ground: string; divider: ReactNode }) {
  const [height, setHeight] = useState(0)
  const measure = useSize((_, next) => setHeight(next))
  const { open, page, visit } = useChatSidePage()
  // a fold leaves the page in the store for the sheet that opened it to take
  const split = useSplitShown()
  const shown = useMemo(() => page && {
    ...page,
    content: (
      <OnChatSide.Provider value>
        <div key={visit} {...level} style={{ backgroundColor: ground }}>{page.content}</div>
        {divider}
      </OnChatSide.Provider>
    ),
  }, [divider, ground, page, visit])
  return (
    <div {...chatSide} ref={measure}>
      <PageSlot open={open && split} onOpenChange={onChatSideChange} page={shown} height={height} />
    </div>
  )
}

const onChatSideChange = (open: boolean) => {
  if (!open) closeChatSidePage()
}

// whether the window shows the chat beside the list. a folded Duo keeps its split view mounted
const useSplitShown = () => {
  const cover = useCoverDisplay()
  return useSizeClass().horizontal === 'regular' && !cover
}

function PageSlot({ open, onOpenChange, page, height }: { open: boolean; onOpenChange: (open: boolean) => void; page?: SheetPage; height: number }) {
  return (
    <Swift.ViewSlot name="navigationDestination" options={{ isPresented: { value: open, onChange: onOpenChange } }} style={ANCHOR}>
      <Swift.Slot height={1}>{null}</Swift.Slot>
      <Swift.ViewSlot.Content>
        <Swift.VStack spacing={0} swiftStyle={{ navigationTitleWithText: page?.title ?? '', ...PAGE }}>
          <Swift.Slot height={Math.max(1, height)}>
            {page ? (
              <UI.SafeArea.Provider {...level}>
                <SheetPageBody>{page.content}</SheetPageBody>
              </UI.SafeArea.Provider>
            ) : null}
          </Swift.Slot>
        </Swift.VStack>
      </Swift.ViewSlot.Content>
    </Swift.ViewSlot>
  )
}

function SheetPageBody({ children }: { children: ReactNode }) {
  return (
    <PageTop.Provider value={useSafeAreaInsets().top}>
      <SheetLevel>{children}</SheetLevel>
    </PageTop.Provider>
  )
}

const PAGE = {
  navigationBarTitleDisplayMode: 'inline',
  ignoresSafeAreaWithRegionsAndEdgesAndAlignment: { regions: 'container', edges: 'all', alignment: null },
} as const
const STACK = { flex: 1 } as const
const ROOT_BAR = { toolbarVisibility: { visibility: 'hidden', bars: 'navigationBar' } } as const
const ANCHOR = { position: 'absolute', top: 0, left: 0, width: 1, height: 1 } as const
const chatSide = style({ position: 'absolute', top: 0, right: 0, bottom: 0, left: 0, pointerEvents: 'none' })
const level = style(column, fill, { backgroundColor: 'transparent', color: systemColor.label })
