import type { ApiSummaryChunk, ApiWsEvent } from './api'
import { sessionParticipant } from './sessionView'
import { publishSessionThought } from './sessionThought'
import { publishSummaryChunk } from './streamingSummary'
import type { ActivityItem, TeamMachineViewModel } from './types'
import type { SessionRow } from './zeroSchema'
import { activityFrameToItem, appendTimelineEntries, chunkToBlocks, liveOverlayActivityForTimeline, mergeActivity, summaryActivity, timelineToActivity, wsFrameToTimelineEntry } from '../session/timelineModel'

const MAX_NOTICE_LOG = 200
const noticeLog: ActivityItem[] = []

// apply a whole flush of WS frames in one pass. frames mutate a single cloned
// draft in arrival order; the expensive render-activity derive
// (timelineToActivity + mergeActivity, O(timeline)) runs ONCE per session whose
// timeline grew — NOT once per frame. before this, a subscribe replay of a
// heavy session (1931 frames on real soot) ran the derive per frame: O(n²)
// work across ~2k separate React commits — the multi-second select hang.
export function applyFrames(
  previous: TeamMachineViewModel,
  frames: ApiWsEvent[],
  sessionById: ReadonlyMap<string, SessionRow> = new Map(),
  activityLimit?: number,
): TeamMachineViewModel {
  const modelFrames = frames.filter((frame) => {
    switch (frame.type) {
      case 'turn.end':
      case 'thinking':
      case 'summary_chunk':
      case 'activity.tool_call':
      case 'activity.assistant_message':
      case 'activity.user_message':
      case 'activity.question':
      case 'activity.file_change':
      case 'control.ack':
      case 'mutation.failed':
      case 'notice':
        return true
      default:
        return false
    }
  })
  if (modelFrames.length === 0) return previous

  // copy-on-write only the maps that actually change in this flush so untouched
  // slices keep their reference and skip re-rendering unrelated subscribers.
  const next: TeamMachineViewModel = { ...previous }
  const cloned = {
    timeline: false,
    timelineNextSeq: false,
    messages: false,
    contextLoaded: false,
    activity: false,
    streaming: false,
    turnEnd: false,
  }
  const ensureTimeline = () => {
    if (!cloned.timeline) {
      next.timelineBySession = { ...previous.timelineBySession }
      cloned.timeline = true
    }
    return next.timelineBySession
  }
  const ensureTimelineNextSeq = () => {
    if (!cloned.timelineNextSeq) {
      next.timelineNextSeqBySession = { ...previous.timelineNextSeqBySession }
      cloned.timelineNextSeq = true
    }
    return next.timelineNextSeqBySession
  }
  const ensureMessages = () => {
    if (!cloned.messages) {
      next.messagesBySession = { ...previous.messagesBySession }
      cloned.messages = true
    }
    return next.messagesBySession
  }
  const ensureContextLoaded = () => {
    if (!cloned.contextLoaded) {
      next.sessionContextLoadedBySession = { ...previous.sessionContextLoadedBySession }
      cloned.contextLoaded = true
    }
    return next.sessionContextLoadedBySession
  }
  const ensureActivity = () => {
    if (!cloned.activity) {
      next.activityBySession = { ...previous.activityBySession }
      cloned.activity = true
    }
    return next.activityBySession
  }
  const ensureStreaming = () => {
    if (!cloned.streaming) {
      next.streamingBySession = { ...previous.streamingBySession }
      cloned.streaming = true
    }
    return next.streamingBySession
  }
  const ensureTurnEnd = () => {
    if (!cloned.turnEnd) {
      next.turnEndBySession = { ...previous.turnEndBySession }
      cloned.turnEnd = true
    }
    return next.turnEndBySession
  }
  const draft = {
    next,
    ensureTimeline,
    ensureTimelineNextSeq,
    ensureMessages,
    ensureContextLoaded,
    ensureActivity,
    ensureStreaming,
    ensureTurnEnd,
  }
  // sessions whose ordered timeline gained rows this flush.
  const dirtyTimeline = new Set<string>()
  for (const frame of modelFrames) applyFrameToDraft(draft, frame, dirtyTimeline, sessionById)
  for (const sessionId of dirtyTimeline) {
    const entries = next.timelineBySession[sessionId] ?? []
    // re-derive the chat activity from the ordered timeline (one path,
    // consistent ids), then re-attach the non-timeline live items (control /
    // notice / summary) the timeline doesn't carry.
    const nonTimeline = liveOverlayActivityForTimeline(next.activityBySession[sessionId] || [], entries)
    ensureActivity()[sessionId] = mergeActivity(
      timelineToActivity(entries, sessionId), nonTimeline, activityLimit,
    )
  }
  if (
    !cloned.timeline &&
    !cloned.timelineNextSeq &&
    !cloned.messages &&
    !cloned.contextLoaded &&
    !cloned.activity &&
    !cloned.streaming &&
    !cloned.turnEnd
  ) {
    return previous
  }
  return next
}

type FrameDraft = {
  next: TeamMachineViewModel
  ensureTimeline: () => TeamMachineViewModel['timelineBySession']
  ensureTimelineNextSeq: () => TeamMachineViewModel['timelineNextSeqBySession']
  ensureMessages: () => TeamMachineViewModel['messagesBySession']
  ensureContextLoaded: () => TeamMachineViewModel['sessionContextLoadedBySession']
  ensureActivity: () => TeamMachineViewModel['activityBySession']
  ensureStreaming: () => TeamMachineViewModel['streamingBySession']
  ensureTurnEnd: () => TeamMachineViewModel['turnEndBySession']
}

function applyFrameToDraft(
  draft: FrameDraft,
  frame: ApiWsEvent,
  dirtyTimeline: Set<string>,
  sessionById: ReadonlyMap<string, SessionRow>
): void {
  const { next, ensureTimeline, ensureTimelineNextSeq, ensureMessages, ensureContextLoaded, ensureActivity, ensureStreaming, ensureTurnEnd } = draft
  const typed = frame as ApiWsEvent & { type: string; session_id?: string }
  const sessionId = typed.session_id

  switch (typed.type) {
    case 'turn.end': {
      if (frame.type === 'turn.end' && sessionId) {
        if (frame.seq > (next.turnEndBySession[sessionId]?.seq ?? 0)) {
          ensureTurnEnd()[sessionId] = { seq: frame.seq, turnId: frame.turn_id }
        }
        if (next.streamingBySession[sessionId]?.turnId === frame.turn_id) {
          delete ensureStreaming()[sessionId]
        }
      }
      break
    }
    case 'thinking':
      if (frame.type === 'thinking') publishSessionThought(frame.session_id, frame.text)
      break
    case 'summary_chunk': {
      const summaryFrame = typed as typeof typed & { chunk: ApiSummaryChunk }
      if (sessionId) {
        const session = sessionById.get(sessionId)
        const participant = session ? sessionParticipant(session) : undefined
        const harness = session?.harness || 'agent'
        const existing = next.messagesBySession[sessionId] || []
        const id = `${sessionId}:summary:${summaryFrame.chunk.seq}`
        if (!existing.some((msg) => msg.id === id)) {
          ensureMessages()[sessionId] = [
            ...existing.filter((msg) => !msg.id.endsWith(':empty')),
            {
              id,
              from: participant?.id || 'agent:other',
              model: `${harness} summary #${summaryFrame.chunk.seq}`,
              blocks: chunkToBlocks(summaryFrame.chunk),
              tsMs: summaryFrame.chunk.ts_ms,
            },
          ]
        }
        if (!next.sessionContextLoadedBySession[sessionId]) {
          ensureContextLoaded()[sessionId] = true
        }
        const summaryItem = summaryActivity(sessionId, summaryFrame.chunk)
        // the frame beats the daemon's write of latest_summary_* to the browser,
        // so put it on the card now instead of leaving the previous summary up
        // until Zero catches up. per session, so this cannot wake other cards.
        publishSummaryChunk(sessionId, summaryFrame.chunk, summaryItem.body || '')
        ensureActivity()[sessionId] = mergeActivity(next.activityBySession[sessionId] || [], [
          summaryItem,
        ])
      }
      break
    }
    case 'activity.tool_call':
    case 'activity.assistant_message':
    case 'activity.user_message':
    case 'activity.question':
    case 'activity.file_change': {
      if (sessionId) {
        const stream = next.streamingBySession[sessionId]
        if (frame.type === 'activity.assistant_message' && frame.is_streaming) {
          const turnId = frame.turn_id ?? undefined
          if (!frame.text) {
            if (stream && (!turnId || stream.turnId === turnId)) delete ensureStreaming()[sessionId]
            break
          }
          if (turnId && next.turnEndBySession[sessionId]?.turnId === turnId) break
          const timeline = next.timelineBySession[sessionId]
          const seq = positiveNumber(frame.seq) ?? stream?.seq ?? (next.timelineNextSeqBySession[sessionId] ?? timeline?.at(-1)?.seq ?? 0) + 1
          const tsMs = positiveNumber((frame as Record<string, unknown>).ts_ms) ?? (stream?.turnId === turnId ? stream?.tsMs : undefined) ?? Date.now()
          const model = frame.model ?? undefined
          if (
            !stream ||
            stream.text !== frame.text ||
            stream.model !== model ||
            stream.tsMs !== tsMs ||
            stream.seq !== seq ||
            stream.turnId !== turnId
          ) {
            ensureStreaming()[sessionId] = { text: frame.text, model, tsMs, seq, turnId }
          }
          if (!next.sessionContextLoadedBySession[sessionId]) {
            ensureContextLoaded()[sessionId] = true
          }
          break
        }
        // codex's app-server owns draft lifetime. the rollout can deliver a
        // previous reply in the same turn after the new draft is underway.
        if (typed.type === 'activity.assistant_message' && stream && !stream.turnId) {
          delete ensureStreaming()[sessionId]
        }
        // append the row to the ordered timeline by seq (one path — no
        // re-sort). The frame carries the real events.jsonl line seq
        // (`plans/chat-overhaul.md` Phase 1), so it appends past nextSeq
        // exactly where the snapshot ended. the render-activity derive is
        // deferred to applyFrames' post-pass (once per flush, not per frame).
        const entry = wsFrameToTimelineEntry(typed)
        if (entry) {
          // the durable projection applies acp updates to the original call,
          // which may belong to an earlier group.
          if (frame.type !== 'activity.tool_call' || !frame.source?.endsWith('_acp')) {
            const prevEntries = next.timelineBySession[sessionId] ?? []
            const entries = appendTimelineEntries(prevEntries, [entry])
            if (entries !== prevEntries) {
              dirtyTimeline.add(sessionId)
              ensureTimeline()[sessionId] = entries
            }
          }
          const nextSeq = Math.max(next.timelineNextSeqBySession[sessionId] ?? 0, entry.seq)
          if (nextSeq !== next.timelineNextSeqBySession[sessionId]) {
            ensureTimelineNextSeq()[sessionId] = nextSeq
          }
        } else if (!next.timelineBySession[sessionId]?.length) {
          // a frame without a usable seq and no timeline yet — keep the bare
          // item so the row isn't lost on daemons predating the seq stamp.
          ensureActivity()[sessionId] = mergeActivity(
            next.activityBySession[sessionId] || [],
            [activityFrameToItem(typed)]
          )
        }
        if (!next.sessionContextLoadedBySession[sessionId]) {
          ensureContextLoaded()[sessionId] = true
        }
      }
      break
    }
    case 'control.ack': {
      const control = typed as typeof typed & { kind: string; text: string }
      if (sessionId) {
        ensureActivity()[sessionId] = mergeActivity(next.activityBySession[sessionId] || [], [
          {
            id: `${sessionId}:control:${typed.seq}`,
            kind: 'control',
            title: control.kind,
            body: control.text,
          },
        ])
      }
      break
    }
    case 'mutation.failed': {
      // The sync push already told us this write succeeded — it could only
      // report that the work was QUEUED, because the engine's mutator runs
      // inside the push transaction and cannot await the work itself. This
      // frame is the correction, and the only one that ever arrives.
      const failure = typed as typeof typed & {
        message: string
        mutation: string
        client_message_id?: string
      }
      // a send names the Zero row it was addressed to, and the daemon settles
      // that row as `failed` itself, so the feed already shows it; a second
      // notice here would double-report the same failure.
      if (sessionId && failure.client_message_id) break
      // stop/summarize/answer/command draw no addressable row, so report them
      // in their session's feed. Task mutations have no session and land in the
      // global log. Either way the failure is visible instead of log-only.
      const item: ActivityItem = {
        id: `${sessionId || 'global'}:mutation-failed:${failure.mutation}:${typed.seq}`,
        kind: 'notice',
        title: 'error',
        body: `${failure.mutation} failed: ${failure.message}`,
      }
      if (sessionId) {
        ensureActivity()[sessionId] = mergeActivity(
          next.activityBySession[sessionId] || [],
          [item]
        )
      } else {
        noticeLog.push(item)
        if (noticeLog.length > MAX_NOTICE_LOG) noticeLog.splice(0, noticeLog.length - MAX_NOTICE_LOG)
      }
      break
    }
    case 'notice': {
      // FEED-FANOUT-NOTICE-LEAK: notice frames carry an ADDITIVE OPTIONAL `session_id`
      // (daemon 5f13e4b). a SESSION-SCOPED notice (no-fanout, term/control failure,
      // per-session lag) attaches to ITS session's activity so it surfaces in that one
      // session's feed. a GLOBAL notice (no `session_id` — including older daemons that
      // omit the field, so back-compat = all-global) stays in the capped global debug log
      // and is NEVER sprayed across every session (the original leak that rendered a
      // stray 'no fanout for session X' line under every card + tripped the dev toast).
      const notice = typed as typeof typed & {
        message: string
        level: string
        session_id?: string
      }
      const item: ActivityItem = {
        id: `${notice.session_id || 'global'}:notice:${typed.seq}`,
        kind: 'notice',
        title: notice.level,
        body: notice.message,
        // the frame carries no time; without one it sorts before all history
        tsMs: Date.now(),
      }
      if (notice.session_id) {
        ensureActivity()[notice.session_id] = mergeActivity(
          next.activityBySession[notice.session_id] || [],
          [item]
        )
      } else {
        noticeLog.push(item)
        if (noticeLog.length > MAX_NOTICE_LOG) noticeLog.splice(0, noticeLog.length - MAX_NOTICE_LOG)
      }
      break
    }
  }
}

function positiveNumber(value: unknown): number | undefined {
  const number = Number(value)
  return Number.isFinite(number) && number > 0 ? number : undefined
}
