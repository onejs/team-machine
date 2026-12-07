import type { ShareItem } from '~/features/tm/types'
import type { InboxItemRow, SessionRow } from '~/features/tm/zeroSchema'
import {
  buildInboxFeedRows,
  inboxFeedItemSize,
  inboxFeedStickyIndices,
  inboxLatestItems,
  inboxNeighborId,
  inboxPreviewKind,
  inboxScrollOffsetToReveal,
  inboxShareFeedItems,
  isInboxFeedMedia,
  isNetworkShareItem,
  shareAgentSlug,
  shareFromInboxItem,
  INBOX_FEED_HEADER_SIZE,
  INBOX_FEED_MEDIA_SIZE,
  INBOX_FEED_ROW_SIZE,
} from './inboxFeedModel'

const failures: string[] = []
function assert(condition: unknown, message: string) {
  if (!condition) failures.push(message)
}

const NOW = 1_700_000_000_000
const DAY = 86_400_000

function share(partial: Partial<ShareItem> & Pick<ShareItem, 'id' | 'kind'>): ShareItem {
  return {
    title: partial.id,
    createdAtMs: NOW,
    ...partial,
  }
}

function inboxShare(
  partial: Partial<InboxItemRow> & Pick<InboxItemRow, 'item_id' | 'title'>
): InboxItemRow {
  return {
    kind: 'share',
    thread_key: 's1',
    thread_title: 'Codex',
    session_id: 's1',
    machine_id: 'studio',
    project_id: 'team-machine',
    body: '',
    severity: null,
    payload: null,
    read_at_ms: null,
    answered_at_ms: null,
    answer: null,
    answer_data: null,
    muted: false,
    repeat_count: 1,
    created_at_ms: NOW,
    last_repeat_ms: NOW,
    ...partial,
  }
}

assert(
  shareFromInboxItem(
    inboxShare({ item_id: 'q', title: 'Approve', kind: 'question' }),
    new Map()
  ) === null,
  'questions are not inbox shares'
)

const live = share({ id: 'shot', kind: 'file', sessionId: 's1', mimeType: 'image/png' })
const fromRow = shareFromInboxItem(
  inboxShare({
    item_id: 'i-shot',
    title: 'shot.png',
    payload: { share_id: 'shot', mime_type: 'image/png', path: 'shot.png' },
  }),
  new Map([['shot', live]])
)
assert(fromRow?.id === 'shot', 'inbox share rows resolve through the live share item')

const urlOnly = shareFromInboxItem(
  inboxShare({
    item_id: 'i-url',
    title: 'Preview',
    payload: { url: 'https://example.com' },
  }),
  new Map()
)
assert(urlOnly?.kind === 'url' && urlOnly.url === 'https://example.com', 'url payload becomes a url share')

const folderOnly = shareFromInboxItem(
  inboxShare({
    item_id: 'i-dir',
    title: 'gui',
    payload: { path: 'gui' },
  }),
  new Map()
)
assert(folderOnly?.kind === 'folder', 'a path with no mime and no extension is a folder')

const typedFolder = shareFromInboxItem(
  inboxShare({
    item_id: 'i-typed-dir',
    title: 'review.assets',
    payload: {
      share_id: 'share-folder-proof',
      share_kind: 'Folder',
      auto_open: false,
      path: 'review.assets',
    },
  }),
  new Map()
)
assert(
  typedFolder?.kind === 'folder' && typedFolder.autoOpen === false,
  'inbox share payload preserves folder kind and no-open intent for PiP delivery'
)

assert(
  isInboxFeedMedia(share({ id: 'img', kind: 'file', sessionId: 's1', mimeType: 'image/png' })),
  'images are media cards'
)
assert(
  !isInboxFeedMedia(share({ id: 'md', kind: 'file', sessionId: 's1', mimeType: 'text/markdown' })),
  'documents are compact rows'
)

const items = inboxShareFeedItems(
  [
    inboxShare({
      item_id: 'i-old',
      title: 'old',
      created_at_ms: NOW - 2 * DAY,
      last_repeat_ms: NOW - 2 * DAY,
      payload: { share_id: 'old' },
    }),
    inboxShare({
      item_id: 'i-pic',
      title: 'pic',
      payload: { share_id: 'pic' },
    }),
    inboxShare({
      item_id: 'i-alert',
      title: 'down',
      kind: 'alert',
    }),
    inboxShare({
      item_id: 'i-dup',
      title: 'pic again',
      payload: { share_id: 'pic' },
    }),
  ],
  [
    share({ id: 'old', kind: 'file', sessionId: 's1', createdAtMs: NOW - 2 * DAY, mimeType: 'text/plain' }),
    share({ id: 'pic', kind: 'file', sessionId: 's1', mimeType: 'image/png' }),
    share({ id: 'scan', kind: 'file', path: 'ignored.png' }),
  ]
)
assert(items.length === 2, `only unique inbox shares, got ${items.length}`)
assert(items[0]?.id === 'pic', 'newest inbox share leads')
assert(items[1]?.id === 'old', 'older inbox share follows')
assert(!items.some((item) => item.id === 'scan'), 'workspace scans never appear')
assert(isNetworkShareItem(share({ id: 'peer', kind: 'file', sessionId: 's-peer' })), 'peer session shares are network shares')
assert(!isNetworkShareItem(share({ id: 'scan2', kind: 'file', path: 'x.png' })), 'scans without a session are not network shares')
const fromShares = inboxShareFeedItems(
  [],
  [
    share({ id: 'remote', kind: 'file', sessionId: 's-air', createdAtMs: NOW, title: 'from air' }),
    share({ id: 'scan3', kind: 'file', path: 'ignored.png', createdAtMs: NOW }),
  ]
)
assert(fromShares.length === 1 && fromShares[0]?.id === 'remote', 'share_item remotes appear without a local inbox row')
assert(inboxLatestItems(items, 1)[0]?.id === 'pic', 'latest sidebar is a prefix of the feed')
assert(shareAgentSlug({ sessionId: 's1' }, new Map()) === '', 'missing session has no slug')
assert(
  shareAgentSlug(
    { sessionId: 's1' },
    new Map([['s1', { id: 's1', slug: 'review-auth', title: 'Review Auth' } as SessionRow]])
  ) === 'review-auth',
  'inbox rows show the sharing session slug'
)

const rows = buildInboxFeedRows(items, NOW)
assert(rows[0]?.kind === 'day' && rows[0].label === 'Today', `newest day heads the feed, got ${JSON.stringify(rows[0])}`)
assert(rows[1]?.kind === 'item' && rows[1].item.id === 'pic', 'newest share follows its day heading')
assert(rows.filter((row) => row.kind === 'day').length === 2, 'shares from two days get two sticky headings')
assert(inboxFeedStickyIndices(rows)[0] === 0, 'first day heading is sticky')
assert(rows[0] && inboxFeedItemSize(rows[0]) === INBOX_FEED_HEADER_SIZE, 'day headings have a fixed height')
assert(rows[1] && inboxFeedItemSize(rows[1]) === INBOX_FEED_MEDIA_SIZE, 'image cards have the media height')
const doc = rows.find((row) => row.kind === 'item' && row.item.id === 'old')
assert(doc && inboxFeedItemSize(doc) === INBOX_FEED_ROW_SIZE, 'documents use the compact row height')
assert(inboxPreviewKind(share({ id: 'pic', kind: 'file', mimeType: 'image/png' })) === 'image', 'png is an image preview')
assert(inboxPreviewKind(share({ id: 'site', kind: 'url', url: 'https://example.com' })) === 'url', 'url shares stay urls')
assert(inboxNeighborId(items, 'pic', 1) === 'old', 'arrow down walks the share list')
assert(inboxNeighborId(items, 'old', -1) === 'pic', 'arrow up walks the share list')
assert(inboxScrollOffsetToReveal(0, 44, 0, 200) === null, 'a visible first row does not move the list')
assert(inboxScrollOffsetToReveal(8, 44, 0, 200) === 8 * 44 + 44 - 200, 'a row past the bottom pushes the list down')
assert(inboxScrollOffsetToReveal(1, 44, 80, 200) === 44, 'a row above the viewport pulls the list up')

if (failures.length) {
  console.error(`INBOX_FEED_MODEL_FAIL\n${failures.join('\n')}`)
  process.exit(1)
}
console.log('INBOX_FEED_MODEL_PASS cases=28')
