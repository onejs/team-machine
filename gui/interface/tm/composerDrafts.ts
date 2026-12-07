import { useCallback, useMemo, useSyncExternalStore } from 'react'
import { mergeComposerDrafts, type Attachment } from './composerModel'
import {
  deleteLibraryDraft,
  getLibraryDraft,
  removeComposerLibraryDraft,
  saveComposerLibraryDraft,
  updateLibraryDraftBody,
} from './draftLibrary'
import { flushOnExit } from './persistLifecycle'
import {
  loadPersistedComposerDrafts,
  persistComposerDraft,
  removePersistedComposerDraft,
} from './composerDraftStore'

export type ComposerDraft = {
  draft: string
  attachments: Attachment[]
  dictatedViaVoice?: boolean
  // when set, this composer is editing a saved library draft (see draftLibrary.ts).
  // only the id rides along on the per-session draft (so "Draft N" mode survives a
  // session switch and an app restart, like the draft text). the "Draft N" number is
  // looked up live from the library by id, never denormalized here — so the hydration
  // renumber stays authoritative.
  libraryDraftId?: string
}

export type PersistedComposerDrafts = Record<string, ComposerDraft>

const composerDrafts = new Map<string, ComposerDraft>()
const composerDraftListeners = new Map<string, Set<() => void>>()
const emptyDraft: ComposerDraft = { draft: '', attachments: [], dictatedViaVoice: false }

// keys the user has actually stashed this session. on async hydration we must NOT
// clobber a draft the user already started typing while the durable load was in
// flight — the live value always wins over stale disk.
const touchedKeys = new Set<string>()

function composerDraftKey(sessionId: string | undefined) {
  return sessionId ?? ''
}

// a draft worth keeping has text or attachments. an empty one (sent/cleared) is
// removed from durable storage so it can't resurrect a just-sent message on relaunch.
export function isPersistableDraft(draft: ComposerDraft): boolean {
  return !!draft.draft.trim() || draft.attachments.length > 0
}

// on hydration, restore a persisted draft only when the user hasn't touched that
// session this launch AND the persisted draft is actually worth showing. pure so
// the no-clobber contract is unit-tested.
export function shouldRestorePersistedDraft(touched: boolean, persisted: ComposerDraft): boolean {
  return !touched && isPersistableDraft(persisted)
}

// after a hydration attempt that did NOT succeed, decide whether to schedule
// another. retry when a mount overlapped the in-flight read (its trigger was
// dropped by the in-flight guard → retryRequested) or a composer is mounted waiting
// for its draft, but stop after a bounded number of attempts so a permanently broken
// store can't loop forever. pure so the retry contract is unit-tested.
export function shouldRetryHydration(args: {
  hydrated: boolean
  attempts: number
  maxAttempts: number
  retryRequested: boolean
  listenerCount: number
}): boolean {
  if (args.hydrated || args.attempts >= args.maxAttempts) return false
  return args.retryRequested || args.listenerCount > 0
}

export function getComposerDraft(sessionId: string | undefined): ComposerDraft {
  return composerDrafts.get(composerDraftKey(sessionId)) ?? emptyDraft
}

export function isPreviewUriStashed(uri: string): boolean {
  for (const draft of composerDrafts.values()) {
    if (draft.attachments.some((a) => a.previewUri === uri)) return true
  }
  return false
}

// debounced per-session write-through. typing thrashes stash on every keystroke, so
// coalesce non-empty saves to ~one write per pause. an empty draft (send/clear)
// removes immediately — no debounce — so a force-quit right after sending can't
// leave the old draft on disk to reappear.
const PERSIST_DEBOUNCE_MS = 400
const PERSIST_DICTATION_THROTTLE_MS = 250
const persistTimers = new Map<string, ReturnType<typeof setTimeout>>()
const lastDictationFlushMs = new Map<string, number>()

function clearPersistTimer(key: string) {
  const existing = persistTimers.get(key)
  if (existing) {
    clearTimeout(existing)
    persistTimers.delete(key)
  }
}

function schedulePersist(key: string) {
  clearPersistTimer(key)
  const draft = composerDrafts.get(key)
  if (!draft || !isPersistableDraft(draft)) {
    void removePersistedComposerDraft(key)
    return
  }
  persistTimers.set(
    key,
    setTimeout(() => {
      persistTimers.delete(key)
      const current = composerDrafts.get(key)
      if (current && isPersistableDraft(current)) void persistComposerDraft(key, current)
      else void removePersistedComposerDraft(key)
    }, PERSIST_DEBOUNCE_MS)
  )
}

function flushComposerDraft(key: string): Promise<void> {
  clearPersistTimer(key)
  const draft = composerDrafts.get(key)
  return draft && isPersistableDraft(draft)
    ? persistComposerDraft(key, draft)
    : removePersistedComposerDraft(key)
}

export function flushComposerDrafts(): Promise<unknown> {
  return Promise.all([...persistTimers.keys()].map(flushComposerDraft))
}

flushOnExit(flushComposerDrafts)

export function stashComposerDraft(sessionId: string | undefined, draft: ComposerDraft) {
  const key = composerDraftKey(sessionId)
  const next: ComposerDraft = {
    ...draft,
    attachments: draft.attachments ?? [],
    dictatedViaVoice: !!draft.dictatedViaVoice && !!draft.draft.trim(),
  }
  const current = getComposerDraft(key)
  if (
    current.draft === next.draft &&
    current.attachments === next.attachments &&
    !!current.dictatedViaVoice === next.dictatedViaVoice &&
    current.libraryDraftId === next.libraryDraftId
  ) return
  touchedKeys.add(key)
  composerDrafts.set(key, next)
  composerDraftListeners.get(key)?.forEach((listener) => listener())
  schedulePersist(key)
  if (!next.libraryDraftId) saveComposerLibraryDraft(key, next.draft)
  // recognized words are recovery checkpoints, including a kill with no AppState event.
  // throttle to 250ms during streaming partials so rapid dictation doesn't hammer SQLite
  // on every interim word; onFinish/cancel/background still flush immediately.
  if (next.dictatedViaVoice) {
    const now = Date.now()
    const last = lastDictationFlushMs.get(key) ?? 0
    if (now - last >= PERSIST_DICTATION_THROTTLE_MS) {
      lastDictationFlushMs.set(key, now)
      flushComposerDraft(key)
    }
  }
}

// the library mirrors each composer's text (its autosave, or the open saved draft).
// the composer row is the per-partial checkpoint, so a kill mid-dictation leaves the
// library behind it; bring the library up to the restored text.
function restoreLibraryCopy(key: string, draft: ComposerDraft) {
  if (draft.libraryDraftId) updateLibraryDraftBody(draft.libraryDraftId, draft.draft)
  else saveComposerLibraryDraft(key, draft.draft)
}

// load durable drafts into the in-memory Map on launch and notify any composer
// already mounted on a restored session. fire-and-forget at module load AND on the
// first composer subscribe; on web/desktop the store no-ops so this is a cheap nothing.
let hydrated = false
let hydrating = false
// a hydrate triggered WHILE a read is in flight is dropped by the guard below; this
// records that so the in-flight attempt reschedules on failure — otherwise a first
// composer mount that overlaps a failed early-startup read would leave restore
// permanently skipped (no later trigger to retry).
let retryRequested = false
let hydrateAttempts = 0
const MAX_HYDRATE_ATTEMPTS = 5

export async function hydrateComposerDrafts() {
  if (hydrated) return
  if (hydrating) {
    retryRequested = true
    return
  }
  hydrating = true
  retryRequested = false
  hydrateAttempts += 1
  try {
    const persisted = await loadPersistedComposerDrafts()
    // null = the durable read FAILED (e.g. a transient sqlite-init error on the
    // very first call at startup). leave `hydrated` false so we retry instead of
    // treating a failure as "no drafts" and permanently skipping restore.
    if (persisted == null) return
    hydrated = true
    for (const [key, draft] of Object.entries(persisted)) {
      if (!shouldRestorePersistedDraft(touchedKeys.has(key), draft)) continue
      const restored: ComposerDraft = {
        draft: draft.draft,
        attachments: draft.attachments ?? [],
        dictatedViaVoice: !!draft.dictatedViaVoice && !!draft.draft.trim(),
        libraryDraftId: draft.libraryDraftId,
      }
      composerDrafts.set(key, restored)
      restoreLibraryCopy(key, restored)
      composerDraftListeners.get(key)?.forEach((listener) => listener())
    }
  } finally {
    hydrating = false
    // bounded + backed off so a genuinely-broken store can't tight-loop, and so
    // sqlite has time to come up after an early-startup transient.
    if (
      shouldRetryHydration({
        hydrated,
        attempts: hydrateAttempts,
        maxAttempts: MAX_HYDRATE_ATTEMPTS,
        retryRequested,
        listenerCount: composerDraftListeners.size,
      })
    ) {
      retryRequested = false
      setTimeout(() => void hydrateComposerDrafts(), 300)
    }
  }
}

void hydrateComposerDrafts()

export function subscribeComposerDraft(sessionId: string | undefined, listener: () => void) {
  // retry hydration when a composer mounts — covers the case where the module-load
  // attempt hit a transient early-startup failure; guarded so it's a no-op once done.
  void hydrateComposerDrafts()
  const key = composerDraftKey(sessionId)
  let listeners = composerDraftListeners.get(key)
  if (!listeners) {
    listeners = new Set()
    composerDraftListeners.set(key, listeners)
  }
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
    if (!listeners.size) composerDraftListeners.delete(key)
  }
}

export function useComposerDraft(sessionId: string | undefined) {
  const key = composerDraftKey(sessionId)
  const subscribe = useCallback((listener: () => void) => subscribeComposerDraft(key, listener), [key])
  const getSnapshot = useCallback(() => getComposerDraft(key), [key])
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
}

// the prefix controls keyboard traits and the send affordance; the field owns the full text.
export function useComposerDraftControls(sessionId: string) {
  const subscribe = useCallback((listener: () => void) => subscribeComposerDraft(sessionId, listener), [sessionId])
  const getSnapshot = useMemo(() => {
    let previous: { prefix: string; attachments: Attachment[]; libraryDraftId?: string } | undefined
    return () => {
      const { draft, attachments, libraryDraftId } = getComposerDraft(sessionId)
      const prefix = draft.trimStart().charAt(0)
      if (
        previous?.prefix === prefix &&
        previous.attachments === attachments &&
        previous.libraryDraftId === libraryDraftId
      ) return previous
      previous = { prefix, attachments, libraryDraftId }
      return previous
    }
  }, [sessionId])
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot)
}

// after a send that cleared the composer to `cleared`: a delivered draft leaves
// the library; a failed one comes back, as it was if nothing was typed since,
// else merged with the new words so neither is lost
export function settleComposerSend(sessionId: string, sent: ComposerDraft, cleared: ComposerDraft, delivered: boolean) {
  const current = getComposerDraft(sessionId)
  const untouched = current === cleared
  if (delivered) {
    if (untouched) removeComposerLibraryDraft(sessionId, sent.draft)
    // unless the composer has since opened another draft or the library copy was edited
    const id = sent.libraryDraftId
    if (id && current.libraryDraftId !== id && getLibraryDraft(id)?.body === sent.draft) deleteLibraryDraft(id)
    return
  }
  if (untouched) {
    stashComposerDraft(sessionId, sent)
    return
  }
  const { mergedDraft, mergedAttachments } = mergeComposerDrafts(
    sent.draft, sent.attachments, current.draft, current.attachments,
  )
  stashComposerDraft(sessionId, {
    ...current,
    draft: mergedDraft,
    attachments: mergedAttachments,
    dictatedViaVoice: sent.dictatedViaVoice || current.dictatedViaVoice,
  })
}
