import type { ActivityItem } from '~/features/tm/types'
import { boundedActivityGroupPreview } from '~/features/tm/activityGroup'
import { isUserAttachmentShare } from './sessionAttachments'

// This is the platform-neutral conversation ordering contract. Renderers keep
// their own row models, markdown engines, and windowing, but must agree about
// what is durable, optimistic, streaming, and where an attachment belongs.
export type ConversationOrderKind = 'user' | 'activity' | 'question' | 'assistant' | 'attachment' | 'other'

export type ConversationOrderable = {
  tsMs?: number
  seq?: number
  orderKind: ConversationOrderKind
}

export type ConversationOrdering = 'sequence-first' | 'time-first'

export type CanonicalConversationItem = {
  id: string
  item: ActivityItem
  tsMs: number
  seq?: number
  orderKind: ConversationOrderKind
}

export type ConversationQuestionState = {
  latestQuestionId?: string
  activeQuestionId?: string
  answerStatus?: string
}

export type NormalizeConversationOptions = {
  activity?: readonly ActivityItem[]
  awaiting?: boolean
  pendingUsers?: 'pin' | 'chronological'
  includeStreamingAssistant?: boolean
}

export type NormalizedConversation = {
  timeline: CanonicalConversationItem[]
  pendingUsers: ActivityItem[]
  question: ConversationQuestionState
}

function isUnfoldedSend(item: ActivityItem): boolean {
  return item.kind === 'user' && (item.status === 'sending' || item.status === 'queued' || item.status === 'sent')
}

export function normalizeConversation({
  activity = [],
  awaiting = false,
  pendingUsers = 'chronological',
  includeStreamingAssistant = true,
}: NormalizeConversationOptions): NormalizedConversation {
  const question = conversationQuestionState(activity, awaiting)
  const timeline: CanonicalConversationItem[] = []
  const pending: ActivityItem[] = []

  let latestTimelineTime = 0
  if (pendingUsers === 'pin') {
    for (let i = 0; i < activity.length; i++) {
      const item = activity[i]!
      if (!item.streaming && !isUnfoldedSend(item) && (item.tsMs ?? 0) > latestTimelineTime) {
        latestTimelineTime = item.tsMs ?? 0
      }
    }
  }

  let sorted = true
  let prev: CanonicalConversationItem | undefined
  for (let i = 0; i < activity.length; i++) {
    const item = activity[i]!
    if (!includeStreamingAssistant && isStreamingConversationAssistant(item)) continue
    const unfolded = pendingUsers === 'pin' && isUnfoldedSend(item)
    if (unfolded && (item.status === 'queued' || !item.tsMs || item.tsMs > latestTimelineTime)) {
      pending.push(item)
      continue
    }
    const entry: CanonicalConversationItem = {
      id: item.id,
      item,
      tsMs: item.tsMs ?? 0,
      // an unfolded send has a provisional sequence. its send time places it before later work.
      seq: unfolded ? undefined : item.seq,
      orderKind: conversationOrderKind(item),
    }
    if (sorted && prev && compareConversationOrder(prev, entry) > 0) sorted = false
    prev = entry
    timeline.push(entry)
  }
  if (!sorted) timeline.sort(compareConversationOrder)
  placeUploadsBeforeMessages(timeline)
  if (pending.length > 1) {
    pending.sort((a, b) => compareConversationOrder(activityOrderable(a), activityOrderable(b)))
  }
  return { timeline, pendingUsers: pending, question }
}

const UPLOAD_ID_RE = /\/attachments\/att-([0-9a-f]{32})\./g

// A composer upload is stamped with the daemon's send time while its message
// keeps the client's (or the harness echo's) time, so the clocks alone flip
// their order between the optimistic frame and durable sync. The message names
// its uploads, so each upload sits directly above the message that sent it.
function placeUploadsBeforeMessages(timeline: CanonicalConversationItem[]) {
  const uploads = new Map<string, number>()
  timeline.forEach((entry, index) => {
    const path = entry.item.kind === 'share' && entry.item.share?.path
    if (path && isUserAttachmentShare({ path })) uploads.set(/att-([0-9a-f]{32})\./.exec(path)![1]!, index)
  })
  if (!uploads.size) return
  const before = new Map<number, number[]>()
  for (let index = 0; index < timeline.length; index++) {
    const item = timeline[index]!.item
    if (item.kind !== 'user') continue
    for (const [, id] of (item.body || item.title).matchAll(UPLOAD_ID_RE)) {
      const upload = uploads.get(id!)
      if (upload === undefined || upload < index) continue
      before.set(index, [...(before.get(index) ?? []), upload])
      uploads.delete(id!)
    }
  }
  if (!before.size) return
  const moved = new Set([...before.values()].flat())
  const ordered: CanonicalConversationItem[] = []
  timeline.forEach((entry, index) => {
    for (const upload of before.get(index) ?? []) ordered.push(timeline[upload]!)
    if (!moved.has(index)) ordered.push(entry)
  })
  timeline.splice(0, timeline.length, ...ordered)
}

export function isStreamingConversationAssistant(item: ActivityItem): boolean {
  return item.kind === 'assistant' && Boolean(item.streaming)
}

export function conversationOrderKind(item: ActivityItem): ConversationOrderKind {
  switch (item.kind) {
    case 'user':
      return 'user'
    case 'question':
      return 'question'
    case 'assistant':
      return 'assistant'
    case 'tool':
    case 'plan':
    case 'file':
    case 'state':
    case 'control':
    case 'notice':
    case 'lifecycle':
      return 'activity'
    case 'share':
      return 'attachment'
    case 'summary':
      return 'other'
  }
}

export function activityOrderable(item: ActivityItem): ConversationOrderable {
  return { tsMs: item.tsMs, seq: item.seq, orderKind: conversationOrderKind(item) }
}

// If both sides carry server seq it is authoritative. A temporarily incomplete
// row has no reliable seq, so wall clock is the safe fallback; equal timestamps
// follow causal conversation order rather than placing a user's prompt below its
// reply. Modern JS sorting is stable, retaining input order for a true tie.
export function compareConversationOrder(
  a: ConversationOrderable,
  b: ConversationOrderable,
  ordering: ConversationOrdering = 'sequence-first'
): number {
  if (ordering === 'time-first') {
    const at = a.tsMs ?? 0
    const bt = b.tsMs ?? 0
    if (at !== bt) return at - bt
    return (a.seq ?? 0) - (b.seq ?? 0)
  }
  if (a.seq != null && b.seq != null && a.seq !== b.seq) return a.seq - b.seq
  const at = a.tsMs ?? Number.MAX_SAFE_INTEGER
  const bt = b.tsMs ?? Number.MAX_SAFE_INTEGER
  if (at !== bt) return at - bt
  return orderRank(a.orderKind) - orderRank(b.orderKind)
}

export function conversationQuestionState(
  activity: readonly ActivityItem[],
  awaiting: boolean
): ConversationQuestionState {
  let latest: ActivityItem | undefined
  for (const item of activity) {
    if (item.kind !== 'question') continue
    if (!latest || compareConversationOrder(activityOrderable(latest), activityOrderable(item)) < 0) latest = item
  }
  if (!latest) return {}
  return {
    latestQuestionId: latest.id,
    activeQuestionId: awaiting ? latest.id : undefined,
    answerStatus: explicitAnswerStatusFor(latest, activity) ?? (latest.status === 'queued' ? latest.status : undefined),
  }
}

// The question's server id is the stable render/action identity. Option labels
// are part of its semantic revision, so desktop cache keys update if the daemon
// changes the choices without allocating a new question id.
export function conversationQuestionIdentity(item: ActivityItem): string {
  const labels = (item.optionDetails?.length ? item.optionDetails.map((option) => option.label) : item.options ?? [])
    .map((label) => label.trim())
    .filter(Boolean)
  return `${item.id}\u001f${labels.join('\u001e')}`
}

// Operational previews are a transport/UI budget, not a renderer preference:
// preserve the first and latest three records and never fetch or expose the
// omitted full tool bodies in a conversation render pass.
export function boundedConversationActivityPreview<T>(items: readonly T[]): T[] {
  return boundedActivityGroupPreview([...items])
}

function explicitAnswerStatusFor(question: ActivityItem, activity: readonly ActivityItem[]) {
  const labels = new Set(
    (question.optionDetails?.length ? question.optionDetails.map((option) => option.label) : question.options ?? [])
      .map((label) => label.trim())
      .filter(Boolean)
  )
  if (!labels.size) return undefined
  for (let index = activity.length - 1; index >= 0; index--) {
    const item = activity[index]
    if (!item || item.kind !== 'user') continue
    if (compareConversationOrder(activityOrderable(item), activityOrderable(question)) < 0) continue
    if (!isExplicitAnswerStatus(item.status)) continue
    const text = (item.body?.trim() || item.title).trim()
    if (labels.has(text)) return item.status
  }
  return undefined
}

function isExplicitAnswerStatus(status: string | undefined) {
  return status === 'queued' || status === 'sending' || status === 'failed' || status === 'answered'
}

function orderRank(kind: ConversationOrderKind) {
  switch (kind) {
    case 'user':
      return 1
    case 'activity':
      return 2
    case 'question':
      return 3
    case 'assistant':
      return 4
    case 'attachment':
      return 5
    case 'other':
      return 6
  }
}
