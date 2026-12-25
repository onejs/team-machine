import { One, useSafeAreaFrame, useSafeAreaInsets } from 'one'
import { iOS } from 'one/ios'
import * as UI from 'one/ui'
import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { downloadOrShareItem } from '~/features/share/shareDownload'
import { useFeedCleared } from '~/features/tm/feed/cleared'
import { isFeedCleared, type FeedEntry } from '~/features/tm/feed/model'
import { setFeedPinned } from '~/features/tm/feed/pins'
import { clearFeedEntry, saveFeedEntry, useFeedState } from '~/features/tm/feed/useFeed'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import { cancelScrollUpdate, deferWhileScrolling } from '~/features/tm/zero/scrollUpdates'
import { useSites } from '~/features/site/useSite'
import { openExternalUrl } from '~/interface/platform/siteActions'
import { displayPath } from '../../displayPath'
import { filterFeedEntries } from '../../feedPip'
import { FeedPipFace } from '../../feedPipFace.native'
import { DECK_ACTIONS_H, DECK_COMPOSER_CARD_INSET, DECK_HEADER_H, DECK_SHEET_RADIUS } from '../../floatingPipStack'
import { MiniWebView } from '../../MiniWebView'
import { pipTileShadow } from '../../PipCardChrome.native'
import { PipCardFaceContext } from '../../PipCardFace.native'
import { PipReplyComposer } from '../../PipReplyComposer.native'
import { barSlot, PipBarIcon, PipContentBar, PipControlBand } from '../../PipControlBand.native'
import { requestComposerFocus } from '../../composerFocus'
import { DONE_MESSAGE, STOP_HERE_MESSAGE, YOU_DO_IT_MESSAGE } from '../../composerReactions'
import { useFeedReply } from '../../feedReply'
import type { MobileVoiceRequest } from '../../useComposerVoice'
import { sfSymbolIcon } from '~/interface/icons/sfSymbolIcon'
import { resolveSharePipOptions, shareFloatingSurface } from '../../sharePip'
import { ComposerReactionsMenu } from '~/one-ui/ComposerReactionsMenu'
import { relativeTime } from '../../textUtils'
import { useNowTick } from '../../useNowTick'
import { useShareQuickLook } from '../../useShareQuickLook.native'
import type { ShellTab } from '../../workspace/sections'
import { useIsTabActive } from '../../workspace/workspaceSignals'
import { WorkspaceGlassButton } from '~/ui/WorkspaceGlass'
import { PortalHost } from '~/interface/platform/overlayPortals'
import { scheduleWhenIdle } from '~/interface/platform/scheduleWhenIdle'
import { closeFeedPanel, useFeedPanel } from './feedPanelState'
import { DOCK_SHEET_MIN_HEIGHT } from './DockSheet.native'
import { openFocusedChat } from './openFocusedChat'
import './feed-panel.css'

const Swift = iOS

const CARD_W = 340
const CARD_GAP = 14
const EDGE = 16
const STAGGER_MS = 45
const ENTER_MS = 380
const CLOSE_MS = 180
const BLUR_INTENSITY = 60
const LIMIT = 60
// cards built ahead on each side of the ones in view
const AHEAD = 5
// the cards run to the window's edges, under the side bar
const UNDER_BARS = { ignoresSafeAreaWithSafeAreaRegions: 'container' } as const
const BLUR_FILL = { position: 'absolute', top: 0, right: 0, bottom: 0, left: 0 } as const

// the Duo's feed over the tab in front: every share as the iPhone draws its
// card, side by side over the blurred page and under the Duo's side bar. a tap
// beside them closes it, and so does leaving the tab.
export const FeedPanel = memo(function FeedPanel({ tab }: { tab: ShellTab }) {
  const active = useIsTabActive(tab)
  const panel = useFeedPanel()
  const open = panel.open && active
  const shown = useRef(false)
  useEffect(() => {
    if (shown.current && !active) closeFeedPanel()
    shown.current = open
  }, [active, open])
  const [mounted, setMounted] = useState(open)
  if (open && !mounted) setMounted(true)
  useEffect(() => {
    if (open || !mounted) return
    const timer = setTimeout(() => setMounted(false), CLOSE_MS)
    return () => clearTimeout(timer)
  }, [mounted, open])
  return mounted ? <FeedPanelRow closing={!open} /> : null
})

// apple's blur loses its blur while it is partly transparent, so its strength
// moves instead of its opacity.
function PanelBlur({ shown }: { shown: boolean }) {
  const [intensity, setIntensity] = useState(0)
  const current = useRef(0)
  useEffect(() => {
    const from = current.current
    const to = shown ? BLUR_INTENSITY : 0
    let start: number | undefined
    let frame = requestAnimationFrame(function step(now) {
      start ??= now
      const t = Math.min(1, (now - start) / (shown ? ENTER_MS : CLOSE_MS))
      current.current = from + (to - from) * (1 - (1 - t) ** 2)
      setIntensity(current.current)
      if (t < 1) frame = requestAnimationFrame(step)
    })
    return () => cancelAnimationFrame(frame)
  }, [shown])
  return <UI.Blur tint="systemThinMaterial" intensity={intensity} style={BLUR_FILL} />
}

// the row keeps the order it opened in. a card shared meanwhile joins at the left,
// one from before the oldest card at the right, and a cleared one leaves.
function holdOrder(held: readonly string[], feed: readonly FeedEntry[]) {
  const byKey = new Map(feed.map((entry) => [entry.key, entry]))
  const kept = held.filter((key) => byKey.has(key))
  const oldest = Math.min(...kept.map((key) => byKey.get(key)!.timestamp))
  const known = new Set(kept)
  const added = feed.slice(0, LIMIT).filter((entry) => !known.has(entry.key))
  return [
    ...added.filter((entry) => entry.timestamp > oldest).map((entry) => entry.key),
    ...kept,
    ...added.filter((entry) => entry.timestamp <= oldest).map((entry) => entry.key),
  ]
}

function FeedPanelRow({ closing }: { closing: boolean }) {
  const { entries, loaded } = useFeedState()
  const cleared = useFeedCleared()
  const now = useNowTick(30_000, true)
  const insets = useSafeAreaInsets()
  const frame = useSafeAreaFrame()
  const row = useRef<HTMLDivElement>(null)
  const top = Math.max(insets.top, EDGE)
  // the dock stays in front, so the cards end above it as a floating one does
  const height = frame.height - top - insets.bottom - DOCK_SHEET_MIN_HEIGHT - CARD_GAP
  // the card the message bar stands in, and what was tapped to bring it there
  const [reply, setReply] = useState<{ key: string; voiceRequest?: MobileVoiceRequest }>()
  const replying = useMemo(() => ({
    lift: frame.height - top - height + DECK_ACTIONS_H + DECK_COMPOSER_CARD_INSET,
    screenHeight: frame.height,
    voiceRequest: reply?.voiceRequest,
  }), [frame.height, height, reply, top])
  const onReply = useCallback((key: string, sessionId: string, action: 'focus' | 'start') => {
    setReply({ key, voiceRequest: action === 'start' ? { sessionId, action, token: Date.now() } : undefined })
    if (action === 'focus') requestComposerFocus(sessionId)
  }, [])
  const face = useMemo(
    () => ({ width: CARD_W, headerH: DECK_HEADER_H, bodyH: height - DECK_HEADER_H - DECK_ACTIONS_H, compact: false }),
    [height],
  )
  // what needs you leads, then the newest.
  const feed = useMemo(() => {
    const live = entries.filter((entry) => !isFeedCleared(entry, cleared))
    const needs = filterFeedEntries(live, cleared, 'needs-you')
    const needed = new Set(needs.map((entry) => entry.key))
    return [...needs, ...live.filter((entry) => !needed.has(entry.key))]
  }, [cleared, entries])
  // cards join only while the row is at rest, so they never move it under a finger.
  const [moving, setMoving] = useState(false)
  const [order, setOrder] = useState<readonly string[]>([])
  if (loaded && !moving) {
    const next = holdOrder(order, feed)
    if (next.length !== order.length || next.some((key, index) => key !== order[index])) setOrder(next)
  }
  const shown = useMemo(() => {
    const byKey = new Map(feed.map((entry) => [entry.key, entry]))
    return order.flatMap((key) => byKey.get(key) ?? [])
  }, [feed, order])
  const stride = CARD_W + CARD_GAP
  const visible = Math.ceil((frame.width - insets.left) / stride) + 1
  const [built, setBuilt] = useState<ReadonlySet<string>>(new Set())
  const inView = (left: number, margin: number) => {
    const first = Math.max(0, Math.floor(left / stride))
    return shown.slice(Math.max(0, first - margin), first + visible + margin).map((entry) => entry.key)
  }
  const buildInView = (left: number) => {
    const keys = inView(left, 1)
    setBuilt((prev) => (keys.every((key) => prev.has(key)) ? prev : new Set([...prev, ...keys])))
  }
  const [away, setAway] = useState(false)
  const placed = useRef(shown)
  // the card at the left edge, or the next one still here, stays where it was.
  useLayoutEffect(() => {
    const before = placed.current
    placed.current = shown
    const node = row.current
    if (!node || (before === shown && built.size)) return
    if (before.length === 0) return buildInView(node.scrollLeft)
    const edge = Math.min(before.length - 1, Math.max(0, Math.floor(node.scrollLeft / stride)))
    const at = new Map(shown.map((entry, index) => [entry.key, index]))
    const anchor = before.slice(edge).findIndex((entry) => at.has(entry.key))
    const shift = anchor < 0 ? 0 : at.get(before[edge + anchor].key)! - edge
    if (shift) node.scrollLeft += shift * stride
    buildInView(node.scrollLeft)
  }, [shown, stride])
  // building the cards takes several frames, so they build unseen and the
  // motion starts once they are on screen.
  const [ready, setReady] = useState(false)
  // a web view starting up holds the main thread, so pages wait for the motion.
  const [settled, setSettled] = useState(false)
  useEffect(() => {
    if (!ready) return
    const timer = setTimeout(() => setSettled(true), ENTER_MS + STAGGER_MS * 2)
    return () => clearTimeout(timer)
  }, [ready])
  useEffect(() => {
    let frame = requestAnimationFrame(() => {
      frame = requestAnimationFrame(() => setReady(true))
    })
    return () => cancelAnimationFrame(frame)
  }, [])
  // building a card takes longer than a frame, so the ones to come are built one
  // by one while the row is still, and pages load only then.
  const [paged, setPaged] = useState<ReadonlySet<string>>(new Set())
  useEffect(() => {
    if (moving || !settled || !row.current) return
    const left = row.current.scrollLeft
    const keys = inView(left, 1)
    if (keys.length !== paged.size || keys.some((key) => !paged.has(key))) setPaged(new Set(keys))
    // built cards stay for the way back; building one again mid-scroll drops frames.
    const near = inView(left, AHEAD)
    const kept = shown.map((entry) => entry.key).filter((key) => built.has(key))
    const centre = near.indexOf(keys[keys.length >> 1])
    const missing = near
      .filter((key) => !built.has(key))
      .sort((a, b) => Math.abs(near.indexOf(a) - centre) - Math.abs(near.indexOf(b) - centre))
    if (!missing.length && kept.length === built.size) return
    const build = () => setBuilt(new Set([...kept, ...missing.slice(0, 1)]))
    // a card being read scrolls too, and building beside it would drop its frames.
    const cancel = scheduleWhenIdle(() => {
      if (!deferWhileScrolling(build)) build()
    })
    return () => {
      cancel()
      cancelScrollUpdate(build)
    }
  }, [built, moving, paged, settled, shown])
  return (
    <div className="tm-feed-panel" data-ready={ready || undefined} data-closing={closing || undefined} data-testid="feed-panel">
      <PipCardFaceContext.Provider value={face}>
        <Swift.NavigationStack style={BLUR_FILL} swiftStyle={UNDER_BARS}>
          <Swift.Toolbar>
            <Swift.Toolbar.Content>
              <Swift.ToolbarItem placement="topBarTrailing">
                <Swift.Button testID="feed-panel-close" label="Close Feed" systemImage="newspaper.fill" onPress={closeFeedPanel} />
              </Swift.ToolbarItem>
            </Swift.Toolbar.Content>
          </Swift.Toolbar>
          {/* the stack paints an opaque page behind its content; an empty one shows the app to the blur */}
          <Swift.ViewSlot name="containerBackground" options={{ container: 'navigation' }} style={BLUR_FILL}>
            <Swift.ViewSlot.Content><Swift.Slot height={1}>{null}</Swift.Slot></Swift.ViewSlot.Content>
            <Swift.Slot height={1}>{null}</Swift.Slot>
          </Swift.ViewSlot>
          <div className="tm-feed-panel-blur" onClick={closeFeedPanel} aria-hidden>
            <PanelBlur shown={ready && !closing} />
          </div>
          <div
            ref={row}
            className="tm-feed-panel-row"
            style={{
              gap: CARD_GAP,
              paddingTop: top,
              paddingLeft: insets.left + EDGE,
              paddingRight: insets.right + EDGE,
            }}
            onClick={(event) => {
              if (event.target === event.currentTarget) closeFeedPanel()
            }}
            onScroll={(event) => {
              const left = event.currentTarget.scrollLeft
              buildInView(left)
              setAway(left > EDGE)
              setMoving(true)
            }}
            onScrollEnd={() => setMoving(false)}
          >
            {shown.map((entry, index) => (
              <div
                key={entry.key}
                className="tm-feed-panel-card"
                style={{
                  width: CARD_W,
                  height,
                  borderRadius: DECK_SHEET_RADIUS,
                  boxShadow: pipTileShadow(1),
                  animationDelay: `${Math.min(index, 5) * STAGGER_MS}ms`,
                }}
              >
                {built.has(entry.key) ? (
                  <FeedPanelCard entry={entry} time={relativeTime(entry.timestamp, now)} paged={paged.has(entry.key)} replying={reply?.key === entry.key ? replying : undefined} onReply={onReply} />
                ) : null}
              </div>
            ))}
            {loaded && shown.length === 0 ? (
              <Swift.ContentUnavailableView
                title="Nothing New"
                systemImage="tray"
                actions={[]}
                style={{ width: frame.width - insets.left - insets.right - EDGE * 2, height }}
              />
            ) : null}
          </div>
          <div className="tm-feed-panel-newest" data-shown={away || undefined} style={{ left: insets.left + EDGE }}>
            <WorkspaceGlassButton
              testID="feed-panel-newest"
              label="Back to newest"
              systemImage="chevron.left"
              size={44}
              onPress={() => {
                buildInView(0)
                row.current?.scrollTo({ left: 0, behavior: 'smooth' })
              }}
            >
              {null}
            </WorkspaceGlassButton>
          </div>
        </Swift.NavigationStack>
      </PipCardFaceContext.Provider>
    </div>
  )
}

const WriteIcon = sfSymbolIcon('keyboard')
const DictateIcon = sfSymbolIcon('mic')

type Replying = { lift: number; screenHeight: number; voiceRequest?: MobileVoiceRequest }

const FeedPanelCard = memo(function FeedPanelCard({ entry, time, paged, replying, onReply }: {
  entry: FeedEntry
  time: string
  paged: boolean
  replying?: Replying
  onReply: (key: string, sessionId: string, action: 'focus' | 'start') => void
}) {
  const connection = useTeamMachineConnectionValue()
  const item = entry.share
  const web = shareFloatingSurface(item) === 'web'
  const { sites } = useSites(web)
  const resolved = useMemo(
    () => (item ? resolveSharePipOptions({ connection, sites, item }) : undefined),
    [connection, item, sites],
  )
  const { open: quickLook, element } = useShareQuickLook()
  const url = item?.kind === 'url' ? item.url : undefined
  const words = [entry.question?.title, entry.question?.body || entry.body].filter(Boolean).join('\n\n')
  const copyText = (url ?? (item ? displayPath(item.path) : words))?.trim()
  const sessionId = entry.sessionId?.trim()
  const page = web && paged && resolved?.site ? (
    <MiniWebView
      url={item?.url || resolved.site.url}
      proxyUrl={resolved.proxyUrl}
      cloudSite={resolved.site}
      openLinksExternally
    />
  ) : null
  const { reply, approvalMessage } = useFeedReply(entry)
  const content = (
    <PipControlBand
      bar
      onCopy={copyText ? () => {
        void One.Clipboard.setString(copyText)
        void One.Haptics.impact('soft')
      } : undefined}
      onOpen={url ? () => void openExternalUrl(url)
        : item?.kind === 'file' ? () => void quickLook(item, resolved?.viewUrl)
        : undefined}
      openLabel={item?.kind === 'file' ? 'Open in Quick Look' : undefined}
      onSave={() => {
        void One.Haptics.selection()
        if (entry.saved) setFeedPinned(entry.key, false)
        else saveFeedEntry(entry.key, entry)
      }}
      saved={entry.saved}
      onDownload={item ? () => void downloadOrShareItem(item) : undefined}
    />
  )
  const react = (text: string) => () => void reply(text).catch(() => {})
  const reactions = {
    onApprove: react(approvalMessage),
    onReject: react('Rejected.'),
    onDone: react(DONE_MESSAGE),
    onYouDoIt: react(YOU_DO_IT_MESSAGE),
    onStopHere: react(STOP_HERE_MESSAGE),
  }
  const composerHost = `feed-reply:${entry.key}`
  // the app has one message bar, so it stands in the card being answered and the
  // others show the same icons until one is tapped.
  const bar = replying && sessionId ? (
    <>
      <PortalHost name={composerHost} style={{ position: 'absolute', left: 0, right: 0, bottom: DECK_COMPOSER_CARD_INSET - replying.lift, height: replying.screenHeight }} />
      <PipReplyComposer
        active
        host={composerHost}
        hidden={false}
        lift={replying.lift}
        sideInset={DECK_COMPOSER_CARD_INSET}
        frameLeftInset={0}
        frameRightInset={0}
        sessionId={sessionId}
        onSend={reply}
        {...reactions}
        restActions={content}
        voiceRequest={replying.voiceRequest}
      />
    </>
  ) : (
    <PipContentBar>
      {sessionId ? (
        <>
          <div {...barSlot}><ComposerReactionsMenu reactions={reactions} color="var(--color12)" width={38} height={34} /></div>
          <PipBarIcon label="Write a reply" onPress={() => onReply(entry.key, sessionId, 'focus')}><WriteIcon size={20} /></PipBarIcon>
        </>
      ) : null}
      {content}
      {sessionId ? <PipBarIcon label="Dictate a reply" onPress={() => onReply(entry.key, sessionId, 'start')}><DictateIcon size={18} /></PipBarIcon> : null}
    </PipContentBar>
  )
  const footer = (
    <PipControlBand
      onMinimize={closeFeedPanel}
      onOpenChat={sessionId ? () => void openFocusedChat(sessionId) : undefined}
      onArchive={() => {
        void One.Haptics.impact('soft')
        clearFeedEntry(entry.key, entry)
      }}
      archiveLabel="Clear share"
    />
  )
  return (
    <>
      <FeedPipFace entry={entry} time={time} page={page} footer={footer} bar={bar} />
      {element}
    </>
  )
})
