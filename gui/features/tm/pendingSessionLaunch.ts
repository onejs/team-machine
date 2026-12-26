import { useSyncExternalStore } from 'react'
import type { SessionRow } from './zeroSchema'
import { randomID } from './encryption/random'
import { getComposerDraft, stashComposerDraft } from '~/interface/tm/composerDrafts'
import { promoteMobileVoiceSession } from '~/interface/tm/mobileVoiceActivity'
import { recordDiagnosticEvent } from './diagnostics'
import { isDefinitiveWorktreeLaunchFailure, isUnconfirmedWorktreeLaunch } from './api'
import { localMutate, localQuery, runLocalTransaction, teamMachineLocalStore } from './localData'
import type { PendingWorktreePlan } from './useTeamMachineActions'

export type PendingSessionLaunch = {
  placeholderId: string
  sessionId?: string
  session: SessionRow
  error?: string
  checkout?: PendingCheckout
  requestId?: string
  projected?: boolean
}

export type PendingCheckout = {
  machine?: string
  branch?: string
  base?: string
  prompt: string
  stage: 'creating' | 'setup' | 'starting'
  plan?: PendingWorktreePlan
}

export type LaunchProgress = (step: {
  stage: PendingCheckout['stage']
  cwd?: string
  treeId?: string
  createRequestId?: string
}) => Promise<void>

export type RunPendingLaunch = (requestId: string, progress?: LaunchProgress) => Promise<string>

type LaunchEntry = {
  launch: RunPendingLaunch
  result: Promise<string>
  running: boolean
  requestId: string
}
const launches = new Map<string, LaunchEntry>()
const pendingMutate = localMutate.pending_session_launch
const pendingView = teamMachineLocalStore.materialize(localQuery.pending_session_launch)

// a quick handoff replaces a chat in place: the replaced chat shows a timeline
// row until the daemon returns the successor, and every reader of an id
// resolves to the successor from then on.
export type PendingHandoff = {
  sourceId: string
  successorId?: string
  error?: string
  // display names for the timeline row ("Fable → Grok"); absent keeps the
  // generic handing-off line.
  fromLabel?: string
  toLabel?: string
  fromHarness?: string
  toHarness?: string
}
const handoffs = new Map<string, PendingHandoff>()
let handoffSnapshot: readonly PendingHandoff[] = []
const listeners = new Set<() => void>()
let lastRows: typeof pendingView.data | undefined
let snapshot: readonly PendingSessionLaunch[] = []
function readPending() {
  if (lastRows !== pendingView.data) {
    lastRows = pendingView.data
    snapshot = lastRows.map((row) => row.state)
  }
  return snapshot
}
function publishHandoffs() {
  handoffSnapshot = [...handoffs.values()]
  listeners.forEach((listener) => listener())
}
function subscribe(listener: () => void) {
  listeners.add(listener)
  return () => { listeners.delete(listener) }
}
function subscribePending(listener: () => void) {
  return pendingView.addListener(listener)
}
function subscribeResolution(listener: () => void) {
  const stopPending = subscribePending(listener)
  const stopHandoffs = subscribe(listener)
  return () => { stopPending(); stopHandoffs() }
}
export function usePendingSessionLaunches() {
  return useSyncExternalStore(subscribePending, readPending, readPending)
}
export function usePendingSessionLaunch(id?: string) {
  const rows = usePendingSessionLaunches()
  return id ? rows.find((row) => row.placeholderId === id || row.sessionId === id) : undefined
}
export function pendingSessionLaunch(id: string) {
  return readPending().find((row) => row.placeholderId === id)
}
export function resolvedPendingSessionId(id: string) {
  let current = pendingSessionLaunch(id)?.sessionId ?? id
  let successor = handoffs.get(current)?.successorId
  if (!successor) return current
  const visited = new Set<string>([current])
  while (successor && !visited.has(successor)) {
    current = successor
    visited.add(current)
    successor = handoffs.get(current)?.successorId
  }
  return current
}

export function useResolvedPendingSessionId(id: string): string
export function useResolvedPendingSessionId(id: string | undefined): string | undefined
export function useResolvedPendingSessionId(id: string | undefined) {
  const read = () => id === undefined ? undefined : resolvedPendingSessionId(id)
  return useSyncExternalStore(subscribeResolution, read, read)
}
export function waitForPendingSession(id: string) {
  return launches.get(id)?.result ?? Promise.resolve(resolvedPendingSessionId(id))
}

export function acknowledgePendingSessions(rows: readonly SessionRow[]) {
  const ids = new Set(rows.map((row) => row.id))
  const ready = readPending().filter((row) => !row.projected && row.sessionId && ids.has(row.sessionId))
  if (!ready.length) return
  void runLocalTransaction(async (tx) => {
    for (const state of ready) {
      await tx.mutate.pending_session_launch.update({ id: state.placeholderId, state: { ...state, projected: true } })
    }
  })
}

export async function startPendingSessionLaunch(session: SessionRow, launch: RunPendingLaunch, checkout?: PendingCheckout) {
  const placeholderId = `pending-session-${randomID()}`
  const entry: LaunchEntry = {
    launch,
    result: Promise.resolve(''),
    running: false,
    requestId: randomID(),
  }
  await pendingMutate.insert({
    id: placeholderId,
    state: { placeholderId, session: { ...session, id: placeholderId }, checkout, requestId: checkout ? entry.requestId : undefined },
  })
  launches.set(placeholderId, entry)
  retryPendingSessionLaunch(placeholderId)
  return placeholderId
}

export async function closeFailedPendingSessionLaunch(id: string) {
  const state = pendingSessionLaunch(id)
  const entry = launches.get(id)
  if (!state?.error || state.sessionId || entry?.running) return false
  if (entry) entry.running = true
  try {
    await pendingMutate.delete({ id })
    launches.delete(id)
    return true
  } finally {
    if (entry) entry.running = false
  }
}

// a launch the daemon has not settled keeps its request id and is replayed
// until it answers, so the queued composer send waits on the one session
// instead of a rejected first attempt. a refusal or the window ending surfaces.
const UNCONFIRMED_LAUNCH_WINDOW_MS = 10 * 60_000
const UNCONFIRMED_LAUNCH_RETRY_MS = 3_000
async function launchUntilSettled(entry: LaunchEntry, started: number, progress?: LaunchProgress): Promise<string> {
  for (;;) {
    try {
      return await entry.launch(entry.requestId, progress)
    } catch (error) {
      if (!isUnconfirmedWorktreeLaunch(error) || Date.now() - started > UNCONFIRMED_LAUNCH_WINDOW_MS) throw error
      await new Promise((resolve) => setTimeout(resolve, UNCONFIRMED_LAUNCH_RETRY_MS))
    }
  }
}

export function retryPendingSessionLaunch(id: string, restore?: RunPendingLaunch) {
  const state = pendingSessionLaunch(id)
  if (!state || state.sessionId) return
  let entry = launches.get(id)
  if (!entry && restore && state.requestId) {
    entry = { launch: restore, result: Promise.resolve(''), running: false, requestId: state.requestId }
    launches.set(id, entry)
  }
  if (!entry || entry.running) return
  entry.running = true
  const active = entry
  const started = Date.now()
  let current: PendingSessionLaunch = { ...state, error: undefined }
  const checkout = current.checkout
  const progress: LaunchProgress | undefined = checkout && (async ({ stage, cwd, treeId, createRequestId }) => {
    current = {
      ...current,
      session: {
        ...current.session,
        cwd: cwd ?? current.session.cwd,
        worktree_id: treeId ?? current.session.worktree_id,
      },
      checkout: {
        ...checkout,
        stage,
        plan: checkout.plan && { ...checkout.plan, createRequestId: createRequestId ?? checkout.plan.createRequestId },
      },
    }
    await pendingMutate.update({ id, state: current })
  })
  // let React dismiss the sheet and paint the known launch settings before
  // starting the RPC. the daemon still owns the eventual session identity.
  active.result = Promise.resolve(state.error ? pendingMutate.update({ id, state: current }) : undefined)
    .then(() => new Promise<void>((resolve) => requestAnimationFrame(() => resolve())))
    .then(() => launchUntilSettled(active, started, progress))
    .then(async (sessionId) => {
      const draft = getComposerDraft(id)
      const existing = getComposerDraft(sessionId)
      stashComposerDraft(sessionId, {
        ...draft,
        attachments: existing.attachments.length ? [...existing.attachments, ...draft.attachments] : draft.attachments,
      })
      promoteMobileVoiceSession(id, sessionId)
      stashComposerDraft(id, { draft: '', attachments: [] })
      await pendingMutate.update({ id, state: { placeholderId: id, sessionId, session: { ...current.session, id: sessionId } } })
      launches.delete(id)
      recordDiagnosticEvent('session.launch_ready', { elapsedMs: Date.now() - started })
      return sessionId
    })
  void active.result.catch(async (error: unknown) => {
    if (isDefinitiveWorktreeLaunchFailure(error)) active.requestId = randomID()
    const message = error instanceof Error ? error.message : String(error)
    await pendingMutate.update({ id, state: { ...current, error: message, requestId: current.checkout ? active.requestId : undefined } })
    active.running = false
  })
}

export function sessionsWithPendingLaunches<T extends { rows: readonly SessionRow[]; liveRows: readonly SessionRow[] }>(
  sessions: T,
  pending: readonly PendingSessionLaunch[],
): T {
  if (!pending.length) return sessions
  const known = new Set(sessions.rows.map((row) => row.id))
  const rows = pending.filter((entry) => !entry.projected && !known.has(entry.session.id)).map((entry) => entry.session)
  return rows.length ? { ...sessions, rows: [...sessions.rows, ...rows], liveRows: [...sessions.liveRows, ...rows] } : sessions
}

export function usePendingHandoff(id?: string) {
  const rows = useSyncExternalStore(subscribe, () => handoffSnapshot, () => handoffSnapshot)
  return id ? rows.find((row) => row.sourceId === id) : undefined
}

export function usePendingHandoffPredecessor(successorId?: string) {
  const rows = useSyncExternalStore(subscribe, () => handoffSnapshot, () => handoffSnapshot)
  return successorId ? rows.find((row) => row.successorId === successorId)?.sourceId : undefined
}

export function startQuickHandoff(
  sourceId: string,
  run: (requestId: string) => Promise<string>,
  labels?: Pick<PendingHandoff, 'fromLabel' | 'toLabel' | 'fromHarness' | 'toHarness'>
) {
  const current = handoffs.get(sourceId)
  if (current && !current.error) return
  handoffs.set(sourceId, { sourceId, ...labels })
  publishHandoffs()
  run(randomID()).then(
    (successorId) => {
      const draft = getComposerDraft(sourceId)
      if (draft.draft.trim() || draft.attachments.length > 0) {
        const existing = getComposerDraft(successorId)
        stashComposerDraft(successorId, {
          ...draft,
          draft: [existing.draft, draft.draft].filter((text) => text.trim()).join('\n\n'),
          attachments: [...existing.attachments, ...draft.attachments],
        })
        stashComposerDraft(sourceId, { draft: '', attachments: [] })
      }
      promoteMobileVoiceSession(sourceId, successorId)
      handoffs.set(sourceId, { sourceId, successorId, ...labels })
      publishHandoffs()
    },
    (error: unknown) => {
      handoffs.set(sourceId, {
        sourceId,
        ...labels,
        error: error instanceof Error ? error.message : String(error),
      })
      publishHandoffs()
    },
  )
}

export function dismissHandoffError(sourceId: string) {
  if (!handoffs.get(sourceId)?.error) return
  handoffs.delete(sourceId)
  publishHandoffs()
}

export function signInRequired(message?: string) {
  return !!message && /signed[ _-]out|not (?:logged|signed) in|sign in (?:again|to)|login required|authentication (?:failed|required|expired)|refresh_token_invalidated/i.test(message)
}
