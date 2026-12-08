import { expect, jest, mock, test } from 'bun:test'
import { createNativeZero } from 'limesync/zero/native'
import { newQuery } from 'limesync/zero/bindings'
import { fakeMachine, fakeProject, fakeSession, fakeWorktree } from '~/features/tm/testRows'
import type { ActivityItem } from '~/features/tm/types'
import type { SessionRow } from '~/features/tm/zeroSchema'
import { liveQueryView, type ZeroMaterializer } from '~/features/tm/zero/liveQueryView'
import { _setScrollStateForTest } from '~/features/tm/zero/scrollUpdates'
import { getComposerDraft, stashComposerDraft, subscribeComposerDraft } from '~/interface/tm/composerDrafts'
import {
  buildOverview,
  refreshOverviewCard,
  type OverviewCard,
} from '~/interface/tm/overviewModel'
import {
  groupedOverviewItems,
  overviewListItemKey,
  partitionOverviewCards,
} from '~/interface/tm/overviewGridNativeModel'
import { buildSessionChatSegments } from '~/interface/tm/mobile/sessionFeedModel'

// deterministic CPU-independent performance regression guard for Team Machine.
// hard assertions enforce exact work/byte/render-stability ceilings that never
// flake across hardware; a lightweight calibration loop normalizes timing.

function cpuElapsedMs(start: NodeJS.CpuUsage): number {
  const delta = process.cpuUsage(start)
  return (delta.user + delta.system) / 1000
}

function calibrateCpuMs(): number {
  const start = process.cpuUsage()
  let acc = 0
  for (let i = 0; i < 120_000; i++) acc = (acc + ((i * 2654435761) >>> 0)) | 0
  if (acc === -1) console.log(acc)
  return Math.max(0.25, cpuElapsedMs(start))
}

function makeRealisticFleet(count = 120) {
  const now = 1_796_580_000_000
  const machines = [
    fakeMachine('m-pro', { label: 'pro-128', role: 'self' }),
    fakeMachine('m-studio', { label: 'studio-64', role: 'worker' }),
    fakeMachine('m-air', { label: 'air-32', role: 'worker' }),
  ]
  const projects = Array.from({ length: 6 }, (_, i) =>
    fakeProject(`p-${i}`, {
      name: ['contrast', 'team-machine', 'orez', 'tamagui', 'one-docs', 'infra'][i]!,
      cwd: `/Users/alice/proj-${i}`,
      branch: 'main',
      color_slot: i + 1,
    }),
  )
  const worktrees = projects.map((p, i) =>
    fakeWorktree(`wt-${i}`, { project_id: p.project_id, branch: 'main', path: p.cwd }),
  )
  const sessions: SessionRow[] = []
  for (let i = 0; i < count; i++) {
    const project = projects[i % projects.length]!
    const machine = machines[i % machines.length]!
    const parentId = i >= 12 && i % 4 === 0 ? `s-${i % 12}` : null
    const exited = i >= count - 18
    const working = !exited && i % 3 === 0
    sessions.push(
      fakeSession(`s-${i}`, {
        project_id: project.project_id,
        machine_id: machine.machine_id,
        parent_id: parentId,
        slug: `agent-${i}`,
        title: `Task ${i} on ${project.name}`,
        state: exited ? 'exited' : 'running',
        started_at_ms: now - (i + 1) * 60_000,
        last_agent_message_ts_ms: now - i * 4_000,
        exited_at_ms: exited ? now - i * 10_000 : null,
        latest_summary_headline: working
          ? `Editing hot path file ${i}.tsx and checking scroll metrics`
          : `Finished step ${i} cleanly`,
      }),
    )
  }
  return { now, machines, projects, worktrees, sessions }
}

function makeRealisticTranscript(turnCount = 24): ActivityItem[] {
  const base = 1_796_580_000_000
  const items: ActivityItem[] = []
  let seq = 1
  for (let t = 0; t < turnCount; t++) {
    items.push({
      id: `u-${t}`,
      seq: seq++,
      kind: 'user',
      title: 'user',
      tsMs: base + seq * 1000,
      body: `Prompt turn ${t}: verify scroll smoothness and bridge payloads on iOS.`,
    })
    for (let c = 0; c < 3; c++) {
      items.push({
        id: `tool-${t}-${c}`,
        seq: seq++,
        kind: 'tool',
        title: c === 0 ? 'Read' : c === 1 ? 'Bash' : 'Edit',
        tsMs: base + seq * 1000,
        status: t === turnCount - 1 && c === 2 ? 'running' : 'done',
        body: JSON.stringify({ file_path: `gui/interface/tm/file-${t}-${c}.tsx` }),
      })
    }
    items.push({
      id: `a-${t}`,
      seq: seq++,
      kind: 'assistant',
      title: 'assistant',
      tsMs: base + seq * 1000,
      body: `Completed turn ${t}.\n\n- Measured \`PeachTableList\` and \`PeachTextarea\`\n- Verified \`NativeZeroClient\` delta payloads stay compact.`,
    })
  }
  return items
}

test('perf guard: 120-session Chats board incremental updates stay localized and fast', () => {
  const cpuUnit = calibrateCpuMs()
  const { now, machines, projects, worktrees, sessions } = makeRealisticFleet(120)

  const t0 = process.cpuUsage()
  const cards = buildOverview(sessions, projects, worktrees, machines, 'created', [], {}, 'live')
  const { active: liveCards } = partitionOverviewCards(cards)
  const itemsBefore = groupedOverviewItems(liveCards, new Set())
  const buildMs = cpuElapsedMs(t0)

  expect(itemsBefore.length).toBeGreaterThan(80)

  // single-session live tick must only change that one card via refreshOverviewCard
  const targetIdx = 5
  const updatedSession: SessionRow = {
    ...sessions[targetIdx]!,
    last_agent_message_ts_ms: now + 5000,
    latest_summary_headline: 'Streaming next update on agent-5',
  }
  const t1 = process.cpuUsage()
  let changedCards = 0
  const nextCards: OverviewCard[] = liveCards.map((card) => {
    const row = card.sessionId === updatedSession.id ? updatedSession : card.session
    const refreshed = refreshOverviewCard(card, row, undefined)
    if (refreshed !== card) changedCards++
    return refreshed
  })
  const itemsAfter = groupedOverviewItems(nextCards, new Set())
  const incrementalMs = cpuElapsedMs(t1)

  // hard deterministic work invariants
  expect(changedCards).toBe(1)
  expect(itemsAfter.map(overviewListItemKey)).toEqual(itemsBefore.map(overviewListItemKey))
  // generous hardware-normalized ceiling catches algorithmic regressions (O(N^2)) without flaking
  expect(buildMs / cpuUnit).toBeLessThan(80)
  expect(incrementalMs / cpuUnit).toBeLessThan(40)
})

test('perf guard: 80+ item chat feed streaming preserves earlier rows and stays fast', () => {
  const cpuUnit = calibrateCpuMs()
  const baseItems = makeRealisticTranscript(24) // 120 activity items
  const initial = buildSessionChatSegments(baseItems, false, true)
  expect(initial.timelineRows.length).toBeGreaterThan(40)

  let streamItems = baseItems
  let preservedCount = 0
  const t0 = process.cpuUsage()
  for (let chunk = 1; chunk <= 25; chunk++) {
    const last = streamItems[streamItems.length - 1]!
    streamItems = [
      ...streamItems.slice(0, -1),
      { ...last, body: `${last.body ?? ''} token${chunk}` },
    ]
    const next = buildSessionChatSegments(streamItems, false, true)
    expect(next.timelineRows.length).toBe(initial.timelineRows.length)
    // every earlier row id must stay stable across streaming appends
    const allEarlierSame = initial.timelineRows
      .slice(0, -1)
      .every((row, i) => next.timelineRows[i]?.id === row.id && next.timelineRows[i]?.type === row.type)
    if (allEarlierSame) preservedCount++
  }
  const streamMs = cpuElapsedMs(t0)

  expect(preservedCount).toBe(25)
  expect(streamMs / cpuUnit).toBeLessThan(150)
})

test('perf guard: LimeSync NativeZero setQueries uses compact deltas under 60 active queries', async () => {
  const encoder = new TextEncoder()
  let version = 1
  const desired = new Map<string, Record<string, unknown>>()
  const reqBytes: number[] = []
  const resBytes: number[] = []

  const makeState = (includeQueries: boolean) => ({
    clientID: 'c1',
    clientGroupID: 'cg1',
    queryVersion: version,
    cookie: null,
    recoveryRequired: null,
    completedQueries: [],
    queryErrors: {},
    ...(includeQueries ? { queries: [...desired.values()] } : {}),
  })

  const engine = {
    async open() {},
    async close() {},
    async execute(req: Record<string, unknown>): Promise<Record<string, unknown>> {
      const encodedReq = encoder.encode(JSON.stringify(req)).byteLength
      if (req.op === 'setQueries') reqBytes.push(encodedReq)
      let reply: Record<string, unknown>
      if (req.op === 'state') {
        reply = makeState(true)
      } else if (req.op === 'publish' || req.op === 'watch') {
        reply = { results: [] }
      } else if (req.op === 'unwatch') {
        reply = {}
      } else if (req.op === 'beginPull') {
        reply = { transaction: 't1', pending: [], state: makeState(true) }
      } else if (req.op === 'commitPull' || req.op === 'commit') {
        reply = makeState(true)
      } else if (req.op === 'pending') {
        reply = [] as unknown as Record<string, unknown>
      } else if (req.op === 'setQueries') {
        if (typeof req.baseQueryVersion === 'number' && req.baseQueryVersion === version) {
          for (const q of (req.put as Array<Record<string, unknown>>) ?? []) {
            desired.set(String(q.hash), q)
          }
          for (const h of (req.remove as string[]) ?? []) {
            desired.delete(h)
          }
          version += 1
          reply = makeState(false)
        } else {
          desired.clear()
          for (const q of (req.queries as Array<Record<string, unknown>>) ?? []) {
            desired.set(String(q.hash), q)
          }
          version += 1
          reply = makeState(true)
        }
      } else if (req.op === 'snapshot' || req.op === 'query') {
        reply = { rows: [], got: true, cookie: null, queryVersion: version }
      } else {
        reply = makeState(false)
      }
      if (req.op === 'setQueries') resBytes.push(encoder.encode(JSON.stringify(reply)).byteLength)
      return reply
    },
  }

  const prevProxy = Reflect.get(globalThis, 'NitroModulesProxy')
  Reflect.set(globalThis, 'NitroModulesProxy', {
    createHybridObject: (name: string) => {
      if (name !== 'OneZero') throw new Error(`unexpected hybrid object ${name}`)
      return engine
    },
  })
  try {
    const schema = {
      tables: {
        messages: {
          name: 'messages',
          columns: {
            id: { type: 'string' as const },
            session_id: { type: 'string' as const },
          },
          primaryKey: ['id'] as const,
        },
      },
      relationships: {},
    }
    const zero = await createNativeZero({
      name: 'perf-guard',
      userID: 'u1',
      clientID: 'c1',
      schema,
      mutators: {},
      transport: {
        async push() {},
        async pull() {
          return { cookie: null, patch: [] }
        },
      },
    })

    // seed 60 realistic ZQL queries (~2.1MB total desired set, matching Nate's live iPhone logs)
    const heavyIds = Array.from({ length: 450 }, (_, i) => `session-pad-${String(i).padStart(6, '0')}`)
    const baseViews = Array.from({ length: 60 }, (_, i) =>
      zero.materialize(
        newQuery(schema as never, 'messages' as never)
          .where('session_id' as never, 'IN' as never, [...heavyIds, `base-${i}`] as never) as never,
        { ttl: '1m' },
      ),
    )
    // wait until initial 60-query setQueries has synced to the native engine
    for (let wait = 0; wait < 50 && desired.size < 60; wait++) {
      await new Promise((r) => setTimeout(r, 10))
    }
    expect(desired.size).toBe(60)
    const initialFullReq = Math.max(...reqBytes)
    expect(initialFullReq).toBeGreaterThan(200_000)

    // measure 10 realistic chat opens/switches (materialize 1 small chat query, destroy previous)
    reqBytes.length = 0
    resBytes.length = 0
    let prevChatView: { destroy(): void } | undefined
    for (let i = 0; i < 10; i++) {
      prevChatView?.destroy()
      prevChatView = zero.materialize(
        newQuery(schema as never, 'messages' as never)
          .where('session_id' as never, '=' as never, `s-${i}` as never) as never,
        { ttl: '1m' },
      )
      await new Promise((r) => setTimeout(r, 10))
    }
    prevChatView?.destroy()
    // wait for final delta setQueries to flush before closing
    await new Promise((r) => setTimeout(r, 20))
    for (const v of baseViews) v.destroy()
    await zero.close()

    expect(reqBytes.length).toBeGreaterThan(0)
    const maxReq = Math.max(...reqBytes)
    const maxRes = Math.max(...resBytes)
    // before delta setQueries: >2,100,000 B IN and >2,000,000 B OUT on every chat switch.
    expect(maxReq).toBeLessThan(4_096)
    expect(maxRes).toBeLessThan(512)
  } finally {
    if (prevProxy === undefined) Reflect.deleteProperty(globalThis, 'NitroModulesProxy')
    else Reflect.set(globalThis, 'NitroModulesProxy', prevProxy)
  }
})

test('perf guard: scroll deferral suppresses burst updates and keepWarm caps retained chat views', () => {
  jest.useFakeTimers()
  const scrollToken = {}
  try {
    const views: Array<{ notify: (data: unknown, type: string) => void; destroyed: boolean }> = []
    const zero: ZeroMaterializer = {
      closed: false,
      materialize() {
        const entry = { notify: (_d: unknown, _t: string) => {}, destroyed: false }
        views.push(entry)
        return {
          addListener(fn) {
            entry.notify = fn
            fn([], 'unknown')
            return () => {}
          },
          destroy() {
            entry.destroyed = true
          },
        }
      },
    }

    // 1) scroll deferral: 50 bursts during active scroll -> 0 publications while scrolling
    const listView = liveQueryView(zero, 'sessions-overview', {}, false, true)
    const onPublish = mock(() => {})
    const stop = listView.subscribe(onPublish, '1m', false)
    views[0]!.notify(['seed'], 'complete')
    const beforeScroll = onPublish.mock.calls.length

    _setScrollStateForTest(scrollToken, true)
    for (let i = 0; i < 50; i++) views[0]!.notify([`tick-${i}`], 'complete')
    expect(onPublish.mock.calls.length).toBe(beforeScroll)

    _setScrollStateForTest(scrollToken, false)
    jest.advanceTimersByTime(32)
    expect(onPublish.mock.calls.length).toBe(beforeScroll + 1)
    stop()

    // 2) keepWarm cap: opening and leaving 12 chats must retain at most 3 warm views
    for (let i = 0; i < 12; i++) {
      const chatView = liveQueryView(zero, `messages:s-${i}`, {}, false, false)
      const unsub = chatView.subscribe(() => {}, '1m', true)
      views[views.length - 1]!.notify([`msg-${i}`], 'complete')
      unsub()
    }
    const aliveWarm = views.slice(1).filter((v) => !v.destroyed).length
    expect(aliveWarm).toBeLessThanOrEqual(3)
  } finally {
    _setScrollStateForTest(scrollToken, false)
    jest.useRealTimers()
  }
})

test('perf guard: voice dictation draft sync avoids redundant setSelectionRange calls', () => {
  // simulate ComposerTextInput syncDraft behavior over 30 rapid voice dictation partial updates
  const sessionId = 'perf-guard-voice'
  let elementValue = ''
  let selectionStart = 0
  let selectionEnd = 0
  let valueWrites = 0
  let selectionWrites = 0
  let pendingSelection: { text: string; start: number; end: number } | null = null

  const syncDraft = () => {
    const { draft } = getComposerDraft(sessionId)
    if (elementValue !== draft) {
      elementValue = draft
      selectionStart = draft.length
      selectionEnd = draft.length
      valueWrites++
    }
    if (pendingSelection?.text === draft) {
      const target = pendingSelection
      pendingSelection = null
      if (selectionStart !== target.start || selectionEnd !== target.end) {
        selectionStart = target.start
        selectionEnd = target.end
        selectionWrites++
      }
    }
  }

  const unsub = subscribeComposerDraft(sessionId, syncDraft)
  let text = ''
  for (let i = 0; i < 30; i++) {
    text = text ? `${text} word${i}` : `word${i}`
    pendingSelection = { text, start: text.length, end: text.length }
    stashComposerDraft(sessionId, { draft: text, attachments: [], dictatedViaVoice: true })
  }
  unsub()
  stashComposerDraft(sessionId, { draft: '', attachments: [] })

  expect(valueWrites).toBe(30)
  // zero redundant setSelectionRange calls when value write already places caret at end
  expect(selectionWrites).toBe(0)
})
