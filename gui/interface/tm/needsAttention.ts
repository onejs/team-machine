import { hasPendingDecision } from '~/features/tm/inbox/inboxModel'
import type { InboxItemRow, SessionRow } from '~/features/tm/zeroSchema'
import type { OverviewCard } from './overviewModel'

// what pulls a session into Needs attention, most urgent first.
export type AttentionKind = 'question' | 'approval' | 'limit' | 'error' | 'finished'
const KIND_ORDER: readonly AttentionKind[] = ['question', 'approval', 'limit', 'error', 'finished']

type AttentionSignal = { kind: AttentionKind; atMs: number }

// why a row is in Needs attention, on the row itself
export const ATTENTION_REASON: Record<AttentionKind, string> = {
  question: 'Needs your answer',
  approval: 'Needs approval',
  limit: 'Rate limited',
  error: 'Failed',
  finished: 'Finished',
}

// the person's triage, synced on the session's chat controls so every device
// agrees: a settle hides the session until a newer signal; a snooze also hides
// it until `snoozeUntil`, and only a question, approval or error wakes it early.
export type AttentionTriage = { settledAt?: number; snoozeUntil?: number }

export function attentionTriage(session: Pick<SessionRow, 'chat_controls'>): AttentionTriage {
  const controls = session.chat_controls
  return {
    settledAt: controls?.attention_settled_ms || undefined,
    snoozeUntil: controls?.attention_snooze_until_ms || undefined,
  }
}

export function attentionInboxBySession(rows: readonly InboxItemRow[]): Map<string, AttentionSignal[]> {
  const out = new Map<string, AttentionSignal[]>()
  for (const row of rows) {
    if (!row.session_id) continue
    const signal: AttentionSignal | undefined = hasPendingDecision(row)
      ? { kind: 'question', atMs: row.created_at_ms }
      : row.kind === 'alert' && row.read_at_ms == null
        ? { kind: 'error', atMs: row.last_repeat_ms }
        : undefined
    if (!signal) continue
    const list = out.get(row.session_id)
    if (list) list.push(signal)
    else out.set(row.session_id, [signal])
  }
  return out
}

function cardSignals(card: OverviewCard, inbox: readonly AttentionSignal[] = []): AttentionSignal[] {
  const { session } = card
  const changedAt = Number(session.last_state_change_ms || card.statusSinceMs)
  const out = [...inbox]
  if (card.awaiting) out.push({ kind: 'approval', atMs: changedAt })
  if (session.state === 'limit_wedged') out.push({ kind: 'limit', atMs: changedAt })
  // the summary's read counts once the agent has stopped, from when it stopped:
  // a working agent waits on no one, and each new summary is not a new ask. a
  // summary written before the person replied still describes the old ask.
  const stopped = card.status !== 'working'
  const readAt = Math.min(changedAt, Number(session.latest_summary_ts_ms ?? changedAt))
  if (stopped && card.attentionStatus === 'needs_input') out.push({ kind: 'question', atMs: readAt })
  else if (stopped && card.attentionStatus === 'blocked') out.push({ kind: 'error', atMs: readAt })
  else if (card.attentionStatus === 'done' && card.hasUnseenMessage) {
    out.push({ kind: 'finished', atMs: card.lastAgentMessageTsMs })
  }
  // a pending approval is also a pending question; the row asks for the approval
  if (!session.pending_question?.approval) return out
  return out.map((signal) => signal.kind === 'question' ? { ...signal, kind: 'approval' } : signal)
}

export function attentionKind(
  card: OverviewCard,
  inbox: readonly AttentionSignal[] | undefined,
  triage: AttentionTriage,
  now: number,
): AttentionKind | undefined {
  const settledAt = triage.settledAt ?? -1
  const snoozed = triage.snoozeUntil !== undefined && now < triage.snoozeUntil
  let best: AttentionKind | undefined
  for (const signal of cardSignals(card, inbox)) {
    if (signal.atMs <= settledAt) continue
    if (snoozed && signal.kind === 'finished') continue
    if (!best || KIND_ORDER.indexOf(signal.kind) < KIND_ORDER.indexOf(best)) best = signal.kind
  }
  return best
}

export type AttentionEntry = { card: OverviewCard; kind: AttentionKind }

// keeps the board's immutable order, so rows never reshuffle by activity.
// `held` sessions keep their row while the person is pointing at or reading it.
export function needsAttention(
  cards: readonly OverviewCard[],
  inbox: ReadonlyMap<string, readonly AttentionSignal[]>,
  now: number,
  held: ReadonlyMap<string, AttentionKind> = new Map(),
): AttentionEntry[] {
  const out: AttentionEntry[] = []
  for (const card of cards) {
    const kind = attentionKind(card, inbox.get(card.sessionId), attentionTriage(card.session), now) ?? held.get(card.sessionId)
    if (kind) out.push({ card, kind })
  }
  return out
}

export function nextSnoozeWake(cards: readonly OverviewCard[], now: number): number | undefined {
  let next: number | undefined
  for (const card of cards) {
    const until = attentionTriage(card.session).snoozeUntil
    if (until !== undefined && until > now && (next === undefined || until < next)) next = until
  }
  return next
}

// a triage action releases a held row at once instead of on the next pointer exit.
const HOLD_RELEASE_MS = 5_000

function heldByTriage({ settledAt, snoozeUntil }: AttentionTriage = {}, now: number) {
  return (settledAt !== undefined && now - settledAt < HOLD_RELEASE_MS) || (snoozeUntil !== undefined && now < snoozeUntil)
}

export function resolveHeldAttention(
  previous: readonly AttentionEntry[],
  cards: readonly OverviewCard[],
  inbox: ReadonlyMap<string, readonly AttentionSignal[]>,
  now: number,
  selectedId: string | undefined,
  isHolding: boolean,
): { entries: AttentionEntry[]; deferred: boolean } {
  const shown = new Map(previous.map((entry) => [entry.card.sessionId, entry.kind]))
  const held = new Map<string, AttentionKind>()
  const triaged = new Map(cards.map((card) => [card.sessionId, attentionTriage(card.session)]))
  for (const [id, kind] of shown) {
    if (isHolding && !heldByTriage(triaged.get(id), now)) held.set(id, kind)
  }
  const next = needsAttention(cards, inbox, now, held)
  if (!isHolding) return { entries: next, deferred: false }
  const entries = next.filter((entry) => shown.has(entry.card.sessionId) || entry.card.sessionId === selectedId)
  const unheld = needsAttention(cards, inbox, now)
  const deferred =
    entries.length !== unheld.length ||
    entries.some((entry, idx) => entry.card.sessionId !== unheld[idx]?.card.sessionId)
  return { entries, deferred }
}
