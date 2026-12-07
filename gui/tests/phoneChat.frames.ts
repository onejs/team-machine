import { jumpToLatestButton } from '../interface/tm/mobile/jumpToLatestButtonContract'

export const ROW_PREFIX = 'session-feed-row:'
export const FIXTURE_VIEWPORT = 'phone-chat-test-viewport'
export const LAST_MESSAGE = 224
export const FIXTURE_EPOCH = Date.UTC(2026, 5, 4, 22)
// the fixture's clock: the stress chat opens between its last message and the rows that arrive live
export const FIXTURE_OPENED_MS = FIXTURE_EPOCH + (LAST_MESSAGE + 0.5) * 1000
export const FIXTURE_COMMANDS = ['echo phone-chat-first', 'echo phone-chat-second', 'echo phone-chat-third']

export type FixtureAction =
  | { type: 'enter'; replaceSnapshot?: boolean; withCommands?: boolean; active?: boolean }
  | { type: 'leave' | 'open-chat' | 'back' }
  | { type: 'seek'; offset: number }
  | { type: 'page'; alsoAppend?: boolean }
  | { type: 'append' | 'insert-command' | 'catch-up' | 'send' }
  | { type: 'stream'; text: string }

type PhoneChatFixture = {
  act(action: FixtureAction): void
  read(): ChatFrame
  requestedPages(): number
  settledAtEnd: typeof settledAtEnd
}

declare global {
  var phoneChatFixture: PhoneChatFixture | undefined
}

type FrameRow = {
  id: string
  x: number
  y: number
  width: number
  height: number
  opacity: number
  clip: number
  offset: number
}

export type ChatFrame = {
  focused: boolean
  jumpPresent: boolean
  feed: {
    y: number
    width: number
    height: number
    topInset: number
    bottomInset: number
    scroll: number
    minScroll: number
    maxScroll: number
  } | null
  rows: FrameRow[]
  mounted: number
}

export function isVisibleInChat(row: FrameRow, feed: NonNullable<ChatFrame['feed']>) {
  return row.opacity >= 0.02 &&
    Math.min(feed.height - feed.bottomInset, row.y + row.height - row.clip) > Math.max(feed.topInset, row.y)
}

export function settledAtEnd(frames: ChatFrame[], tail: string, tolerance: number) {
  const latest = frames.at(-1)
  const current = latest?.feed
  const previous = frames.at(-2)?.feed
  return !!current && !latest.jumpPresent && previous?.scroll === current.scroll && previous.maxScroll === current.maxScroll &&
    Math.abs(current.scroll - current.maxScroll) <= tolerance &&
    latest.rows.some((row) => row.id === tail && isVisibleInChat(row, current))
}

type NativeElement = HTMLElement & {
  props: {
    accessibility?: { identifier?: string }
    scroll?: { adjustedInset?: { top: number; bottom: number } }
  }
  children: NativeElement[]
  geometry(): { scrollTop: number; scrollHeight: number; clientHeight: number }
}

function nativeViewport(element: NativeElement | null): NativeElement | null {
  if (!element) return null
  if (element.props.accessibility?.identifier === 'session-feed') return element
  for (const child of element.children) {
    const list = nativeViewport(child)
    if (list) return list
  }
  return null
}

export function readChatFrame(chat?: string, native = false): ChatFrame {
  const scope = document.querySelector(`[data-testid="${chat ? `focused-chat:${chat}` : FIXTURE_VIEWPORT}"]`)
  const chatBounds = scope?.getBoundingClientRect()
  const focused = chat
    ? !!chatBounds?.height && chatBounds.x < window.innerWidth && chatBounds.x + chatBounds.width > 0
    : !!scope?.hasAttribute('data-entered')
  const jumpPresent = !!scope?.querySelector(`[id="${jumpToLatestButton.id}"]`)
  // iOS ScrollView exposes its identifier through accessibility.
  const nativeList = native ? nativeViewport(scope as NativeElement | null) : null
  const list = native ? nativeList : scope?.querySelector('[data-testid="session-feed"]')
  const bounds = list?.getBoundingClientRect()
  if (!list || !bounds?.height) return { focused, jumpPresent, feed: null, rows: [], mounted: 0 }

  const elements = Array.from(scope!.querySelectorAll(`[data-testid^="${ROW_PREFIX}"]`))
    .filter((element) => list.contains(element))
  const margin = native ? 250 : 0
  const rows: FrameRow[] = []
  for (const element of elements) {
    const rect = element.getBoundingClientRect()
    const y = rect.y - bounds.y
    if (rect.width <= 0 || rect.height <= 0 || y >= bounds.height + margin) continue
    const host = native ? null : element.closest('[data-one-list-key]')
    const projection = host && getComputedStyle(host)
    const edge = projection && /^polygon\(0px 0px, 100% 0px, 100% ([\d.]+)px,/.exec(projection.clipPath)
    const clip = edge ? rect.height - Number(edge[1]) : 0
    if (y + rect.height - clip <= -margin) continue
    rows.push({
      id: element.getAttribute('data-testid')!.slice(ROW_PREFIX.length),
      x: rect.x - bounds.x,
      y,
      width: rect.width,
      height: rect.height,
      opacity: Number.parseFloat(projection?.opacity || '1'),
      clip,
      offset: projection && projection.transform !== 'none' ? new DOMMatrixReadOnly(projection.transform).m42 : 0,
    })
  }
  rows.sort((a, b) => a.y - b.y)
  const insets = nativeList?.props.scroll?.adjustedInset
  const content = !native && list.children[0]
  const padding = content ? getComputedStyle(content) : null
  const topInset = insets?.top ?? Number.parseFloat(padding?.paddingTop || '0')
  const bottomInset = insets?.bottom ?? Number.parseFloat(padding?.paddingBottom || '0')
  const { scrollTop, scrollHeight, clientHeight } = nativeList?.geometry() ?? list
  const minScroll = native ? -topInset : 0
  return {
    focused,
    jumpPresent,
    feed: {
      y: bounds.y,
      width: bounds.width,
      height: bounds.height,
      topInset,
      bottomInset,
      scroll: scrollTop,
      minScroll,
      maxScroll: Math.max(minScroll, scrollHeight - clientHeight + (native ? bottomInset : 0)),
    },
    rows,
    mounted: elements.length,
  }
}
