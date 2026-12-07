import type { FeedEntry } from '~/features/tm/feed/model'
import type { ShareItem, ShareKind } from '~/features/tm/types'
import type { InboxItemRow } from '~/features/tm/zeroSchema'
import { feedEntryForShare } from './sharePip'
import { uiState } from './uiState'

// the share deck's cards, which one is presented and whether it covers the
// screen, kept across launches (specs/mobile-ui-state.md). the deck reads it
// once when it mounts, so a relaunch shows the same cards with no wait for the
// connection; a share's urls are worked out when it renders. a changed file's
// diff and a close reason are live views, so they are not kept.
export type SavedDeckCard =
  | { key: number; id: string; kind: 'share'; entry: FeedEntry }
  | { key: number; id: string; kind: 'task'; taskId: string; parentCardId?: string }
  | { key: number; id: string; kind: 'screen'; host: string }

export type SavedDeck = {
  cards: readonly unknown[]
  front: string
  expanded: boolean
}

const EMPTY_DECK: SavedDeck = { cards: [], front: '', expanded: false }

// the envelope is checked here; each card is checked when the deck restores it,
// so one card an update no longer understands drops alone.
export const savedDeck = uiState<SavedDeck>(
  'pipDeck.cards',
  EMPTY_DECK,
  (stored): stored is SavedDeck =>
    !!stored &&
    typeof stored === 'object' &&
    Array.isArray((stored as SavedDeck).cards) &&
    typeof (stored as SavedDeck).front === 'string' &&
    typeof (stored as SavedDeck).expanded === 'boolean',
)

// a card whose render crashed must not come back on the recovery reload.
export function clearSavedDeckForRecovery() {
  savedDeck.set(EMPTY_DECK)
}

const SHARE_KINDS: readonly ShareKind[] = ['url', 'file', 'folder']

const isOptionalString = (value: unknown): value is string | undefined =>
  value === undefined || typeof value === 'string'

function isShareItem(value: unknown): value is ShareItem {
  if (!value || typeof value !== 'object') return false
  const item = value as Partial<ShareItem>
  return (
    typeof item.id === 'string' &&
    SHARE_KINDS.includes(item.kind as ShareKind) &&
    typeof item.title === 'string' &&
    typeof item.createdAtMs === 'number' &&
    Number.isFinite(item.createdAtMs) &&
    isOptionalString(item.subtitle) &&
    isOptionalString(item.path) &&
    isOptionalString(item.url) &&
    isOptionalString(item.mimeType) &&
    isOptionalString(item.projectId) &&
    isOptionalString(item.sessionId) &&
    isOptionalString(item.machineId) &&
    isOptionalString(item.sourceShareId) &&
    isOptionalString(item.inboxQuestionId)
  )
}

function isQuestion(value: unknown): value is InboxItemRow {
  if (!value || typeof value !== 'object') return false
  const row = value as Partial<InboxItemRow>
  return row.kind === 'question' && typeof row.item_id === 'string' &&
    typeof row.title === 'string' && typeof row.body === 'string'
}

const isStringArray = (value: unknown): value is string[] =>
  Array.isArray(value) && value.every((entry) => typeof entry === 'string')

function isFeedEntry(value: unknown): value is FeedEntry {
  if (!value || typeof value !== 'object') return false
  const entry = value as Partial<FeedEntry>
  return typeof entry.key === 'string' && typeof entry.title === 'string' &&
    typeof entry.createdAt === 'number' && typeof entry.timestamp === 'number' &&
    isOptionalString(entry.body) && isOptionalString(entry.sessionId) && isOptionalString(entry.messageId) &&
    (entry.share === undefined || isShareItem(entry.share)) &&
    (entry.question === undefined || isQuestion(entry.question)) &&
    (entry.imageIds === undefined || isStringArray(entry.imageIds)) &&
    isStringArray(entry.inboxIds) && isStringArray(entry.unreadInboxIds) &&
    typeof entry.needsReply === 'boolean' && typeof entry.unread === 'boolean' && typeof entry.saved === 'boolean'
}

function readLegacyAgentEntry(value: unknown): FeedEntry | undefined {
  if (!value || typeof value !== 'object') return
  const entry = value as { title?: unknown; sessionId?: unknown; notes?: unknown }
  if (typeof entry.title !== 'string' || !isOptionalString(entry.sessionId) || !Array.isArray(entry.notes)) return
  // resume the first note the old card showed. the other notes have their own feed rows.
  const note = entry.notes.find((note) => note?.open) ?? entry.notes[0]
  if (typeof note?.id !== 'string' || typeof note.timestamp !== 'number' || typeof note.body !== 'string') return
  const question = isQuestion(note.question) ? note.question : undefined
  const inboxIds = isStringArray(note.inboxIds) ? note.inboxIds : [note.id]
  return {
    key: question ? `question:${question.item_id}` : `text:${note.id}`,
    title: entry.title,
    sessionId: entry.sessionId,
    body: question ? undefined : note.body,
    imageIds: isStringArray(note.imageIds) ? note.imageIds : undefined,
    messageId: isOptionalString(note.messageId) ? note.messageId : undefined,
    question,
    createdAt: note.timestamp,
    timestamp: note.timestamp,
    needsReply: !!question && question.answered_at_ms == null,
    unread: note.read === false,
    unreadInboxIds: note.read === false ? inboxIds : [],
    inboxIds,
    saved: false,
  }
}

export function restoreSavedDeckCard(value: unknown): SavedDeckCard | undefined {
  if (!value || typeof value !== 'object') return
  const card = value as { key?: unknown; id?: unknown; kind?: unknown; entry?: unknown; item?: unknown; taskId?: unknown; parentCardId?: unknown; host?: unknown }
  const { key, id } = card
  if (typeof key !== 'number' || !Number.isInteger(key) || typeof id !== 'string') return
  switch (card.kind) {
    case 'share': {
      const entry = isFeedEntry(card.entry) ? card.entry : isShareItem(card.item) ? feedEntryForShare(card.item) : undefined
      return entry && { key, id: entry.key, kind: 'share', entry }
    }
    case 'agent': {
      const entry = readLegacyAgentEntry(card.entry)
      return entry && { key, id: entry.key, kind: 'share', entry }
    }
    case 'task':
      if (typeof card.taskId === 'string' && isOptionalString(card.parentCardId))
        return { key, id, kind: 'task', taskId: card.taskId, parentCardId: card.parentCardId }
      return
    case 'screen':
      if (typeof card.host === 'string') return { key, id, kind: 'screen', host: card.host }
  }
}
