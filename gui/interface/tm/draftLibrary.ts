import { useCallback, useMemo, useSyncExternalStore } from 'react'
import { loadPersistedDraftLibrary, MAX_RECENT_MESSAGES, persistDraftLibraryDelta } from './draftLibraryStore'
import { flushOnExit } from './persistLifecycle'

// local library of manual drafts and automatically saved compose buffers.
// composerSessionId keeps one recovery entry per owner; manual drafts can be
// recalled into any composer. native storage persists both across app launches.

export type LibraryDraft = {
  id: string
  // autosaved buffers are keyed by their owner, separately from manual drafts.
  composerSessionId?: string
  // the "Draft N" number shown on the composer and in the list. Monotonic — a
  // deleted draft's number is never reused, so the label always increments.
  seq: number
  // derived from the first four words of the body; '' when the body is empty.
  slug: string
  body: string
  updatedAt: number
}

export type PersistedDraftLibrary = {
  drafts: LibraryDraft[]
  seqCounter: number
  recentMessages?: RecentMessage[]
}

export type RecentMessage = {
  id: string
  body: string
  sentAt: number
  // the chat it was sent to or cleared from
  sessionSlug?: string
}

// slug from the first four words of the body; '' when empty so callers fall back
// to "Draft N". Pure so the slug contract is unit-testable.
export function draftSlug(body: string): string {
  return body.trim().split(/\s+/, 4).join(' ')
}

// the human label for a draft in a list: its slug, or "Draft N" before any text.
export function draftListTitle(draft: LibraryDraft): string {
  return draft.slug || `Draft ${draft.seq}`
}

let drafts: LibraryDraft[] = []
let recentMessages: RecentMessage[] = []
let seqCounter = 0
const listeners = new Set<() => void>()
const pendingBodyChanges = new Map<string, Pick<LibraryDraft, 'body' | 'slug' | 'updatedAt'>>()

function sortedByRecency(next: LibraryDraft[]): LibraryDraft[] {
  return [...next].sort((a, b) => b.updatedAt - a.updatedAt)
}

// replace the drafts array (new reference → useSyncExternalStore re-reads), notify,
// and schedule a durable write. drafts is always kept newest-first.
function commit(next: LibraryDraft[], nextRecentMessages = recentMessages) {
  drafts = sortedByRecency(next)
  recentMessages = nextRecentMessages
  listeners.forEach((listener) => listener())
  schedulePersist()
}

const PERSIST_DEBOUNCE_MS = 400
let persistTimer: ReturnType<typeof setTimeout> | null = null
// flipped true only after a SUCCESSFUL disk read + reconcile. see the gate below.
let hydrated = false

// Exact local mutations awaiting durable commit so we never replay a stale
// full-library snapshot over another browser tab's edits or deletions, and an
// idle tab never writes on pagehide.
const dirtyDraftIds = new Set<string>()
const createdDraftIds = new Set<string>()
const deletedDraftIds = new Set<string>()
const dirtyRecentIds = new Set<string>()
const deletedRecentIds = new Set<string>()

function hasPendingDeltas(): boolean {
  return (
    dirtyDraftIds.size > 0 ||
    deletedDraftIds.size > 0 ||
    dirtyRecentIds.size > 0 ||
    deletedRecentIds.size > 0
  )
}

function schedulePersist() {
  // NEVER write before hydration succeeds. Once hydrateDraftLibrary succeeds it
  // reconciles disk + live and opens this gate so only actual local deltas persist.
  if (!hydrated || !hasPendingDeltas()) return
  if (persistTimer) clearTimeout(persistTimer)
  persistTimer = setTimeout(flushDraftLibrary, PERSIST_DEBOUNCE_MS)
}

export function flushDraftLibrary() {
  if (persistTimer) clearTimeout(persistTimer)
  persistTimer = null
  if (!hydrated || !hasPendingDeltas()) return

  const batchDirtyDrafts = [...dirtyDraftIds]
  const batchCreatedDrafts = [...createdDraftIds]
  const batchDeletedDrafts = [...deletedDraftIds]
  const batchDirtyRecent = [...dirtyRecentIds]
  const batchDeletedRecent = [...deletedRecentIds]
  dirtyDraftIds.clear()
  createdDraftIds.clear()
  deletedDraftIds.clear()
  dirtyRecentIds.clear()
  deletedRecentIds.clear()

  const upserts = drafts.filter((d) => batchDirtyDrafts.includes(d.id))
  const recentUpserts = recentMessages.filter((m) => batchDirtyRecent.includes(m.id))

  return persistDraftLibraryDelta({
    upserts,
    newDraftIds: batchCreatedDrafts,
    deletedDraftIds: batchDeletedDrafts,
    seqCounter,
    recentUpserts,
    deletedRecentIds: batchDeletedRecent,
  }).then((result) => {
    if (!result) {
      // Transient failure: restore any deltas not superseded by newer edits.
      for (const id of batchDirtyDrafts) {
        if (!deletedDraftIds.has(id) && drafts.some((d) => d.id === id)) dirtyDraftIds.add(id)
      }
      for (const id of batchCreatedDrafts) {
        if (!deletedDraftIds.has(id) && drafts.some((d) => d.id === id)) createdDraftIds.add(id)
      }
      for (const id of batchDeletedDrafts) {
        if (!drafts.some((d) => d.id === id)) deletedDraftIds.add(id)
      }
      for (const id of batchDirtyRecent) {
        if (recentMessages.some((m) => m.id === id)) dirtyRecentIds.add(id)
      }
      for (const id of batchDeletedRecent) {
        if (!recentMessages.some((m) => m.id === id)) deletedRecentIds.add(id)
      }
      return
    }
    if (result.seqCounter > seqCounter) {
      seqCounter = result.seqCounter
    }
    const reassigned = result.reassignedSeqs
    if (Object.keys(reassigned).length > 0) {
      let changed = false
      const updated = drafts.map((d) => {
        const nextSeq = reassigned[d.id]
        if (nextSeq !== undefined && d.seq !== nextSeq) {
          changed = true
          return { ...d, seq: nextSeq }
        }
        return d
      })
      if (changed) {
        drafts = updated
        listeners.forEach((listener) => listener())
      }
    }
  })
}

flushOnExit(flushDraftLibrary)

// reconcile the durable library with any drafts created in memory BEFORE the async
// hydration read finished. Two hazards this closes (both flagged in review):
//   1. data loss — a draft created pre-hydration must never drop a persisted draft
//      by an id collision, so ids are session-unique (see createLibraryDraft) and we
//      simply concatenate rather than letting "live wins by id".
//   2. label contract — a pre-hydration draft got seq 1 while disk already held higher
//      numbers; here every pre-hydration live draft is renumbered to continue AFTER the
//      persisted counter, keeping "Draft N" monotonic and never reused. Ids stay stable
//      through the renumber so a composer already bound to one keeps its binding.
// Pure so the reconcile contract is unit-tested (the sqlite round-trip itself is not).
export function reconcileHydration(
  persisted: PersistedDraftLibrary,
  liveDrafts: LibraryDraft[]
): { drafts: LibraryDraft[]; seqCounter: number } {
  const persistedDrafts = [...(persisted.drafts ?? [])]
  const persistedIds = new Set(persistedDrafts.map((d) => d.id))
  let counter = Math.max(persisted.seqCounter ?? 0, 0, ...persistedDrafts.map((d) => d.seq))
  const renumbered: LibraryDraft[] = []
  for (const d of liveDrafts) {
    const ownerIndex = d.composerSessionId
      ? persistedDrafts.findIndex((item) => item.composerSessionId === d.composerSessionId)
      : -1
    if (ownerIndex >= 0) {
      const saved = persistedDrafts[ownerIndex]!
      persistedDrafts[ownerIndex] = { ...d, id: saved.id, seq: saved.seq }
      continue
    }
    // session-unique ids make this practically never true; guard anyway so a freak
    // collision drops the duplicate rather than the persisted original.
    if (persistedIds.has(d.id)) continue
    counter += 1
    renumbered.push({ ...d, seq: counter })
  }
  return { drafts: [...persistedDrafts, ...renumbered], seqCounter: counter }
}

function recentMessageText(body: string) {
  // recent entries have no attachment identity. only session drafts retain markers.
  return body.replace(/( ?)\[(?:file|image) [1-9]\d*\]/g, (marker, space: string, offset: number) => {
    const next = body[offset + marker.length]
    return next && !/\s/.test(next) ? space : ''
  })
}

export function reconcileRecentMessages(
  persisted: RecentMessage[],
  live: RecentMessage[]
): RecentMessage[] {
  const byId = new Map<string, RecentMessage>()
  for (const message of persisted) {
    const body = recentMessageText(message.body)
    if (body.trim()) byId.set(message.id, { ...message, body })
  }
  for (const message of live) byId.set(message.id, message)
  return [...byId.values()].sort((a, b) => b.sentAt - a.sentAt).slice(0, MAX_RECENT_MESSAGES)
}

// hydrate the durable library into memory once on launch (and retry on subscribe
// after a transient early-startup read failure). fire-and-forget; web/desktop no-ops.
let hydrating = false

export async function hydrateDraftLibrary() {
  if (hydrated || hydrating) return
  hydrating = true
  try {
    const persisted = await loadPersistedDraftLibrary()
    // null = the read FAILED (transient sqlite-init error); leave hydrated false so
    // the next subscribe retries instead of treating a failure as "no drafts". Until
    // it succeeds, schedulePersist() stays gated so no write can clobber disk.
    if (persisted == null) return
    hydrated = true
    const preHydrationDrafts = drafts
    const preHydrationRecent = recentMessages
    const { drafts: merged, seqCounter: nextSeq } = reconcileHydration(persisted, preHydrationDrafts)
    const mergedRecentMessages = reconcileRecentMessages(
      persisted.recentMessages ?? [],
      preHydrationRecent
    )
    seqCounter = nextSeq
    // Mark only rows actually created or modified locally before hydration as dirty.
    const persistedDraftIds = new Set((persisted.drafts ?? []).map((d) => d.id))
    const persistedByOwner = new Map(
      (persisted.drafts ?? [])
        .filter((d) => d.composerSessionId)
        .map((d) => [d.composerSessionId!, d.id]),
    )
    for (const live of preHydrationDrafts) {
      const ownerPersistedId = live.composerSessionId
        ? persistedByOwner.get(live.composerSessionId)
        : undefined
      if (ownerPersistedId) {
        dirtyDraftIds.add(ownerPersistedId)
        deletedDraftIds.delete(ownerPersistedId)
      } else if (!persistedDraftIds.has(live.id)) {
        dirtyDraftIds.add(live.id)
        createdDraftIds.add(live.id)
        deletedDraftIds.delete(live.id)
      }
    }
    for (const recent of preHydrationRecent) {
      dirtyRecentIds.add(recent.id)
      deletedRecentIds.delete(recent.id)
    }
    // composer recovery can arrive before a successful library read. apply its
    // latest body before notifying readers or persisting the reconciled library.
    const restored = merged.map((draft) => {
      const change = pendingBodyChanges.get(draft.id)
      if (change && change.body !== draft.body) {
        dirtyDraftIds.add(draft.id)
        deletedDraftIds.delete(draft.id)
        return { ...draft, ...change }
      }
      return draft
    })
    pendingBodyChanges.clear()
    drafts = sortedByRecency(restored)
    recentMessages = mergedRecentMessages
    listeners.forEach((listener) => listener())
    // only schedule a durable write when hydration actually reconciled live
    // pre-hydration edits; an idle tab reading disk must not bump storage revision.
    if (hasPendingDeltas()) schedulePersist()
  } finally {
    hydrating = false
  }
}

void hydrateDraftLibrary()

// session-unique id: a pre-hydration draft must not collide with a persisted `draft-*`
// (the collision that drops persisted drafts). Date.now() differs across sessions and
// the nonce keeps same-millisecond creates distinct; the id never changes after creation
// so a composer bound to it survives the hydration renumber.
let idNonce = 0
let recentIdNonce = 0
// per-runtime random tag prevents same-millisecond id collisions across browser tabs
const tabIdTag =
  typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
    ? crypto.randomUUID().slice(0, 8)
    : Math.random().toString(36).slice(2, 10)

export function createLibraryDraft(body: string): LibraryDraft {
  seqCounter += 1
  idNonce += 1
  const draft: LibraryDraft = {
    id: `draft-${Date.now().toString(36)}-${tabIdTag}-${idNonce}`,
    seq: seqCounter,
    slug: draftSlug(body),
    body,
    updatedAt: Date.now(),
  }
  dirtyDraftIds.add(draft.id)
  createdDraftIds.add(draft.id)
  deletedDraftIds.delete(draft.id)
  commit([draft, ...drafts])
  return draft
}

export function getComposerLibraryDraft(sessionId: string): LibraryDraft | undefined {
  return drafts.find((draft) => draft.composerSessionId === sessionId)
}

export function saveComposerLibraryDraft(sessionId: string, body: string) {
  if (!body.trim()) return
  const existing = getComposerLibraryDraft(sessionId)
  if (existing) {
    updateLibraryDraftBody(existing.id, body)
    return
  }
  seqCounter += 1
  idNonce += 1
  const id = `draft-${Date.now().toString(36)}-${tabIdTag}-${idNonce}`
  dirtyDraftIds.add(id)
  createdDraftIds.add(id)
  deletedDraftIds.delete(id)
  commit([{
    id,
    composerSessionId: sessionId,
    seq: seqCounter,
    slug: draftSlug(body),
    body,
    updatedAt: Date.now(),
  }, ...drafts])
}

export function removeComposerLibraryDraft(sessionId: string, sentBody: string) {
  const existing = getComposerLibraryDraft(sessionId)
  if (existing?.body === sentBody) deleteLibraryDraft(existing.id)
}

export function updateLibraryDraftBody(id: string, body: string) {
  const existing = drafts.find((d) => d.id === id)
  if ((!existing && hydrated) || existing?.body === body) return
  const change = { body, slug: draftSlug(body), updatedAt: Date.now() }
  if (!existing) {
    pendingBodyChanges.set(id, change)
    return
  }
  dirtyDraftIds.add(id)
  deletedDraftIds.delete(id)
  commit(
    drafts.map((d) =>
      d.id === id ? { ...d, ...change } : d
    )
  )
}

export function deleteLibraryDraft(id: string) {
  const next = drafts.filter((d) => d.id !== id)
  if (next.length === drafts.length) return
  dirtyDraftIds.delete(id)
  createdDraftIds.delete(id)
  deletedDraftIds.add(id)
  commit(next)
}

export function getLibraryDraft(id: string): LibraryDraft | undefined {
  return drafts.find((d) => d.id === id)
}

export function rememberRecentMessage(
  body: string,
  { preserveWhitespace = false, sessionSlug }: { preserveWhitespace?: boolean; sessionSlug?: string } = {},
): RecentMessage | undefined {
  const text = recentMessageText(body)
  const trimmed = text.trim()
  if (!trimmed) return undefined
  const normalized = preserveWhitespace ? text : trimmed
  if (recentMessages[0]?.body === normalized) return recentMessages[0]
  recentIdNonce += 1
  const sentAt = Date.now()
  const message: RecentMessage = {
    id: `recent-${sentAt.toString(36)}-${tabIdTag}-${recentIdNonce}`,
    body: normalized,
    sentAt,
    ...(sessionSlug ? { sessionSlug } : {}),
  }
  const rest: RecentMessage[] = []
  for (const item of recentMessages) {
    if (item.body === normalized) {
      dirtyRecentIds.delete(item.id)
      deletedRecentIds.add(item.id)
    } else {
      rest.push(item)
    }
  }
  dirtyRecentIds.add(message.id)
  deletedRecentIds.delete(message.id)
  commit(drafts, [message, ...rest].slice(0, MAX_RECENT_MESSAGES))
  return message
}

export function getRecentMessages(): RecentMessage[] {
  return recentMessages
}

export function getRecentMessage(id: string): RecentMessage | undefined {
  return recentMessages.find((message) => message.id === id)
}

function subscribe(listener: () => void) {
  // retry hydration on mount — covers a transient early-startup read failure.
  void hydrateDraftLibrary()
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

const unsubscribed = () => () => {}

// `live = false` reads the library without subscribing: a closed drafts sheet
// must not re-render on every keystroke or voice partial that rewrites the
// composer's autosave.
export function useDraftLibrary(live = true): LibraryDraft[] {
  return useSyncExternalStore(
    live ? subscribe : unsubscribed,
    () => drafts,
    () => drafts
  )
}

export function useDraftMenu(limit = Infinity) {
  const getSnapshot = useMemo(() => {
    let source: LibraryDraft[] | undefined
    let snapshot = { items: [] as { id: string; title: string }[], hasMore: false }
    return () => {
      if (source === drafts) return snapshot
      source = drafts
      const count = Math.min(drafts.length, limit)
      const hasMore = drafts.length > count
      if (hasMore === snapshot.hasMore && count === snapshot.items.length &&
          snapshot.items.every((item, index) => {
            const draft = drafts[index]!
            return item.id === draft.id && item.title === draftListTitle(draft)
          })) return snapshot
      snapshot = {
        items: drafts.slice(0, count).map((draft) => ({ id: draft.id, title: draftListTitle(draft) })),
        hasMore,
      }
      return snapshot
    }
  }, [limit])
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
}

// the composer label follows hydration renumbering without subscribing its
// whole chrome to the autosaved body on every letter.
export function useLibraryDraftSequence(id: string | undefined): number | undefined {
  const getSnapshot = useCallback(() => id ? getLibraryDraft(id)?.seq : undefined, [id])
  return useSyncExternalStore(id ? subscribe : unsubscribed, getSnapshot, getSnapshot)
}

// Whether the durable read has landed. Before it does, `drafts` is empty for a
// reason that is NOT "there are no drafts", so anything that treats a missing id
// as deleted (the editor pops on one) has to wait for this. hydrateDraftLibrary
// ends in commit(), which notifies these listeners, so the flip is delivered.
export function useDraftLibraryHydrated(): boolean {
  return useSyncExternalStore(
    subscribe,
    () => hydrated,
    () => hydrated
  )
}

export function useRecentMessages(): RecentMessage[] {
  return useSyncExternalStore(
    subscribe,
    () => recentMessages,
    () => recentMessages
  )
}
