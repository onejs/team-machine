import type { ApiSummaryChunk, ApiTimelineEntry, ApiWsEvent } from '../tm/api'
import { markdownishToBlocks } from '../tm/summaryBlocks'
import { isMeaningfulSessionTitle } from '../tm/sessionTitle'
import type { ActivityItem, ActivityStatus, Msg, MsgBlock, TeamMachineViewModel } from '../tm/types'
import type { MessageRow } from '../tm/zeroSchema'
import { parseTimelineShare } from '../share/shareItems'

export const MAX_TIMELINE_ENTRIES = 2000
export type SummarySession = {
  participantIds: string[]
  harness?: string
  awaitingAnswer?: boolean
  latestSummary?: {
    seq: number
    tsMs: number
    headline: string
    slug?: string
    deltaTitle?: string
    body?: string
    suggestedReplies?: string[]
    status?: string
    statusConfidence?: number
    waitingOn?: string
  }
}

function boundTail<T>(items: T[], max: number): T[] {
  return items.length > max ? items.slice(-max) : items
}

export function statusFromState(state: string | undefined, awaiting: boolean): ActivityStatus {
  if (awaiting) return 'waiting'
  if (state === 'running' || state === 'thinking' || state === 'tool_call') return 'working'
  if (state === 'exited') return 'done'
  return 'idle'
}

export function summaryMessages(
  sessionId: string,
  session: SummarySession | undefined,
  chunks: ApiSummaryChunk[],
  _tailText: string
): Msg[] {
  if (chunks.length) {
    return chunks.map((chunk) => ({
      id: `${sessionId}:summary:${chunk.seq}`,
      from: session?.participantIds[0] || 'agent:other',
      model: `${session?.harness || 'agent'} summary #${chunk.seq}`,
      blocks: chunkToBlocks(chunk),
      tsMs: chunk.ts_ms,
    }))
  }

  // No chunks yet but the daemon has a rolling headline — render it as a
  // one-message preview so the session body isn't blank while the worker is
  // generating the first real summary. Distinct from the chrome-title path
  // (titleForSession), which deliberately IGNORES this headline because it's
  // live status, not stable identity — two sessions with the same headline
  // would collapse to identical sidebar rows. In the body, showing the same
  // headline twice is just informative.
  const headline = session?.latestSummary?.headline
  if (headline && isMeaningfulSessionTitle(headline)) {
    return [
      {
        id: `${sessionId}:summary-headline:${session?.latestSummary?.seq ?? 0}`,
        from: session?.participantIds[0] || 'agent:other',
        model: `${session?.harness || 'agent'} summary`,
        blocks: [{ t: 'p', text: headline }],
        tsMs: session?.latestSummary?.tsMs,
      },
    ]
  }

  if (!session?.awaitingAnswer) return []
  return [
    {
      id: `${sessionId}:summary-placeholder`,
      from: session.participantIds[0] || 'agent:other',
      model: session.harness || 'team-machine',
      blocks: [
        {
          t: 'p',
          lead: 'Awaiting answer',
          text: ' - this session is waiting on user input.',
        },
      ],
    },
  ]
}

export function chunkToBlocks(chunk: ApiSummaryChunk): MsgBlock[] {
  const blocks: MsgBlock[] = []
  const body = summaryChunkMarkdown(chunk)
  const bodyBlocks = body.trim() ? markdownishToBlocks(body) : []
  // delta_title is the per-chunk "what changed" title. headline is stable
  // session naming metadata, not a chat update heading.
  const title = (chunk.delta_title || '').trim()
  if (title && !headlineDuplicatesBody(title, bodyBlocks)) {
    blocks.push({ t: 'h', text: title })
  }
  blocks.push(...bodyBlocks)
  if (chunk.notes) blocks.push({ t: 'p', lead: 'Notes', text: ` — ${chunk.notes}` })
  return blocks.length ? blocks : [{ t: 'p', text: '(empty summary chunk)' }]
}

function normalizeForDedupe(text: string) {
  return text
    .toLowerCase()
    .replace(/[…]+$/g, '')
    .replace(/\.{2,}$/g, '')
    .replace(/^[\s"'`*_#>\-:•●■]+/, '')
    .replace(/^(current state|summary|status):\s*/i, '')
    .replace(/\s+/g, ' ')
    .trim()
}

function headlineDuplicatesBody(headline: string, blocks: MsgBlock[]): boolean {
  const head = normalizeForDedupe(headline)
  if (head.length < 8) return false
  const first = blocks.find((block) => block.t === 'h' || block.t === 'p') as
    | { text?: string }
    | undefined
  if (!first?.text) return false
  const body = normalizeForDedupe(first.text)
  const probe = head.slice(0, Math.min(head.length, 40))
  return body.startsWith(probe) || head.startsWith(body.slice(0, 40))
}

export function summaryChunkMarkdown(chunk: ApiSummaryChunk) {
  const segments = chunk.segments
    ?.map((segment) => segment.md)
    .filter((segment) => segment.trim())
    .join('\n\n')
  if (segments?.trim()) return stripImageMarkers(segments)
  if (chunk.body?.trim()) return stripImageMarkers(chunk.body)
  return stripImageMarkers(
    [...(chunk.current_state || []), ...(chunk.new_activity || [])]
      .filter((line) => line.trim())
      .join('\n')
  )
}

// pasted-image placeholders like "[Image 56]" / "[image #3]" leak from the harness
// transcript into summaries as literal text. drop them (collapse leftover spaces).
function stripImageMarkers(text: string): string {
  return text
    .replace(/\[image[^\]]*\]/gi, '')
    .replace(/[ \t]{2,}/g, ' ')
    .replace(/ +\n/g, '\n')
    .trim()
}


// Project the daemon's append-only chat timeline into the one ordered render
// array the chat lens consumes — WITHOUT re-sorting or synthesizing
// timestamps. Each item carries its server `seq` (raw events.jsonl line
// index), the sole ordering key (`plans/chat-overhaul.md` §3.2). assistant /
// user prose maps to `assistant`/`user` activity items, exactly the kinds the
// old `turnsToActivity` produced — so the existing renderer is unchanged; only
// the ordering source (server seq) differs.
// normalize a question option from any wire shape (a plain string, or an object
// with `{ label, description }`) into the structured form the Feed renders.
function optionDetailFrom(option: unknown): { label: string; description?: string } {
  if (option && typeof option === 'object') {
    const typed = option as { label?: unknown; description?: unknown }
    return {
      label: String(typed.label ?? ''),
      description: typeof typed.description === 'string' ? typed.description : undefined,
    }
  }
  return { label: String(option ?? '') }
}

const timelineItemCache = new WeakMap<ApiTimelineEntry, ActivityItem>()
const knownCleanActivity = new WeakSet<ActivityItem[]>()

export function timelineToActivity(entries: readonly ApiTimelineEntry[], sessionId?: string): ActivityItem[] {
  const covered = activityGroupCoverage(entries)
  const mapped: ActivityItem[] = []
  const seenIds = new Set<string>()
  let hasDuplicateIds = false
  let prevTs = -Infinity
  let sorted = true
  for (let i = 0; i < entries.length; i++) {
    const entry = entries[i]!
    if (entry.kind === 'tool_call' && (covered.ids.has(entry.id) || covered.seqs.has(entry.seq))) continue
    let item = timelineItemCache.get(entry)
    if (!item) {
      item = timelineEntryToActivityItem(entry, sessionId)
      if (!item) continue
      timelineItemCache.set(entry, item)
    }
    if (seenIds.has(item.id)) {
      hasDuplicateIds = true
    } else {
      seenIds.add(item.id)
    }
    const ts = item.tsMs || 0
    if (ts < prevTs) sorted = false
    prevTs = ts
    mapped.push(item)
  }
  const items = dropSupersededRunningToolActivity(mapped)
  if (hasDuplicateIds) {
    // latest occurrence wins when a local optimistic row and its durable echo
    // share an id at different seqs; VirtualList requires unique keys.
    const latestById = new Map<string, number>()
    for (let i = 0; i < items.length; i++) latestById.set(items[i]!.id, i)
    const deduped: ActivityItem[] = []
    let dedupedPrevTs = -Infinity
    let dedupedSorted = true
    for (let i = 0; i < items.length; i++) {
      const item = items[i]!
      if (latestById.get(item.id) !== i) continue
      const ts = item.tsMs || 0
      if (ts < dedupedPrevTs) dedupedSorted = false
      dedupedPrevTs = ts
      deduped.push(item)
    }
    if (dedupedSorted) knownCleanActivity.add(deduped)
    return deduped
  }
  if (sorted) knownCleanActivity.add(items)
  return items
}

function isPendingToolStatus(status: string | undefined): boolean {
  return status === 'running' || status === 'input-streaming' || status === 'input-available'
}

function fleetStartSeq(id: string) {
  const match = /:fleet:(\d+)$/.exec(id)
  return match ? Number(match[1]) : undefined
}

function activityGroupCoverage(entries: readonly ApiTimelineEntry[]): {
  ids: Set<string>
  seqs: Set<number>
} {
  const ids = new Set<string>()
  const seqs = new Set<number>()
  for (let i = 0; i < entries.length; i++) {
    const entry = entries[i]!
    if (entry.kind !== 'activity_group') continue
    const start = fleetStartSeq(entry.id)
    if (start !== undefined) seqs.add(start)
    const items = entry.activity_items
    if (!items) continue
    for (let j = 0; j < items.length; j++) {
      const item = items[j]!
      if (item.id) ids.add(item.id)
      if (typeof item.seq === 'number') seqs.add(item.seq)
      const evtMatch = /^evt-0*(\d+)$/.exec(item.id)
      if (evtMatch) {
        const evtSeq = Number(evtMatch[1])
        if (Number.isFinite(evtSeq)) seqs.add(evtSeq)
      }
    }
  }
  return { ids, seqs }
}

// paired tool events have separate ids. match repeated commands in arrival order,
// and retire unmatched starts once the turn produces its next message.
export function dropSupersededRunningToolActivity(items: ActivityItem[]): ActivityItem[] {
  const pending = new Map<string, { indices: number[]; head: number }>()
  const superseded = new Set<number>()
  const starts = new Map<number, number>()
  let lastTurn = -1
  const track = (key: string, index: number) => {
    const queue = pending.get(key)
    if (queue) queue.indices.push(index)
    else pending.set(key, { indices: [index], head: 0 })
  }
  const settle = (key: string, terminal?: number) => {
    const queue = pending.get(key)
    if (!queue || queue.head === queue.indices.length) return
    const first = queue.indices[queue.head++]!
    superseded.add(first)
    const start = items[first]!.toolStartSeq ?? items[first]!.seq
    if (terminal !== undefined && start !== undefined) starts.set(terminal, start)
  }
  for (let index = 0; index < items.length; index++) {
    const item = items[index]!
    if (item.kind === 'assistant' || item.kind === 'user' || item.kind === 'question') lastTurn = index
    if (item.kind !== 'tool') continue
    const group = item.groupItems
    if (group) {
      if (isPendingToolStatus(item.status) && group.length === 1) {
        const child = group[0]!
        track(`${child.title}\0${child.body ?? ''}`, index)
      } else {
        for (const child of group)
          if (!isPendingToolStatus(child.status)) settle(`${child.title}\0${child.body ?? ''}`)
      }
    } else if (item.status) {
      const key = `${item.title}\0${item.body ?? ''}`
      if (isPendingToolStatus(item.status)) track(key, index)
      else settle(key, index)
    }
  }
  for (const { indices, head } of pending.values()) {
    for (let i = head; i < indices.length && indices[i]! < lastTurn; i++) superseded.add(indices[i]!)
  }
  if (!superseded.size) return items
  const kept: ActivityItem[] = []
  for (let index = 0; index < items.length; index++) {
    if (superseded.has(index)) continue
    const item = items[index]!
    const start = starts.get(index)
    kept.push(start !== undefined && item.toolStartSeq === undefined ? { ...item, toolStartSeq: start } : item)
  }
  return kept
}

function toolResultDetail(result: unknown): string | undefined {
  if (!result || typeof result !== 'object') return undefined
  const value = result as { outcome?: unknown; exit_code?: unknown; message?: unknown }
  const outcome = typeof value.outcome === 'string' ? value.outcome : ''
  const exitCode = typeof value.exit_code === 'number' ? `exit code ${value.exit_code}` : ''
  const message = typeof value.message === 'string' ? value.message.trim() : ''
  if (outcome === 'error') return message || exitCode || 'failed'
  if (outcome === 'ok') return exitCode || 'completed'
  return message || exitCode || undefined
}

// fallback id for a WS frame that arrives without a stable message_id — keyed by
// the raw events.jsonl line seq so it lands at the right cursor position.
function generatedTimelineId(seq: number) {
  return `evt-${String(seq).padStart(6, '0')}`
}

// Zero MessageRow objects are immutable across snapshots; caching by row keeps
// entry identity stable so timelineToActivity hits timelineItemCache instead of
// reparsing every unchanged row on each live message arrival.
const messageRowTimelineCache = new WeakMap<MessageRow, ApiTimelineEntry>()

export function messageRowsToTimelineEntries(rows: readonly MessageRow[]): ApiTimelineEntry[] {
  const visibleRows = rows.length > MAX_TIMELINE_ENTRIES ? rows.slice(-MAX_TIMELINE_ENTRIES) : rows
  return visibleRows.map((row) => {
    const cached = messageRowTimelineCache.get(row)
    if (cached) return cached
    const entry = messageRowToTimelineEntry(row)
    messageRowTimelineCache.set(row, entry)
    return entry
  })
}

function messageRowToTimelineEntry(row: MessageRow): ApiTimelineEntry {
  const base = {
    id: row.id,
    seq: row.seq,
    ts_ms: row.ts_ms,
  }
  const status = row.status == null ? {} : { status: row.status }
  switch (row.kind) {
    case 'message': {
      const role = row.title === 'user' ? 'user' : 'assistant'
      return { ...base, ...status, role, kind: 'message', text: row.body ?? '', sender: row.sender ?? undefined }
    }
    case 'tool_call':
      return {
        ...base,
        ...status,
        role: 'tool',
        kind: 'tool_call',
        tool: row.title || 'tool',
        args_preview: row.body ?? '',
      }
    case 'activity_group': {
      const group = parseStoredActivityGroup(row.body)
      return {
        ...base,
        ...status,
        role: 'tool',
        kind: 'activity_group',
        tool: row.title || 'activity',
        activity_count: group.count,
        activity_summary: group.summary,
        activity_items: group.items,
      }
    }
    case 'question':
      return {
        ...base,
        ...status,
        role: 'question',
        kind: 'question',
        text: row.body ?? '',
        ...(row.options == null ? {} : { options: row.options }),
      }
    case 'plan':
      return { ...base, role: 'tool', kind: 'plan', steps: JSON.parse(row.body ?? '[]') }
    case 'file_change':
      return {
        ...base,
        ...status,
        role: 'file',
        kind: 'file_change',
        path: row.body ?? '',
        change: row.title || undefined,
      }
    case 'session_diff':
      return { ...base, ...status, role: 'file', kind: 'session_diff', text: row.body ?? '' }
    case 'share':
    case 'notice':
      return { ...base, role: 'state', kind: row.kind, text: row.body ?? '' }
    case 'turn_marker':
      return { ...base, ...status, role: 'state', kind: 'turn_marker', marker: row.title || 'turn' }
    default:
      return { ...base, ...status, role: 'state', kind: 'turn_marker', marker: row.title || row.kind }
  }
}

function timelineEntryToActivityItem(entry: ApiTimelineEntry, sessionId?: string): ActivityItem | undefined {
  const base = { id: entry.id, tsMs: entry.ts_ms, seq: entry.seq }
  switch (entry.kind) {
    case 'message':
      return {
        ...base,
        kind: entry.role === 'user' ? 'user' : 'assistant',
        title: entry.role === 'user' ? 'user' : 'assistant',
        body: entry.text || '',
        turnId: entry.turn_id ?? undefined,
        sender: entry.sender,
        status: entry.status,
      }
    case 'tool_call': {
      const result = toolResultDetail(entry.result)
      return {
        ...base,
        kind: 'tool',
        title: entry.tool || 'tool',
        body: entry.args_preview ?? '',
        status: entry.status || '',
        output: result,
        statusDetail: result,
      }
    }
    case 'activity_group': {
      const groupItems = (entry.activity_items ?? []).map((item) => ({
        id: item.id,
        callId: item.call_id,
        kind: item.kind,
        title: item.title,
        body: item.body,
        status: item.status,
        output: item.output,
        statusDetail: item.status_detail,
        tsMs: item.ts_ms,
        seq: item.seq,
      }))
      const latest = groupItems[groupItems.length - 1]
      return {
        ...base,
        kind: 'tool',
        title: entry.tool || `${entry.activity_count ?? groupItems.length} actions`,
        toolStartSeq: fleetStartSeq(entry.id),
        body: latest?.kind === 'tool' ? condenseToolArgs(latest.body) : latest?.body,
        status: entry.status || '',
        groupCount: entry.activity_count ?? groupItems.length,
        groupSummary: activitySummaryOrGeneric(
          entry.activity_summary,
          entry.activity_count ?? groupItems.length
        ),
        groupItems,
      }
    }
    case 'file_change':
      return { ...base, kind: 'file', title: fileChangeTitle(entry.change), body: entry.path || '' }
    case 'question':
      return {
        ...base,
        kind: 'question',
        title: 'question',
        body: entry.text || '',
        status: entry.status,
        options: entry.options?.map((option) => option.label),
        optionDetails: entry.options?.map((option) => ({
          label: option.label,
          description: option.description,
        })),
      }
    case 'plan':
      return { ...base, kind: 'plan', title: 'plan', steps: entry.steps }
    case 'session_diff':
      return { ...base, kind: 'file', title: 'session diff' }
    case 'share': {
      const share = parseTimelineShare(entry.text, sessionId)
      return share && { ...base, kind: 'share', title: share.title, share }
    }
    case 'notice':
      return entry.text ? { ...base, kind: 'lifecycle', title: entry.text } : undefined
    case 'turn_marker':
      return { ...base, kind: 'state', title: entry.marker || 'turn' }
    default:
      return { ...base, kind: 'state', title: entry.role }
  }
}

function activitySummaryOrGeneric(
  summary: ApiTimelineEntry['activity_summary'],
  count: number
): NonNullable<ApiTimelineEntry['activity_summary']> {
  return summary ?? { run: 0, edit: 0, read: 0, search: 0, fetch: 0, todo: 0, other: count, failed: 0 }
}

function parseStoredActivityGroup(body: string | null | undefined): {
  count: number
  summary: NonNullable<ApiTimelineEntry['activity_summary']>
  items: NonNullable<ApiTimelineEntry['activity_items']>
} {
  const emptySummary = { run: 0, edit: 0, read: 0, search: 0, fetch: 0, todo: 0, other: 0, failed: 0 }
  if (!body) return { count: 0, summary: emptySummary, items: [] }
  try {
    const parsed = JSON.parse(body) as {
      count?: unknown
      summary?: Record<string, unknown>
      items?: Array<Record<string, unknown>>
    }
    const items = Array.isArray(parsed.items)
      ? parsed.items.flatMap((item) => {
          if (item.kind !== 'tool' && item.kind !== 'file') return []
          if (typeof item.id !== 'string' || typeof item.title !== 'string') return []
          const kind: 'tool' | 'file' = item.kind
          return [{
            id: item.id,
            call_id: typeof item.call_id === 'string' ? item.call_id : undefined,
            kind,
            title: item.title,
            body: typeof item.body === 'string' ? item.body : undefined,
            status: typeof item.status === 'string' ? item.status : undefined,
            output: typeof item.output === 'string' ? item.output : undefined,
            status_detail: typeof item.status_detail === 'string' ? item.status_detail : undefined,
            ts_ms: typeof item.ts_ms === 'number' ? item.ts_ms : undefined,
            seq: typeof item.seq === 'number' ? item.seq : undefined,
          }]
        })
      : []
    const count = typeof parsed.count === 'number' && Number.isFinite(parsed.count)
      ? Math.max(items.length, Math.floor(parsed.count))
      : items.length
    const countKeys = ['run', 'edit', 'read', 'search', 'fetch', 'todo', 'other', 'failed'] as const
    const parsedSummary = parsed.summary && countKeys.every((key) => typeof parsed.summary?.[key] === 'number')
      ? Object.fromEntries([...countKeys, 'wait', 'notice'].flatMap((key) => {
          const value = parsed.summary![key]
          return typeof value === 'number' ? [[key, Math.max(0, Math.floor(value))]] : []
        })) as NonNullable<ApiTimelineEntry['activity_summary']>
      : undefined
    const summary = activitySummaryOrGeneric(parsedSummary, count)
    return { count, summary, items }
  } catch {
    return { count: 0, summary: emptySummary, items: [] }
  }
}

// the daemon reports `change: "unknown"` when it has structured evidence a file
// was touched but no before/after snapshot to classify the op — honest data,
// but "unknown" as a row label reads as a bug. say what we know: a file changed.
function fileChangeTitle(change: string | undefined) {
  return !change || change === 'unknown' ? 'file changed' : change
}

// Append server timeline entries into the existing array by seq, skipping any
// already present. The array stays sorted by seq because the server emits in
// seq order and we only ever append newer rows — never a re-sort.
export function appendTimelineEntries(
  existing: ApiTimelineEntry[],
  incoming: ApiTimelineEntry[]
): ApiTimelineEntry[] {
  if (!incoming?.length) return existing
  let next = existing
  for (const entry of incoming) {
    // common case: strictly newer than the tail — plain append, no scan. for
    // rows at/behind the tail, ignore them as replay/stale data. retention can
    // trim old seqs out of the window, so scanning and appending an absent old
    // row would violate the append-only ordering invariant.
    const tailSeq = next.length ? next[next.length - 1].seq : 0
    if (entry.seq <= tailSeq) continue
    if (next === existing) next = [...existing]
    // a durable ws frame can share a client-generated local:... id with an
    // earlier optimistic row at a lower seq; retire the earlier row instead of
    // keeping both in the timeline.
    for (let i = next.length - 1; i >= 0; i--) {
      if (next[i]!.id === entry.id) next.splice(i, 1)
    }
    next.push(entry)
  }
  // bound retention to the most recent window. the seq cursor
  // (timelineNextSeqBySession) is independent of what's retained, so incremental polls
  // keep working after old rows are dropped; the array stays seq-sorted because we only
  // ever trim from the front. unbounded growth here was half the OOM (the other half
  // was re-parsing the whole history every poll — now an incremental fetch).
  return boundTail(next, MAX_TIMELINE_ENTRIES)
}

function timelineMaxSeq(entries: readonly ApiTimelineEntry[]): number {
  let maxSeq = 0
  for (const entry of entries) maxSeq = Math.max(maxSeq, entry.seq)
  return maxSeq
}

export function compareTimelineEntry(a: ApiTimelineEntry, b: ApiTimelineEntry): number {
  return a.seq - b.seq || a.ts_ms - b.ts_ms || (a.id < b.id ? 1 : a.id > b.id ? -1 : 0)
}

export function isAuxiliaryTimelineEntry(entry: ApiTimelineEntry): boolean {
  return entry.kind === 'share' || entry.kind === 'notice'
}

export function mergeTimelineEntriesByIdSeq(
  existing: readonly ApiTimelineEntry[],
  incoming: readonly ApiTimelineEntry[]
): ApiTimelineEntry[] {
  if (!incoming.length) return [...existing]
  const incomingIds = new Set(incoming.map((entry) => entry.id))
  const incomingSeqs = new Set(incoming.filter((entry) => !isAuxiliaryTimelineEntry(entry)).map((entry) => entry.seq))
  const covered = activityGroupCoverage(incoming)
  for (const id of covered.ids) incomingIds.add(id)
  for (const seq of covered.seqs) incomingSeqs.add(seq)
  const merged = [
    ...existing.filter((entry) => !incomingIds.has(entry.id) &&
      (isAuxiliaryTimelineEntry(entry) || !incomingSeqs.has(entry.seq))),
    ...incoming,
  ].sort(compareTimelineEntry)
  return boundTail(merged, MAX_TIMELINE_ENTRIES)
}

export function mergeSelectedMessageTimelineWindow({
  current,
  zeroEntries,
  zeroComplete,
}: {
  current: readonly ApiTimelineEntry[]
  zeroEntries: readonly ApiTimelineEntry[]
  zeroComplete: boolean
}): ApiTimelineEntry[] {
  if (!zeroEntries.length) return current.length ? [...current] : []
  if (!zeroComplete) return mergeTimelineEntriesByIdSeq(current, zeroEntries)

  const zeroMaxSeq = timelineMaxSeq(zeroEntries)
  const zeroIds = new Set(zeroEntries.map((entry) => entry.id))
  const zeroSeqs = new Set(zeroEntries.filter((entry) => !isAuxiliaryTimelineEntry(entry)).map((entry) => entry.seq))
  const covered = activityGroupCoverage(zeroEntries)
  for (const id of covered.ids) zeroIds.add(id)
  for (const seq of covered.seqs) zeroSeqs.add(seq)
  // Zero is authoritative for its loaded window, but WS/local rows can lead it.
  // Keep only the live tail beyond the snapshot cursor and dedupe by both keys:
  // optimistic sends converge by id, while older WS fallback ids converge by seq.
  const liveTail = current.filter(
    (entry) => !isAuxiliaryTimelineEntry(entry) && entry.seq >= zeroMaxSeq &&
      !zeroIds.has(entry.id) && !zeroSeqs.has(entry.seq)
  )
  return boundTail([...zeroEntries, ...liveTail].sort(compareTimelineEntry), MAX_TIMELINE_ENTRIES)
}

export function activityToItem(id: string, activity: { type?: string; [key: string]: unknown }, tsMs?: number) {
  switch (activity.type) {
    case 'tool_call': {
      const result = toolResultDetail(activity.result)
      return {
        id,
        kind: 'tool',
        title: String(activity.tool || 'tool'),
        body: String(activity.args_preview ?? ''),
        status: String(activity.status || ''),
        output: result,
        statusDetail: result,
        tsMs,
      } satisfies ActivityItem
    }
    case 'assistant_message':
      return {
        id,
        kind: 'assistant',
        title: 'assistant',
        body: String(activity.text || ''),
        tsMs,
      } satisfies ActivityItem
    case 'user_message':
      return {
        id,
        kind: 'user',
        title: 'user',
        body: String(activity.text || ''),
        tsMs,
      } satisfies ActivityItem
    case 'question': {
      const details = Array.isArray(activity.options)
        ? activity.options.map((option) => optionDetailFrom(option))
        : undefined
      return {
        id,
        kind: 'question',
        title: 'question',
        body: String(activity.prompt || ''),
        options: details?.map((detail) => detail.label),
        optionDetails: details,
        tsMs,
      } satisfies ActivityItem
    }
    case 'file_change':
      return {
        id,
        kind: 'file',
        title: fileChangeTitle(activity.change == null ? undefined : String(activity.change)),
        body: String(activity.path || ''),
        tsMs,
      } satisfies ActivityItem
    default:
      // unknown activity types: surface the type as a clean state row but never dump
      // the raw JSON payload inline — that floods the timeline with noise that stacks
      // up. the type label is enough; details belong in the log lens.
      return {
        id,
        kind: 'state',
        title: String(activity.type || 'activity'),
        tsMs,
      } satisfies ActivityItem
  }
}

const TOOL_ARGS_MAX = 120
const CONDENSED_TOOL_ARGS_CACHE_MAX = 1024
const condensedToolArgsCache = new Map<string, string>()

// tool_call args_preview can be multi-KB JSON. dumping it inline floods the
// timeline, so condense to a compact one-line summary: for object args show the
// key whose value is most "path/command-like" (or just the keys), otherwise the
// raw text — then hard-truncate to TOOL_ARGS_MAX.
export function condenseToolArgs(raw: unknown): string {
  if (typeof raw === 'string') {
    const cached = condensedToolArgsCache.get(raw)
    if (cached !== undefined) return cached
  }
  const text = String(raw ?? '').trim()
  if (!text) return ''
  let condensed = text
  if (text.startsWith('{') || text.startsWith('[')) {
    try {
      const parsed = JSON.parse(text)
      condensed = compactArgs(parsed) || text
    } catch {
      condensed = text
    }
  }
  condensed = condensed.replace(/\s+/g, ' ').trim()
  const result = condensed.length > TOOL_ARGS_MAX ? `${condensed.slice(0, TOOL_ARGS_MAX - 1)}…` : condensed
  if (typeof raw === 'string') {
    if (condensedToolArgsCache.size >= CONDENSED_TOOL_ARGS_CACHE_MAX) {
      condensedToolArgsCache.clear()
    }
    condensedToolArgsCache.set(raw, result)
  }
  return result
}

function compactArgs(parsed: unknown): string {
  if (Array.isArray(parsed)) return parsed.map((v) => scalarArg(v)).filter(Boolean).join(', ')
  if (parsed && typeof parsed === 'object') {
    const entries = Object.entries(parsed as Record<string, unknown>)
    // prefer the obviously meaningful arg (command/path/pattern/query) when present.
    const primary = entries.find(([key]) => /command|cmd|path|file|pattern|query|url|content/i.test(key))
    if (primary && scalarArg(primary[1])) {
      const value = scalarArg(primary[1])
      return /command|cmd/i.test(primary[0]) ? value : `${primary[0]}: ${value}`
    }
    return entries
      .map(([key, value]) => {
        const scalar = scalarArg(value)
        return scalar ? `${key}: ${scalar}` : key
      })
      .join(', ')
  }
  return scalarArg(parsed)
}

function scalarArg(value: unknown): string {
  if (value == null) return ''
  if (typeof value === 'string') return value.replace(/\s+/g, ' ').trim()
  if (typeof value === 'number' || typeof value === 'boolean') return String(value)
  return ''
}

export function summaryActivity(sessionId: string, chunk: ApiSummaryChunk): ActivityItem {
  return {
    id: `${sessionId}:summary:${chunk.seq}`,
    kind: 'summary',
    title: chunk.delta_title || chunk.headline || `summary #${chunk.seq}`,
    body: summaryChunkMarkdown(chunk),
    tsMs: chunk.ts_ms,
    status: chunk.source,
  }
}

// activity is a recency feed, not durable history — cap it to the most recent
// items. Every activity array funnels through here (WS frames, the 5s poll rebuild
// from server turns, optimistic sends, summaries, notices), so this is the one place
// to bound growth. Without the cap a long-running session leaked two ways: (1)
// activityBySession[id] grew without bound for hours, and (2) applyFrame re-runs
// mergeActivity(fullArray, [oneItem]) on EVERY WS frame, so each event re-built a Map
// of all items and re-sorted the whole array — O(n log n) per event, getting jankier
// the longer you watch a busy session. The durable record is the rolling summary
// (messagesBySession), so trimming the oldest live events loses nothing the user
// relies on. Mirrors the terminal-frame cap (120) already in this file.
export const ACTIVITY_MAX = 600
export function activityWithStreaming(
  sessionId: string,
  activity: ActivityItem[] | undefined,
  stream: TeamMachineViewModel['streamingBySession'][string],
) {
  const item: ActivityItem = {
    id: `${sessionId}:streaming`,
    kind: 'assistant',
    title: 'assistant',
    body: stream.text,
    tsMs: stream.tsMs,
    seq: stream.seq,
    streaming: true,
  }
  return mergeActivity(activity ?? [], [item], (activity?.length ?? 0) + 1)
}

export function mergeActivity(primary: ActivityItem[], secondary: ActivityItem[], limit = ACTIVITY_MAX) {
  if (knownCleanActivity.has(primary)) {
    if (secondary.length === 0) {
      if (primary.length <= limit) return primary
      const trimmed = primary.slice(-limit)
      knownCleanActivity.add(trimmed)
      return trimmed
    }
    if (secondary.length === 1) {
      const next = secondary[0]!
      const nextTs = next.tsMs || 0
      const len = primary.length
      if (len === 0) {
        const result = [next]
        knownCleanActivity.add(result)
        return result
      }
      // scan from the tail since live updates almost always hit or follow the end.
      let existingIndex = -1
      for (let i = len - 1; i >= 0; i--) {
        if (primary[i]!.id === next.id) {
          existingIndex = i
          break
        }
      }
      if (existingIndex === -1 && nextTs >= (primary[len - 1]!.tsMs || 0)) {
        const start = len >= limit ? len - limit + 1 : 0
        const out = new Array<ActivityItem>(len - start + 1)
        for (let i = start; i < len; i++) out[i - start] = primary[i]!
        out[len - start] = next
        knownCleanActivity.add(out)
        return out
      }
      if (existingIndex >= 0) {
        const prevTs = primary[existingIndex]!.tsMs || 0
        const beforeOk = existingIndex === 0 || (primary[existingIndex - 1]!.tsMs || 0) <= nextTs
        const afterOk = existingIndex === len - 1 || nextTs <= (primary[existingIndex + 1]!.tsMs || 0)
        if (nextTs === prevTs || (beforeOk && afterOk)) {
          const out = primary.slice()
          out[existingIndex] = next
          const result = out.length > limit ? out.slice(-limit) : out
          knownCleanActivity.add(result)
          return result
        }
      }
    }
  }
  const byId = new Map<string, ActivityItem>()
  for (let i = 0; i < primary.length; i++) {
    const item = primary[i]!
    byId.set(item.id, item)
  }
  for (let i = 0; i < secondary.length; i++) {
    const item = secondary[i]!
    byId.set(item.id, item)
  }
  const merged: ActivityItem[] = new Array(byId.size)
  let index = 0
  let sorted = true
  let prevTs = -Infinity
  for (const item of byId.values()) {
    const ts = item.tsMs || 0
    if (ts < prevTs) sorted = false
    prevTs = ts
    merged[index++] = item
  }
  if (!sorted) {
    merged.sort((a, b) => (a.tsMs || 0) - (b.tsMs || 0))
  }
  const result = merged.length > limit ? merged.slice(-limit) : merged
  knownCleanActivity.add(result)
  return result
}


export function activityFrameToItem(frame: ApiWsEvent & { type: string; session_id?: string }): ActivityItem {
  const typed = frame as typeof frame & Record<string, unknown>
  const id = `${typed.session_id || 'session'}:${typed.type}:${typed.seq || Date.now()}`
  const activityType = typed.type.replace('activity.', '')
  return activityToItem(id, { ...typed, type: activityType }, undefined)
}

// live items that are not part of the finished-message table — control acks,
// notices, summary pings, and locally sent user messages — kept across a
// timeline re-derive until a real timeline row with the same id arrives.
//
// `sent` stays here until the daemon's client-identified injection row reaches
// the timeline. That row is written with the same id at PTY delivery, so the
// overlay retires by identity without depending on a later harness echo.
export function isLiveOverlayActivity(item: ActivityItem): boolean {
  return (
    item.kind === 'control' ||
    item.kind === 'notice' ||
    item.kind === 'summary' ||
    (item.kind === 'user' &&
      (item.status === 'queued' ||
        item.status === 'sending' ||
        item.status === 'sent' ||
        item.status === 'failed'))
  )
}

export function liveOverlayActivityForTimeline(
  activity: ActivityItem[],
  timeline: ApiTimelineEntry[]
): ActivityItem[] {
  let overlays: ActivityItem[] | undefined
  for (let i = 0; i < activity.length; i++) {
    const item = activity[i]!
    if (isLiveOverlayActivity(item)) {
      if (!overlays) overlays = []
      overlays.push(item)
    }
  }
  if (!overlays) return []
  const timelineIds = new Set<string>()
  for (let i = 0; i < timeline.length; i++) {
    timelineIds.add(timeline[i]!.id)
  }
  return overlays.filter((item) => !timelineIds.has(item.id))
}

function lastDurableActivityItem(activity: readonly ActivityItem[]): ActivityItem | undefined {
  for (let i = activity.length - 1; i >= 0; i--) {
    const item = activity[i]!
    if (!isLiveOverlayActivity(item)) return item
  }
  return undefined
}

function sameActivityTail(a: ActivityItem | undefined, b: ActivityItem | undefined): boolean {
  if (a === b) return true
  if (!a || !b) return false
  return (
    a.id === b.id &&
    a.seq === b.seq &&
    a.status === b.status &&
    a.body === b.body &&
    a.title === b.title &&
    a.groupCount === b.groupCount
  )
}

// prefer preloaded Zero rows over a stale persisted snapshot from an earlier visit
// so reopening an active chat paints its latest tail on frame 1 instead of popping
// new rows in after the passive bridge effect runs.
export function selectSessionActivity(
  stored: ActivityItem[] | undefined,
  immediate: ActivityItem[] | undefined,
): ActivityItem[] | undefined {
  if (!immediate?.length) return stored
  if (!stored?.length) return immediate
  const storedTail = lastDurableActivityItem(stored)
  const immediateTail = immediate[immediate.length - 1]
  if (sameActivityTail(storedTail, immediateTail)) return stored
  const storedSeq = storedTail?.seq ?? 0
  const immediateSeq = immediateTail?.seq ?? 0
  // keep stored when it already holds a newer durable seq (e.g. live stream ahead of query).
  if (storedSeq > immediateSeq) return stored
  const hasOverlay = stored.some(isLiveOverlayActivity)
  if (!hasOverlay) return immediate
  const immediateIds = new Set(immediate.map((item) => item.id))
  const overlays = stored.filter((item) => isLiveOverlayActivity(item) && !immediateIds.has(item.id))
  return overlays.length ? mergeActivity(immediate, overlays) : immediate
}

function parseAgentMailSender(raw: string): {
  text: string
  sender: NonNullable<ApiTimelineEntry['sender']>
} | null {
  const trimmed = raw.trimStart()
  if (!trimmed.startsWith('[team-machine] ')) return null
  const rest = trimmed.slice('[team-machine] '.length)
  const makeSender = (rawFrom: string) => {
    const clean = rawFrom.trim()
    const paren = clean.match(/^([^\s(]+)\s*\(([^)]+)\)$/)
    const id = paren ? paren[1]! : clean
    const label = paren ? paren[2]!.trim() : undefined
    if (!id || id === 'user' || id === 'team-machine') return null
    return {
      kind: 'principal' as const,
      actor_kind: 'agent_session' as const,
      id,
      ...(label ? { label } : {}),
    }
  }
  if (rest.startsWith('agent mail from ')) {
    const nl = rest.indexOf('\n')
    if (nl < 0) return null
    const fromLine = rest
      .slice('agent mail from '.length, nl)
      .replace(/\s*\(not the user;[^)]*\)\s*$/, '')
      .trim()
    const sender = makeSender(fromLine)
    if (!sender) return null
    const payload = rest
      .slice(nl + 1)
      .trimEnd()
      .replace(/\n?\[team-machine\] end agent mail$/, '')
      .trim()
    return payload ? { text: payload, sender } : null
  }
  const nudge = rest.startsWith('priority ') ? rest.slice('priority '.length) : rest
  const mailMatch = nudge.match(/^mail #\d+ from ([^\n:]+?)(?: \(sent [^)]*\))?:\s*([\s\S]+)$/)
  if (mailMatch) {
    const sender = makeSender(mailMatch[1]!)
    if (!sender) return null
    const payload = mailMatch[2]!.trimStart()
    return payload ? { text: payload, sender } : null
  }
  const legacyMatch = rest.match(/^message from agent ([^\n:]+):\s*([\s\S]+)$/)
  if (legacyMatch) {
    const sender = makeSender(legacyMatch[1]!)
    if (!sender) return null
    const payload = legacyMatch[2]!.trimStart()
    return payload ? { text: payload, sender } : null
  }
  return null
}

// Map a typed WS activity frame to a server timeline entry, keyed by the raw
// events.jsonl line seq (`plans/chat-overhaul.md` §3.1) so it appends to the
// append-only timeline at exactly the cursor the snapshot ended at.
export function wsFrameToTimelineEntry(
  frame: ApiWsEvent & { type: string; session_id?: string }
): ApiTimelineEntry | null {
  const typed = frame as typeof frame & Record<string, unknown>
  const seq = Number(typed.seq)
  if (!Number.isFinite(seq) || seq <= 0) return null
  const sessionId = typeof typed.session_id === 'string' && typed.session_id ? typed.session_id : 'session'
  const id = typeof typed.message_id === 'string' && typed.message_id ? typed.message_id : `${sessionId}:${generatedTimelineId(seq)}`
  const tsMs = Number(typed.ts_ms) || Date.now()
  const base = { seq, id, ts_ms: tsMs, turn_id: typeof typed.turn_id === 'string' ? typed.turn_id : undefined }
  switch (typed.type) {
    case 'activity.assistant_message':
      return { ...base, role: 'assistant', kind: 'message', text: String(typed.text ?? ''), model: typeof typed.model === 'string' ? typed.model : undefined }
    case 'activity.user_message': {
      const rawText = String(typed.text ?? '')
      const wireSender =
        typed.sender && typeof typed.sender === 'object'
          ? (typed.sender as ApiTimelineEntry['sender'])
          : undefined
      if (wireSender) {
        return { ...base, role: 'user', kind: 'message', text: rawText, sender: wireSender }
      }
      const parsed = parseAgentMailSender(rawText)
      if (parsed) {
        return { ...base, role: 'user', kind: 'message', text: parsed.text, sender: parsed.sender }
      }
      return { ...base, role: 'user', kind: 'message', text: rawText }
    }
    case 'activity.tool_call':
      return { ...base, role: 'tool', kind: 'tool_call', tool: String(typed.tool ?? 'tool'), args_preview: String(typed.args_preview ?? ''), status: typeof typed.status === 'string' ? typed.status : undefined }
    case 'activity.question':
      return {
        ...base,
        role: 'question',
        kind: 'question',
        text: String(typed.prompt ?? ''),
        options: Array.isArray(typed.options)
          ? typed.options.map((option) => optionDetailFrom(option))
          : undefined,
      }
    case 'activity.file_change':
      return { ...base, role: 'file', kind: 'file_change', path: String(typed.path ?? ''), change: typeof typed.change === 'string' ? typed.change : undefined }
    default:
      return null
  }
}
