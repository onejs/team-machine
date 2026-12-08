import { One, style, systemColor, useHeaderHeight, useSafeAreaInsets, useWindowSize, type ScrollEvent, type SFSymbolName, type Value, type VirtualListHandle, type VirtualListMotion } from 'one'
import * as UI from 'one/ui'
import { iOS } from 'one/ios'
import { Values } from 'one/values'
import { memo, startTransition, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { downloadOrShareItem } from '~/features/share/shareDownload'
import { useHoldFeedSession } from '~/features/tm/feed/focus'
import { useFeedCleared } from '~/features/tm/feed/cleared'
import { isFeedCleared, type FeedEntry } from '~/features/tm/feed/model'
import { clearFeedEntry, saveFeedEntry, useFeedState } from '~/features/tm/feed/useFeed'
import { setFeedPinned } from '~/features/tm/feed/pins'
import { column, fill, lines, row, singleLine, text } from '~/interface/layout'
import { useFloatingPip } from '../../FloatingPip'
import { DECK_HEADER_H, DECK_SHEET_RADIUS, MINI_H, MINI_W, type PipOrigin } from '../../floatingPipStack'
import { PIP_BODY_RADIUS, PipDockedHeader, PipSheetGlass, PipSheetShadow } from '../../PipCardChrome.native'
import { feedDayHeadings, feedShareKindLabel, filterFeedEntries, type FeedFilter as SharedFeedFilter } from '../../feedPip'
import { PortraitSharePreview, RowExcerpt, rowExcerptOf, ShareRowPreview, shareLook, useShareDetail } from '../../ShareCard.native'
import { HostedSymbol } from '../../HostedSymbol.native'
import { SegmentChoice } from './SegmentChoice.native'
import { displayPath } from '../../displayPath'
import { relativeTime } from '../../textUtils'
import { useNowTick } from '../../useNowTick'
import { useStableCallback } from '../../useStableCallback'
import { OUTGOING_BUBBLE_SPRING } from '../OutgoingBubble'
import { JUMP_TO_LATEST_DISTANCE, JumpToLatest } from '../JumpToLatestButton'
import { onTabReselect } from '../tabReselect'
import { useZeroReadState } from '~/features/tm/zero/zeroReadState'
import { useZeroScrollActivity } from '~/features/tm/zero/scrollUpdates'
import { openFocusedChat } from './openFocusedChat'
import { useAppSkinId } from '~/interface/skins/skinPref'
import { TabStack } from './TabStack.native'

const Swift = iOS
const Swipeable = UI.Swipeable

export type FeedFilter = SharedFeedFilter | 'chat'
const FILTERS: { value: FeedFilter; label: string }[] = [
  { value: 'all', label: 'All' },
  { value: 'needs-you', label: 'Needs you' },
]
// over a chat the feed opens on what that chat shared and flagged, as the
// sheet's tasks and code do.
const CHAT_FILTERS: typeof FILTERS = [{ value: 'chat', label: 'Chat' }, ...FILTERS]
const FEED_LIST_LIMIT = 150
const DRAWER_INSET = 16
const NO_ACTIONS = [] as const
const feedPage = style(column, fill)
const feedControls = style(column, { flexShrink: 0, paddingBottom: 4 })
const feedLayout = Values.spring(1, OUTGOING_BUBBLE_SPRING)
const feedMotion: VirtualListMotion = {
  prepend: { layout: feedLayout },
  append: null,
  insert: { layout: feedLayout },
  move: { layout: feedLayout },
  remove: { layout: feedLayout },
  resize: { layout: feedLayout },
}

export const FeedList = memo(function FeedList({
  active = true,
  warm = false,
  filter,
  title,
  onFilter,
  sessionId,
  onOpenChat = openFocusedChat,
  onOpened,
}: {
  active?: boolean
  warm?: boolean
  filter: FeedFilter
  sessionId?: string
  // titled, the list is the root of the Feed tab's stack.
  title?: string
  onFilter?: (filter: FeedFilter) => void
  onOpenChat?: (sessionId: string) => void
  // a list inside a sheet closes it before the card opens beneath.
  onOpened?: () => void
}) {
  useHoldFeedSession(sessionId)
  const [seen, setSeen] = useState(active)
  if (active && !seen) setSeen(true)
  const [seeded, setSeeded] = useState(false)
  // seed Feed once while hidden for an instant first switch, then unsubscribe
  // offscreen so incoming feed events never commit hidden tabs.
  const subscribeFeed = active || (warm && !seeded)
  const { entries, since, loadMore, loaded, layoutReady } = useFeedState(subscribeFeed)
  const cleared = useFeedCleared(subscribeFeed)
  if (!seeded && (title ? layoutReady : loaded || entries.length > 0)) setSeeded(true)
  const live = useMemo(
    () => ({ entries, since, cleared, loadMore, loaded, layoutReady }),
    [cleared, entries, loadMore, loaded, layoutReady, since],
  )
  const [held, hold] = useState(live)
  if (
    held !== live &&
    (title ? live.layoutReady && (active || !held.layoutReady) :
      (active && (live.entries.length > 0 || live.loaded || held.entries.length === 0)) ||
      (!seen && ((held.entries.length === 0 && live.entries.length > 0) || (!held.loaded && live.loaded))))
  ) {
    hold(live)
  }
  return (
    <FeedListContent
      active={active}
      filter={filter}
      title={title}
      onFilter={onFilter}
      sessionId={sessionId}
      onOpenChat={onOpenChat}
      onOpened={onOpened}
      entries={held.entries}
      since={held.since}
      cleared={held.cleared}
      loadMore={held.loadMore}
      loaded={held.loaded}
      layoutReady={held.layoutReady}
    />
  )
})

const FeedListContent = memo(function FeedListContent({
  active,
  filter,
  title,
  onFilter,
  sessionId,
  onOpenChat,
  onOpened,
  entries,
  since,
  cleared,
  loadMore,
  loaded,
  layoutReady,
}: {
  active: boolean
  filter: FeedFilter
  title?: string
  onFilter?: (filter: FeedFilter) => void
  sessionId?: string
  onOpenChat: (sessionId: string) => void
  onOpened?: () => void
  entries: FeedEntry[]
  since: number | undefined
  cleared: Readonly<Record<string, number>>
  loadMore?: () => void
  loaded: boolean
  layoutReady: boolean
}) {
  // the recent stream pages in older cards as it scrolls; the needs-you, saved
  // and chat views read rows that are already whole.
  const paged = filter === 'all'
  const grid = !!title
  const initialRead = useZeroReadState({
    complete: layoutReady,
    hasRows: false,
    awaiting: grid,
  })
  const pip = useFloatingPip()
  const insets = useSafeAreaInsets()
  const headerHeight = useHeaderHeight()
  const { width: windowWidth, height: windowHeight } = useWindowSize()
  const gridMetrics = useMemo(
    () => feedGridMetrics(windowWidth - insets.left - insets.right),
    [insets.left, insets.right, windowWidth],
  )
  const entriesForFilter = useMemo(() => {
    const picked = filter === 'chat'
      ? entries.filter((entry) => entry.sessionId === sessionId)
      : filterFeedEntries(entries, cleared, filter)
    const shown = paged && since !== undefined ? picked.filter((entry) => entry.timestamp >= since) : picked
    return shown.slice(0, paged ? shown.length : FEED_LIST_LIMIT)
  }, [cleared, entries, filter, paged, sessionId, since])
  const [pageRequest, setPageRequest] = useState<{ filter: FeedFilter; count: number }>()
  const requestPage = useCallback(() => {
    setPageRequest({ filter, count: entriesForFilter.length })
  }, [entriesForFilter.length, filter])
  useEffect(() => {
    if (!active || !paged || !loadMore) return
    const count = entriesForFilter.length
    if (count === 0 || (pageRequest?.filter === filter && pageRequest.count === count)) loadMore()
    else if (pageRequest) setPageRequest(undefined)
  }, [active, entriesForFilter.length, filter, loadMore, pageRequest, paged])
  // each tile is the zoom source of the PiP card it opens: the card hides it
  // while expanded and measures it again to zoom back into its exact rect.
  const [surfaces] = useState((): RowSurfaces => {
    const nodes = new Map<string, HTMLDivElement>()
    const opacities = new Map<string, Value<number>>()
    const opacity = (key: string) => {
      let value = opacities.get(key)
      if (!value) {
        value = Values.value(1)
        opacities.set(key, value)
      }
      return value
    }
    const measure = (key: string): PipOrigin | undefined => {
      const rect = nodes.get(key)?.getBoundingClientRect?.()
      if (!rect || rect.width <= 0 || rect.height <= 0) return undefined
      return {
        x: rect.left + rect.width / 2,
        y: rect.top + rect.height / 2,
        width: rect.width,
        height: rect.height,
      }
    }
    return {
      register: (key, node) => {
        if (!node) return
        nodes.set(key, node)
        return () => {
          // a retiring grid row can outlive the new row holding this tile.
          if (nodes.get(key) === node) nodes.delete(key)
        }
      },
      opacity,
      origin: (key) => {
        const origin = measure(key)
        return origin && { ...origin, source: { opacity: opacity(key), measure: () => measure(key) } }
      },
    }
  })
  // keep the feed mounted underneath the expanded card to retain its scroll position.
  const open = useStableCallback((entry: FeedEntry, explicitOrigin?: PipOrigin) => {
    void One.Haptics.selection()
    const origin = explicitOrigin ?? surfaces.origin(entry.key)
    onOpened?.()
    if ((filter === 'saved' || entry.saved) && pip.openSaved(entry.key)) return
    pip.openFeedEntry(entry, { origin, presentation: 'expanded' })
  })
  const now = useNowTick(30_000, active)
  const timestamps = useMemo(() => {
    const headings = feedDayHeadings(entriesForFilter, now)
    return entriesForFilter.map((entry, index) => ({ heading: headings[index], time: relativeTime(entry.timestamp, now) }))
  }, [entriesForFilter, now])
  const gridRows = useMemo(
    () => (grid ? buildFeedGridRows(entriesForFilter, timestamps, gridMetrics.columns) : EMPTY_GRID_ROWS),
    [entriesForFilter, grid, gridMetrics.columns, timestamps],
  )
  const renderRow = useCallback((entry: FeedEntry, index: number) => (
    <FeedRow
      entry={entry}
      heading={timestamps[index]?.heading}
      time={timestamps[index]?.time ?? ''}
      done={isFeedCleared(entry, cleared)}
      onOpen={open}
      onOpenChat={onOpenChat}
      surfaces={surfaces}
    />
  ), [cleared, onOpenChat, open, surfaces, timestamps])
  const renderGridRow = useCallback((gridRow: FeedGridRow) => {
    const missing = gridMetrics.columns - gridRow.items.length
    return (
      <div {...feedGridRowWrap}>
        {gridRow.heading ? <div {...gridDayHeading} style={DAY_HEADING_FONT}>{gridRow.heading}</div> : null}
        <div {...feedGridRowLine}>
          {gridRow.items.map(({ entry, time }) => (
            <FeedMiniPipTile
              key={entry.key}
              entry={entry}
              time={time}
              height={gridMetrics.tileHeight}
              done={isFeedCleared(entry, cleared)}
              onOpen={open}
              onOpenChat={onOpenChat}
              surfaces={surfaces}
            />
          ))}
          {missing > 0 ? Array.from({ length: missing }, (_, idx) => (
            <div key={`pad:${idx}`} {...feedGridSpacer} />
          )) : null}
        </div>
      </div>
    )
  }, [cleared, gridMetrics.columns, gridMetrics.tileHeight, onOpenChat, open, surfaces])
  const listContentInset = useMemo(
    () => ({ top: grid ? 6 : 8, bottom: insets.bottom + (grid ? 12 : 0) }),
    [grid, insets.bottom],
  )
  const listRef = useRef<VirtualListHandle>(null)
  const trackZeroScroll = useZeroScrollActivity(active)
  const onListScroll = useCallback((event: ScrollEvent) => {
    trackZeroScroll(event.phase)
  }, [trackZeroScroll])
  const [jumpVisible, setJumpVisible] = useState(false)
  const jumpVisibleRef = useRef(false)
  const onFeedScroll = useStableCallback(({ phase, userInitiated, offset, viewport }: ScrollEvent) => {
    trackZeroScroll(phase)
    if (viewport.height <= 0) return
    const visible = offset.y > JUMP_TO_LATEST_DISTANCE &&
      (jumpVisibleRef.current || userInitiated || phase === 'scroll-to-top')
    if (visible === jumpVisibleRef.current) return
    jumpVisibleRef.current = visible
    startTransition(() => setJumpVisible(visible))
  })
  const jumpToTop = useCallback(() => {
    jumpVisibleRef.current = false
    setJumpVisible(false)
    listRef.current?.scrollTo({ y: -listContentInset.top, animated: true })
  }, [listContentInset.top])
  useEffect(() => {
    if (sessionId) return
    return onTabReselect('feed', jumpToTop)
  }, [jumpToTop, sessionId])
  const sideInset = grid ? GRID_PAD : sessionId ? DRAWER_INSET : 0
  // the hardware console's tab shows its metal plate through the page
  const onPlate = useAppSkinId() === 'hardware'
  const listContentStyle = useMemo(
    () => ({ paddingLeft: insets.left + sideInset, paddingRight: insets.right + sideInset }),
    [insets.left, insets.right, sideInset],
  )
  const options = sessionId ? CHAT_FILTERS : FILTERS
  const emptyTitle = filter === 'all' ? 'Nothing Yet'
    : filter === 'chat' ? 'Nothing From This Chat'
    : filter === 'needs-you' ? 'Nothing needs you'
    : 'Nothing saved'
  const emptyView = loaded && !(paged && loadMore) && entriesForFilter.length === 0 ? (
    <Swift.ContentUnavailableView
      title={emptyTitle}
      systemImage="tray"
      actions={NO_ACTIONS}
    />
  ) : undefined
  const [motionReady, setMotionReady] = useState(false)
  useEffect(() => {
    if (!active) {
      setMotionReady(false)
      return
    }
    const frame = requestAnimationFrame(() => setMotionReady(true))
    return () => cancelAnimationFrame(frame)
  }, [active])
  const list = initialRead === 'ready' ? (
    grid ? (
      <UI.VirtualList
        data-testid="feed-list"
        data-one-id="feed-list"
        ref={listRef}
        items={gridRows}
        itemKey={feedGridRowKey}
        renderItem={renderGridRow}
        onEndReached={active && paged && loadMore ? requestPage : undefined}
        onScroll={active ? onFeedScroll : undefined}
        motion={motionReady ? feedMotion : undefined}
        estimatedRowHeight={gridMetrics.tileHeight + GRID_GAP}
        initialRowCount={Math.max(4, Math.ceil(windowHeight / (gridMetrics.tileHeight + GRID_GAP)) + 1)}
        contentInset={listContentInset}
        contentStyle={listContentStyle}
        empty={emptyView}
      />
    ) : (
      <UI.VirtualList
        data-testid="feed-list"
        data-one-id="feed-list"
        ref={listRef}
        items={entriesForFilter}
        itemKey={feedEntryKey}
        renderItem={renderRow}
        onEndReached={active && paged && loadMore ? requestPage : undefined}
        onScroll={active ? onListScroll : undefined}
        motion={motionReady ? feedMotion : undefined}
        estimatedRowHeight={112}
        initialRowCount={Math.ceil(windowHeight / MIN_ROW_HEIGHT)}
        contentInset={listContentInset}
        contentStyle={listContentStyle}
        empty={emptyView}
      />
    )
  ) : initialRead === 'stalled' ? (
    <Swift.ContentUnavailableView title="Feed hasn’t synced" systemImage="arrow.clockwise" actions={NO_ACTIONS} />
  ) : null
  const page = (
    <div {...feedPage} style={title && !onPlate ? { backgroundColor: systemColor.systemBackground } : undefined}>
      {onFilter ? (
        <div
          {...feedControls}
          style={{
            paddingTop: (title ? headerHeight : 0) + 8,
            paddingLeft: insets.left + DRAWER_INSET,
            paddingRight: insets.right + DRAWER_INSET,
          }}
        >
          <SegmentChoice
            label="Feed"
            options={options}
            selection={filter}
            segmented
            onSelect={(value) => {
              const picked = options.find((option) => option.value === value)
              if (!picked) return
              void One.Haptics.selection()
              onFilter(picked.value)
            }}
          />
        </div>
      ) : null}
      {list}
      <JumpToLatest
        visible={false}
        bottom={insets.bottom + 6}
        id="feed-jump-to-latest"
        label="Jump to latest"
        onPress={jumpToTop}
      />
    </div>
  )
  return title ? <TabStack title={title}>{page}</TabStack> : page
})

const GRID_PAD = 14
const GRID_GAP = 12

type FeedGridRow = {
  key: string
  heading?: string
  items: { entry: FeedEntry; time: string }[]
}

const EMPTY_GRID_ROWS: FeedGridRow[] = []

function feedGridMetrics(viewportWidth: number): { columns: number; tileHeight: number } {
  const usable = Math.max(300, viewportWidth - GRID_PAD * 2)
  const columns = usable >= 1100 ? 5 : usable >= 800 ? 4 : usable >= 520 ? 3 : 2
  const tileWidth = (usable - GRID_GAP * (columns - 1)) / columns
  const tileHeight = Math.round(Math.min(252, Math.max(182, tileWidth * MINI_H / MINI_W)))
  return { columns, tileHeight }
}

function buildFeedGridRows(
  entries: readonly FeedEntry[],
  timestamps: readonly { heading?: string; time: string }[],
  columns: number,
): FeedGridRow[] {
  const rows: FeedGridRow[] = []
  let current: FeedGridRow | undefined
  for (let i = 0; i < entries.length; i++) {
    const entry = entries[i]!
    const ts = timestamps[i]
    const heading = ts?.heading
    if (!current || heading || current.items.length >= columns) {
      current = {
        key: `${heading ? `${heading}:` : ''}${entry.key}`,
        heading,
        items: [],
      }
      rows.push(current)
    }
    current.items.push({ entry, time: ts?.time ?? '' })
  }
  return rows
}

const feedGridRowKey = (gridRow: FeedGridRow) => gridRow.key
const feedEntryKey = (entry: FeedEntry) => entry.key

type RowSurfaces = {
  register: (key: string, node: HTMLDivElement | null) => void | (() => void)
  opacity: (key: string) => Value<number>
  origin: (key: string) => PipOrigin | undefined
}

// a mini PiP window in the Feed grid: mirrors the minimized FloatingPipCard
// silhouette (frosted frame, compact title/origin strip, inset rounded content
// surface) and zooms directly into full expanded PiP from its exact rect.
const FeedMiniPipTile = memo(function FeedMiniPipTile({
  entry,
  time,
  height,
  done,
  onOpen,
  onOpenChat,
  surfaces,
}: {
  entry: FeedEntry
  time: string
  height: number
  done: boolean
  onOpen: (entry: FeedEntry, origin?: PipOrigin) => void
  onOpenChat: (sessionId: string) => void
  surfaces: RowSurfaces
}) {
  const item = entry.share
  const originLabel = shareOriginLabel(entry.title, entry.sessionId)
  const title = item?.title || originLabel || 'Share'
  const look = item ? shareLook(item) : { symbol: 'text.bubble' as const, tint: 'systemBlue' as const }
  const previewText = entry.question?.body || entry.body
  const body = [entry.question?.title, previewText].filter(Boolean).join('\n\n')
  const copyText = (item?.kind === 'url' ? item.url : item ? displayPath(item.path) : body)?.trim()
  const distinctOrigin = originLabel && originLabel !== title ? originLabel : undefined
  const subtitle = entry.needsReply && !done
    ? `Needs you, ${time}`
    : [distinctOrigin || (item && !originLabel ? feedShareKindLabel(item.kind) : undefined), time].filter(Boolean).join(', ')
  const excerpt = useMemo(
    () => (!item ? rowExcerptOf(previewText ?? '', entry.question?.title) : undefined),
    [entry.question?.title, item, previewText],
  )
  const open = () => onOpen(entry)
  const download = item ? () => void downloadOrShareItem(item) : undefined
  const bindSurface = useCallback(
    (node: HTMLDivElement | null) => surfaces.register(entry.key, node),
    [entry.key, surfaces],
  )
  const surfaceMotion = useMemo(() => ({ opacity: surfaces.opacity(entry.key) }), [entry.key, surfaces])
  const save = useCallback(() => {
    void One.Haptics.selection()
    if (entry.saved) setFeedPinned(entry.key, false)
    else saveFeedEntry(entry.key, entry)
  }, [entry])
  const markDone = useCallback(() => {
    void One.Haptics.impact('soft')
    clearFeedEntry(entry.key, entry)
  }, [entry])
  const copy = useCallback(() => {
    if (!copyText) return
    void One.Clipboard.setString(copyText)
    void One.Haptics.impact('soft')
  }, [copyText])
  const sessionId = entry.sessionId?.trim()
  const onChat = sessionId ? () => onOpenChat(sessionId) : undefined
  const needsReply = entry.needsReply && !done
  const status = entry.saved || done || needsReply ? (
    <div {...miniPipStatus}>
      {entry.saved ? <HostedSymbol name="bookmark.fill" size={9.5} color={systemColor.systemBlue} box={13} /> : null}
      {done ? (
        <HostedSymbol name="checkmark.circle.fill" size={10.5} color={systemColor.systemGreen} box={13} />
      ) : needsReply ? (
        <div {...miniPipAlertDot} />
      ) : null}
    </div>
  ) : null
  const preview = item ? (
    <PortraitSharePreview item={item} look={look} containImage />
  ) : (
    <div {...miniPipDocStage} style={miniPipDocFade}>
      {excerpt?.subject ? <div {...miniPipDocHeading}>{excerpt.subject}</div> : null}
      {excerpt?.preview ? <div {...miniPipDocBody}>{excerpt.preview}</div> : null}
      {!excerpt?.subject && !excerpt?.preview ? (
        <div {...miniPipGlyphCenter}>
          <HostedSymbol
            name={entry.needsReply ? 'questionmark.bubble.fill' : look.symbol}
            size={22}
            color={systemColor[entry.needsReply ? 'systemOrange' : look.tint]}
            box={28}
          />
        </div>
      ) : null}
    </div>
  )

  return (
    <div
      {...miniPipShell}
      style={{ height }}
      ref={bindSurface}
      motion={surfaceMotion}
      data-testid={`feed-card:${entry.key}`}
    >
      <UI.ContextMenu.Root>
        <UI.ContextMenu.Trigger render={<div {...miniPipPress} />} onClick={open}>
          <PipSheetShadow height={height} radius={GRID_PIP_RADIUS} subtle />
          <PipSheetGlass radius={GRID_PIP_RADIUS}>
            <div className="tm-pip-sheet-header" style={{ height: GRID_HEADER_H, right: status ? (entry.saved && (done || needsReply) ? 28 : 16) : 0 }}>
              <div {...miniPipHeader} style={done ? DONE : undefined}>
                <PipDockedHeader title={subtitle ? { title, subtitle } : title} compact={false} />
              </div>
            </div>
            {status}
            <div className="tm-pip-body" style={{ ...gridBodyStyle, ...(done ? DONE : undefined) }}>
              {preview}
            </div>
          </PipSheetGlass>
        </UI.ContextMenu.Trigger>
        <UI.ContextMenu.Popup>
          {onChat ? rowMenuItem('Open Chat', 'bubble.left', onChat) : null}
          {rowMenuItem('Open Picture in Picture', 'pip.enter', open)}
          {rowMenuItem(entry.saved ? 'Unsave' : 'Save', entry.saved ? 'bookmark.slash' : 'bookmark', save)}
          {copyText ? rowMenuItem('Copy', 'doc.on.doc', copy) : null}
          {download ? rowMenuItem('Share', 'square.and.arrow.up', download) : null}
          {done ? null : rowMenuItem('Mark Done', 'checkmark.circle', markDone)}
        </UI.ContextMenu.Popup>
      </UI.ContextMenu.Root>
    </div>
  )
})

const feedGridRowWrap = style(column, {
  paddingBottom: GRID_GAP,
})
const gridDayHeading = style({
  color: systemColor.secondaryLabel,
  fontWeight: 600,
  paddingTop: 10,
  paddingBottom: 8,
})
const feedGridRowLine = style(row, {
  gap: GRID_GAP,
  alignItems: 'stretch',
})
const feedGridSpacer = style({
  flexGrow: 1,
  flexShrink: 1,
  flexBasis: 0,
})
const GRID_CHROME_SCALE = 0.62
const GRID_PIP_RADIUS = DECK_SHEET_RADIUS * GRID_CHROME_SCALE
const GRID_HEADER_H = DECK_HEADER_H * GRID_CHROME_SCALE
const GRID_BODY_RADIUS = PIP_BODY_RADIUS * GRID_CHROME_SCALE
const gridBodyStyle = {
  top: GRID_HEADER_H,
  bottom: 0,
  borderTopLeftRadius: GRID_BODY_RADIUS,
  borderTopRightRadius: GRID_BODY_RADIUS,
  borderBottomLeftRadius: GRID_PIP_RADIUS,
  borderBottomRightRadius: GRID_PIP_RADIUS,
} as const
const miniPipShell = style(column, {
  flexGrow: 1,
  flexShrink: 1,
  flexBasis: 0,
  minWidth: 0,
  borderRadius: GRID_PIP_RADIUS,
})
const miniPipPress = style(column, fill, {
  position: 'relative',
  borderRadius: GRID_PIP_RADIUS,
  minWidth: 0,
  minHeight: 0,
  userSelect: 'none',
  opacity: { default: 1, active: 0.78 },
})
const miniPipHeader = style(column, {
  position: 'absolute',
  top: 0,
  left: 0,
  width: `${100 / GRID_CHROME_SCALE}%`,
  height: DECK_HEADER_H,
  transform: `scale(${GRID_CHROME_SCALE})`,
  transformOrigin: 'top left',
})
const miniPipStatus = style(row, {
  position: 'absolute',
  top: 9,
  right: 10,
  zIndex: 1,
  gap: 3,
  height: 13,
  alignItems: 'center',
})
const miniPipAlertDot = style({
  width: 6,
  height: 6,
  borderRadius: 3,
  flexShrink: 0,
  backgroundColor: systemColor.systemRed,
})
const miniPipDocStage = style(column, fill, {
  padding: '8px 9px 6px',
  gap: 4,
  minWidth: 0,
  minHeight: 0,
  overflow: 'hidden',
})
const miniPipDocFade = {
  maskImage: 'linear-gradient(to bottom, black 74%, transparent 100%)',
} as const
const miniPipDocHeading = style(text, lines[2], {
  fontFamily: 'var(--f-family)',
  fontSize: 10.5,
  lineHeight: '13.5px',
  fontWeight: 700,
  color: systemColor.label,
})
const miniPipDocBody = style(text, {
  display: 'block',
  fontFamily: 'var(--f-family)',
  fontSize: 9.5,
  lineHeight: '13px',
  color: systemColor.secondaryLabel,
})
const miniPipGlyphCenter = style(column, fill, {
  alignItems: 'center',
  justifyContent: 'center',
})

const FeedRow = memo(function FeedRow({
  entry,
  heading,
  time,
  done,
  onOpen,
  onOpenChat,
  surfaces,
}: {
  entry: FeedEntry
  heading?: string
  time: string
  done: boolean
  onOpen: (entry: FeedEntry, origin?: PipOrigin) => void
  onOpenChat: (sessionId: string) => void
  surfaces: RowSurfaces
}) {
  const item = entry.share
  const detail = useShareDetail(item)
  const originLabel = shareOriginLabel(entry.title, entry.sessionId)
  const title = item?.title || originLabel || 'Share'
  const look = item ? shareLook(item) : { symbol: 'text.bubble' as const, tint: 'systemBlue' as const }
  const symbol = entry.needsReply && !item ? 'questionmark' : look.symbol
  const tint = entry.needsReply && !item ? 'systemOrange' : look.tint
  const subtitle = entry.needsReply ? 'Needs you' : detail
  const description = item
    ? [subtitle, originLabel || feedShareKindLabel(item.kind)].filter(Boolean).join(', ')
    : subtitle
  const preview = entry.question?.body || entry.body
  const body = [entry.question?.title, preview].filter(Boolean).join('\n\n')
  const copyText = (item?.kind === 'url' ? item.url : item ? displayPath(item.path) : body)?.trim()
  const open = () => onOpen(entry)
  const download = item ? () => void downloadOrShareItem(item) : undefined
  const bindSurface = useCallback(
    (node: HTMLDivElement | null) => surfaces.register(entry.key, node),
    [entry.key, surfaces],
  )
  const surfaceMotion = useMemo(() => ({ opacity: surfaces.opacity(entry.key) }), [entry.key, surfaces])
  const save = useCallback(() => {
    void One.Haptics.selection()
    if (entry.saved) setFeedPinned(entry.key, false)
    else saveFeedEntry(entry.key, entry)
  }, [entry])
  const markDone = useCallback(() => {
    void One.Haptics.impact('soft')
    clearFeedEntry(entry.key, entry)
  }, [entry])
  const copy = useCallback(() => {
    if (!copyText) return
    void One.Clipboard.setString(copyText)
    void One.Haptics.impact('soft')
  }, [copyText])
  const sessionId = entry.sessionId?.trim()
  const onChat = sessionId ? () => onOpenChat(sessionId) : undefined
  return (
    <div {...feedRow} data-testid={`feed-card:${entry.key}`}>
      {heading ? <div {...dayHeadingText} style={DAY_HEADING_FONT}>{heading}</div> : null}
      <div {...column} ref={bindSurface} motion={surfaceMotion}>
        <Swipeable.Root>
          <UI.ContextMenu.Root>
            <UI.ContextMenu.Trigger {...rowPress} onClick={open}>
              <div {...rowGutter}>
                {!done && entry.unread ? <div {...unreadDot} /> : null}
              </div>
              <div {...rowContent}>
                <div {...titleLine}>
                  <div {...rowTitle} style={done ? SECONDARY_TEXT : undefined}>{title}</div>
                  {entry.saved ? <HostedSymbol name="bookmark.fill" size={11} color={systemColor.systemBlue} box={TITLE_LINE} /> : null}
                  {done ? <HostedSymbol name="checkmark.circle.fill" size={12} color={systemColor.systemGreen} box={TITLE_LINE} /> : null}
                  <div {...rowTime}>{time}</div>
                </div>
                {description ? (
                  <div {...detailLine}>
                    <HostedSymbol name={symbol} size={11} color={systemColor[tint]} box={16} />
                    <div {...detailText} style={entry.needsReply && !done ? ALERT_TEXT : undefined}>{description}</div>
                  </div>
                ) : null}
                <div {...rowBody} style={done ? DONE : undefined}>
                  {item ? (
                    <ShareRowPreview item={item} subject={entry.question?.title} body={preview} imageHeight={ROW_IMAGE_HEIGHT} />
                  ) : <RowExcerpt {...rowExcerptOf(preview ?? '', entry.question?.title)} />}
                </div>
              </div>
            </UI.ContextMenu.Trigger>
            <UI.ContextMenu.Popup>
              {onChat ? rowMenuItem('Open Chat', 'bubble.left', onChat) : null}
              {rowMenuItem('Open Picture in Picture', 'pip.enter', open)}
              {rowMenuItem(entry.saved ? 'Unsave' : 'Save', entry.saved ? 'bookmark.slash' : 'bookmark', save)}
              {copyText ? rowMenuItem('Copy', 'doc.on.doc', copy) : null}
              {download ? rowMenuItem('Share', 'square.and.arrow.up', download) : null}
              {done ? null : rowMenuItem('Mark Done', 'checkmark.circle', markDone)}
            </UI.ContextMenu.Popup>
          </UI.ContextMenu.Root>
          <Swipeable.Actions edge="leading">
            <Swipeable.Action color={systemColor.systemBlue} onAction={save}>
              {entry.saved ? 'Unsave' : 'Save'}
            </Swipeable.Action>
          </Swipeable.Actions>
          <Swipeable.Actions edge="trailing">
            {done ? null : <Swipeable.Action color={systemColor.systemGreen} onAction={markDone}>Done</Swipeable.Action>}
          </Swipeable.Actions>
        </Swipeable.Root>
      </div>
      <div {...separator} />
    </div>
  )
})

// Mail's layout: the unread dot centers in a gutter the text clears, and the
// separator starts where the text does.
const ROW_GUTTER = 32
const ROW_TRAILING = 16
const TITLE_LINE = 22
const DETAIL_LINE = 20
const ROW_PADDING_TOP = 10
const ROW_PADDING_BOTTOM = 11
const MIN_ROW_HEIGHT = ROW_PADDING_TOP + TITLE_LINE + DETAIL_LINE + ROW_PADDING_BOTTOM
const ROW_IMAGE_HEIGHT = 200
const feedRow = style(column)
// a pressed row greys, as a native list cell does.
const rowPress = style(row, {
  paddingTop: ROW_PADDING_TOP,
  paddingBottom: ROW_PADDING_BOTTOM,
  paddingRight: ROW_TRAILING,
  alignItems: 'flex-start',
  backgroundColor: { default: 'transparent', active: systemColor.tertiarySystemFill },
})
const rowGutter = style(row, { width: ROW_GUTTER, height: TITLE_LINE, flexShrink: 0, alignItems: 'center', justifyContent: 'center' })
const unreadDot = style({ width: 10, height: 10, borderRadius: 5, backgroundColor: systemColor.systemBlue })
const rowContent = style(column, fill, { gap: 2, minWidth: 0 })
const titleLine = style(row, { alignItems: 'flex-start', gap: 6, minWidth: 0 })
const rowTitle = style(text, singleLine, fill, { fontFamily: 'var(--f-family)', fontSize: 17, lineHeight: `${TITLE_LINE}px`, fontWeight: 600, color: systemColor.label })
const rowTime = style(text, singleLine, { flexShrink: 0, fontFamily: 'var(--f-family)', fontSize: 15, lineHeight: `${TITLE_LINE}px`, color: systemColor.secondaryLabel })
const detailLine = style(row, { alignItems: 'center', gap: 5, minWidth: 0 })
const detailText = style(text, singleLine, fill, { fontFamily: 'var(--f-family)', fontSize: 15, lineHeight: `${DETAIL_LINE}px`, color: systemColor.secondaryLabel })
const rowBody = style(column, { gap: 8, paddingTop: 2 })
const separator = style({ height: 'var(--hairline)', marginLeft: ROW_GUTTER, backgroundColor: systemColor.separator })
const DONE = { opacity: 0.8 } as const
const SECONDARY_TEXT = { color: systemColor.secondaryLabel } as const
const ALERT_TEXT = { color: systemColor.systemOrange } as const
// style() cannot split a dynamic type keyword, so it rides the inline style.
const DAY_HEADING_FONT = { font: '-apple-system-footnote' }
const dayHeadingText = style({ color: systemColor.secondaryLabel, fontWeight: 600, paddingLeft: ROW_GUTTER, paddingTop: 16, paddingBottom: 6 })

// called, not rendered: the native menu reads its Item elements directly.
function rowMenuItem(label: string, symbol: SFSymbolName, onPress: () => void) {
  return (
    <UI.ContextMenu.Item key={label} label={label} onClick={onPress}>
      <UI.ContextMenu.ItemIcon ios={{ name: symbol }} />
      {label}
    </UI.ContextMenu.Item>
  )
}

// an open question's choice: a bordered button the width of the text.
function shareOriginLabel(title: string | undefined, sessionId?: string | null): string {
  const trimmed = title?.trim() ?? ''
  if (!trimmed) return ''
  const id = sessionId?.trim()
  if (id && trimmed.endsWith(` (${id})`)) {
    const stripped = trimmed.slice(0, -(id.length + 3)).trim()
    if (stripped) return stripped
  }
  return trimmed
}
