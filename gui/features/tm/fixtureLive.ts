// live load for fixture perf builds (TM_PERF_LIVE=1 with TM_FIXTURE_ONLY=1).
//
// a performance journey has to show the hitches a real fleet causes: a long chat
// whose newest turn keeps streaming, tool calls that start and finish, and
// sidebar rows whose status changes under the user's finger. this drives the
// same entry points the live app uses: the open chat's timeline is seeded the
// way the Zero snapshot seeds it, then websocket frames go through the store's
// own frame handler (buffered and flushed like a socket), and session rows
// change the way Zero replaces a changed row. live builds never load it.

import { useEffect, useRef, useSyncExternalStore } from 'react'
import { PHONE_CHAT_STRESS_ID, PHONE_CHAT_STRESS_REPLY_SEQ, phoneChatStressStream } from '../../interface/tm/mobile/phoneChatFixture'

import {
  isLiveOverlayActivity,
  liveOverlayActivityForTimeline,
  mergeActivity,
  timelineToActivity,
} from '../session/timelineModel'
import type { ApiTimelineEntry, ApiWsEvent } from './api'
import { DEMO_ACTIVITY_LIMIT, DEMO_STREAM_SESSIONS, DEMO_STREAM_TEXTS } from './demoFixture'
import { envValue, MAC_SHOWCASE } from './env'
import { frozenDemo } from './frozenDemo'
import { DEMO_FIXTURE, FIXTURE_ONLY, getFixtureRows, WS_FRAME_FLUSH_MS } from './storeConfig'
import type { FixtureRows } from './fixtureRows'
import type { ActivityItem, TeamMachineViewModel } from './types'

export const FIXTURE_LIVE = (() => {
  const flag = (envValue('VITE_TM_PERF_LIVE') || envValue('TM_PERF_LIVE') || '')
    .toString()
    .toLowerCase()
  // settled-screen measurements turn the demo's feed off explicitly
  if (flag === '0' || flag === 'false') return false
  if (DEMO_FIXTURE) return true
  if (!FIXTURE_ONLY) return false
  return flag === '1' || flag === 'true'
})()

// a model streams roughly 300 characters a second; the daemon sends a frame per
// delta and the store flushes them every WS_FRAME_FLUSH_MS
const STREAM_CHARS_PER_FLUSH = MAC_SHOWCASE ? 28 : 10
// sidebar rows change about once a second across a busy fleet
const ROW_CHURN_MS = 1000
const ROW_CHURN_SESSIONS = 6
// the frozen demo has no feed of its own: a send mounts optimistically as
// pending, settles onto the timeline after DEMO_SEND_CONFIRM_MS, and triggers
// one reply that streams after FROZEN_REPLY_DELAY_FLUSHES into that chat only
export const DEMO_SEND_CONFIRM_MS = 120
const FROZEN_REPLY_DELAY_FLUSHES = 12
const FROZEN_REPLY_MAX_CHARS = 1800
// a turn ends in a short tool burst before the next answer starts streaming
const TOOL_BURST = 3
const TOOL_RUN_FLUSHES = 8

type ToolCallFrame = Extract<ApiWsEvent, { type: 'activity.tool_call' }>
type AssistantFrame = Extract<ApiWsEvent, { type: 'activity.assistant_message' }>

const TOOLS: Array<[string, string]> = [
  ['exec_command', 'bun run check:types --scope gui'],
  ['read', 'gui/features/session/SessionFeed.tsx'],
  ['apply_patch', 'gui/features/tm/store.tsx'],
  ['exec_command', 'git status --short'],
  ['read', 'src/session/turns.rs'],
  ['exec_command', 'cargo test -p tm session::turns'],
]

const frozenReplies = new Set<string>()
let frozenReplyCount = 0

// a send in the frozen demo is answered by one of the snapshot's own replies
export function replyInFrozenDemo(sessionId: string) {
  frozenReplies.add(sessionId)
}

// the snapshot's richest markdown answers first (heading, list, table, code)
function frozenReplyTexts(model: TeamMachineViewModel) {
  const richness = (text: string) =>
    [/^#{1,6} /m, /^\s*(?:[-*]|\d+\.) /m, /^\|.+\|\s*$/m, /```/].filter((mark) => mark.test(text)).length
  const texts = assistantTexts(model).filter((text) => text.length <= FROZEN_REPLY_MAX_CHARS)
  return texts.sort((a, b) => richness(b) - richness(a))
}

let liveRows: FixtureRows | null = null
const rowListeners = new Set<() => void>()

function subscribeLiveRows(listener: () => void) {
  rowListeners.add(listener)
  return () => {
    rowListeners.delete(listener)
  }
}

function liveRowsSnapshot() {
  return liveRows
}

// the fixture rows as Zero would serve them right now: replaced when a row changes
export function useLiveFixtureRows(): FixtureRows | null {
  return useSyncExternalStore(subscribeLiveRows, liveRowsSnapshot, liveRowsSnapshot)
}

function churnRows(tick: number, selectedSessionId: string | undefined) {
  const rows = liveRows ?? getFixtureRows()
  if (!rows?.sessions.length) return
  const now = DEMO_FIXTURE?.now() ?? Date.now()
  // the demo keeps its idle chats still, so their ages read like a real fleet's.
  const live = rows.sessions.filter((row) => (DEMO_FIXTURE ? DEMO_STREAM_SESSIONS.includes(row.id) : row.live))
  const pool = live.length ? live : rows.sessions
  const changed = new Set<string>()
  if (selectedSessionId && !DEMO_FIXTURE) changed.add(selectedSessionId)
  for (let index = 0; changed.size < Math.min(ROW_CHURN_SESSIONS, pool.length); index++)
    changed.add(pool[(tick * ROW_CHURN_SESSIONS + index) % pool.length].id)
  const [tool, args] = TOOLS[tick % TOOLS.length]
  liveRows = {
    ...rows,
    sessions: rows.sessions.map((row) =>
      changed.has(row.id)
        ? {
            ...row,
            activity_status: tick % 2 ? 'working' : 'thinking',
            last_action: `${tool} ${args}`,
            last_action_ts_ms: now,
            last_agent_message_ts_ms: now,
            last_state_change_ms: now,
          }
        : row
    ),
  }
  for (const listener of rowListeners) listener()
}

function timelineEntryFor(item: ActivityItem, seq: number, baseMs: number): ApiTimelineEntry | null {
  const base = { seq, id: item.id, ts_ms: item.tsMs ?? baseMs + seq * 1000 }
  switch (item.kind) {
    case 'user':
      return { ...base, role: 'user', kind: 'message', text: item.body ?? '' }
    case 'assistant':
      return { ...base, role: 'assistant', kind: 'message', text: item.body ?? '' }
    case 'share': {
      const share = item.share
      if (!share) return null
      return {
        ...base,
        role: 'state',
        kind: 'share',
        text: JSON.stringify({
          share_id: share.id,
          kind: share.kind[0]!.toUpperCase() + share.kind.slice(1),
          title: share.title,
          path: share.path,
          url: share.url,
          mime_type: share.mimeType,
          image_dimensions: share.imageDimensions,
          machine_id: share.machineId,
          project_id: share.projectId,
          created_at_ms: share.createdAtMs,
          auto_open: Boolean(share.autoOpen),
        }),
      }
    }
    case 'tool':
      return {
        ...base,
        role: 'tool',
        kind: 'tool_call',
        tool: item.title,
        args_preview: item.body ?? '',
        status: item.status || 'done',
      }
    default:
      return null
  }
}

// the open chat's fixture history becomes its ordered timeline, as the Zero
// snapshot bridge sets it, so later frames append to it instead of replacing it
export function seedTimeline(previous: TeamMachineViewModel, sessionId: string): TeamMachineViewModel {
  if (previous.timelineBySession[sessionId]?.length) return previous
  const activity = previous.activityBySession[sessionId] ?? []
  const nowMs = frozenDemo?.nowMs ?? DEMO_FIXTURE?.now() ?? Date.now()
  const baseMs = nowMs - activity.length * 1000
  const entries: ApiTimelineEntry[] = []
  for (const item of activity) {
    if (isLiveOverlayActivity(item)) continue
    const entry = timelineEntryFor(item, entries.length + 1, baseMs)
    if (entry) entries.push(entry)
  }
  const overlays = liveOverlayActivityForTimeline(activity, entries)
  return {
    ...previous,
    timelineBySession: { ...previous.timelineBySession, [sessionId]: entries },
    timelineNextSeqBySession: { ...previous.timelineNextSeqBySession, [sessionId]: entries.length },
    activityBySession: {
      ...previous.activityBySession,
      [sessionId]: mergeActivity(
        timelineToActivity(entries, sessionId),
        overlays,
        DEMO_FIXTURE ? DEMO_ACTIVITY_LIMIT : undefined,
      ),
    },
  }
}

// settle a demo send onto the session's durable timeline once its optimistic
// sending row has mounted, keeping any other in-flight overlays intact
export function appendDemoUserMessage(
  previous: TeamMachineViewModel,
  sessionId: string,
  id: string,
  text: string,
  nowMs: number,
): TeamMachineViewModel {
  const seeded = seedTimeline(previous, sessionId)
  const existingTimeline = seeded.timelineBySession[sessionId] ?? []
  const seq =
    Math.max(
      seeded.timelineNextSeqBySession[sessionId] ?? 0,
      existingTimeline.at(-1)?.seq ?? 0,
    ) + 1
  const nextTimeline: ApiTimelineEntry[] = [
    ...existingTimeline,
    { seq, id, role: 'user', kind: 'message', text, ts_ms: nowMs },
  ]
  const overlays = liveOverlayActivityForTimeline(
    seeded.activityBySession[sessionId] ?? [],
    nextTimeline,
  )
  return {
    ...seeded,
    timelineBySession: { ...seeded.timelineBySession, [sessionId]: nextTimeline },
    timelineNextSeqBySession: { ...seeded.timelineNextSeqBySession, [sessionId]: seq },
    activityBySession: {
      ...seeded.activityBySession,
      [sessionId]: mergeActivity(
        timelineToActivity(nextTimeline, sessionId),
        overlays,
        DEMO_FIXTURE ? DEMO_ACTIVITY_LIMIT : undefined,
      ),
    },
  }
}

// every fixture chat's longer answers, so the streamed turns vary in length,
// markdown and code the way a real session's do
function assistantTexts(model: TeamMachineViewModel) {
  const texts = new Set<string>()
  for (const activity of Object.values(model.activityBySession))
    for (const item of activity)
      if (item.kind === 'assistant' && (item.body?.length ?? 0) > 80) texts.add(item.body!)
  return texts.size ? [...texts] : ['Working through the change and checking each step as it lands.']
}

type Stream = {
  texts: string[]
  seq: number
  turn: number
  streamed: number
  startFlush: number
  oneShot: boolean
  completed?: boolean
  running: Array<{ tool: string; args: string; doneAt: number }>
}

export function useFixtureLiveFeed({
  selectedSessionId,
  modelRef,
  setModel,
  emitFrames,
}: {
  selectedSessionId: string | undefined
  modelRef: { current: TeamMachineViewModel }
  setModel: (update: (previous: TeamMachineViewModel) => TeamMachineViewModel) => void
  emitFrames: (frames: ApiWsEvent[]) => void
}) {
  const selected = useRef(selectedSessionId)
  useEffect(() => {
    selected.current = selectedSessionId
  }, [selectedSessionId])

  useEffect(() => {
    if (!FIXTURE_ONLY || selectedSessionId !== PHONE_CHAT_STRESS_ID) return
    const publish = (text: string) => {
      const frame: AssistantFrame & { ts_ms: number } = {
        type: 'activity.assistant_message',
        session_id: PHONE_CHAT_STRESS_ID,
        source: 'fixture',
        confidence: 'exact',
        seq: PHONE_CHAT_STRESS_REPLY_SEQ,
        ts_ms: Date.UTC(2026, 5, 4, 22, 20),
        text,
        is_streaming: true,
      }
      emitFrames([frame])
    }
    phoneChatStressStream.publish = publish
    return () => {
      if (phoneChatStressStream.publish === publish) delete phoneChatStressStream.publish
    }
  }, [emitFrames, selectedSessionId])

  useEffect(() => {
    if (!FIXTURE_LIVE) return
    let tick = 0
    const timer = setInterval(() => churnRows(tick++, selected.current), ROW_CHURN_MS)
    return () => clearInterval(timer)
  }, [])

  useEffect(() => {
    if (!FIXTURE_LIVE && !frozenDemo && !DEMO_FIXTURE) return
    const streams = new Map<string, Stream>()
    let flush = 0
    const timer = setInterval(() => {
      flush++
      const frames: ApiWsEvent[] = []
      const ambient = FIXTURE_LIVE && DEMO_FIXTURE ? DEMO_STREAM_SESSIONS : []
      const active = new Set<string>(ambient)
      for (const sessionId of frozenReplies) active.add(sessionId)
      const primaryShowcaseId = MAC_SHOWCASE ? selected.current : undefined
      if (primaryShowcaseId && modelRef.current.activityBySession[primaryShowcaseId]) {
        active.add(primaryShowcaseId)
      } else if (FIXTURE_LIVE && !DEMO_FIXTURE && !frozenDemo && selected.current && modelRef.current.activityBySession[selected.current]) {
        active.add(selected.current)
      }
      for (const sessionId of active) {
        if (streams.has(sessionId)) continue
        const seeded = seedTimeline(modelRef.current, sessionId)
        setModel((previous) => seedTimeline(previous, sessionId))
        const isShowcase = sessionId === primaryShowcaseId
        const oneShot = Boolean(frozenDemo || !ambient.includes(sessionId) || isShowcase)
        const texts = DEMO_FIXTURE
          ? DEMO_STREAM_TEXTS
          : frozenDemo
            ? frozenReplyTexts(seeded)
            : assistantTexts(seeded)
        streams.set(sessionId, {
          texts,
          seq: Math.max(seeded.timelineNextSeqBySession[sessionId] ?? 0, seeded.timelineBySession[sessionId]?.at(-1)?.seq ?? 0) + 1,
          turn: isShowcase ? streams.size % texts.length : oneShot ? frozenReplyCount++ % texts.length : streams.size % texts.length,
          streamed: 0,
          startFlush: isShowcase ? flush + 10 : flush + FROZEN_REPLY_DELAY_FLUSHES,
          oneShot,
          running: [],
        })
      }
      for (const [sessionId, stream] of streams) {
        const nextSeq = () => {
          const currentTimeline = modelRef.current.timelineBySession[sessionId]
          const floor = Math.max(
            modelRef.current.timelineNextSeqBySession[sessionId] ?? 0,
            currentTimeline?.at(-1)?.seq ?? 0,
          )
          if (stream.seq <= floor) stream.seq = floor + 1
          return stream.seq++
        }
        const base = {
          session_id: sessionId,
          source: 'fixture',
          confidence: 'exact' as const,
          ts_ms: stream.oneShot
            ? Math.max((frozenDemo?.nowMs ?? DEMO_FIXTURE?.now() ?? 0) + 1, Date.now())
            : frozenDemo ? frozenDemo.nowMs + 1 : DEMO_FIXTURE?.now() ?? Date.now(),
        }
        const tool = (tool: string, args: string, status: string): ToolCallFrame => ({
          ...base, type: 'activity.tool_call', seq: nextSeq(), tool, args_preview: args, status,
        })
        for (const call of stream.running) {
          if (call.doneAt <= flush) frames.push(tool(call.tool, call.args, 'done'))
        }
        stream.running = stream.running.filter((call) => call.doneAt > flush)
        if (stream.completed) continue
        if (stream.oneShot && flush < stream.startFlush) continue
        if (stream.running.length) continue
        if (!active.has(sessionId) && !stream.streamed) {
          streams.delete(sessionId)
          continue
        }

        const text = stream.texts[stream.turn % stream.texts.length]
        stream.streamed = Math.min(text.length, stream.streamed + STREAM_CHARS_PER_FLUSH)
        const streaming = stream.streamed < text.length
        const seq = streaming ? 0 : nextSeq()
        const assistant: AssistantFrame = {
          ...base, type: 'activity.assistant_message',
          seq,
          text: text.slice(0, stream.streamed), is_streaming: streaming,
        }
        frames.push(assistant)
        if (streaming) continue
        if (sessionId === primaryShowcaseId) {
          stream.completed = true
          continue
        }
        if (stream.oneShot) {
          frozenReplies.delete(sessionId)
          streams.delete(sessionId)
          continue
        }
        frozenReplies.delete(sessionId)
        for (let index = 0; index < TOOL_BURST; index++) {
          const [name, args] = TOOLS[(stream.turn * TOOL_BURST + index) % TOOLS.length]
          frames.push(tool(name, args, 'running'))
          stream.running.push({ tool: name, args, doneAt: flush + TOOL_RUN_FLUSHES * (index + 1) })
        }
        stream.turn++
        stream.streamed = 0
      }
      if (frames.length) emitFrames(frames)
    }, WS_FRAME_FLUSH_MS)
    return () => clearInterval(timer)
  }, [emitFrames, modelRef, setModel])
}
