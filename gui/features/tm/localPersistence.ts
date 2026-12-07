import type { LocalPersistenceAdapter, LocalTransaction } from 'limesync/data'
import { createLocalPersistence } from 'limesync/data/local-persistence'
import { teamMachineLocalQuery, type TeamMachineLocalSchema } from './localSchema'

const LOCAL_STORAGE_KEY = 'team-machine'
const LEGACY_LINUX_DRAFT_LIBRARY_KEY = 'tm.draft-library'
const LEGACY_WEB_VIEW_CURSOR_KEY = 'agentbus:sessionViewCursor'
const LIBRARY_META_ID = 'main'
const MAX_VIEW_CURSORS = 600

let sharedPersistence: LocalPersistenceAdapter | null = null

function createDeferredLocalPersistence(storageKey: string): LocalPersistenceAdapter {
  let inner: LocalPersistenceAdapter | null = null
  const resolve = () => (inner ??= createLocalPersistence(storageKey))
  return {
    open: (tables) => resolve().open(tables),
    commit: (ops) => resolve().commit(ops),
    clear: (tables) => resolve().clear?.(tables) ?? Promise.resolve(),
    close: () => (inner ? inner.close?.() ?? Promise.resolve() : Promise.resolve()),
  }
}

export function createTeamMachineLocalPersistence(): LocalPersistenceAdapter {
  if (!sharedPersistence) {
    // Platform-conditioned by package exports: isolated IndexedDB with built-in
    // cross-tab locking and conflict rebasing on web, bun:sqlite WAL on Linux desktop.
    // Defer construction in unconfigured headless Bun so pure test imports do not
    // throw at module evaluation; calling open() still fails loudly via LimeSync.
    const hasBrowserIdb = typeof indexedDB !== 'undefined'
    const hasBunDir = typeof process !== 'undefined' && Boolean(process.env?.LIMESYNC_LOCAL_DIR)
    sharedPersistence =
      hasBrowserIdb || hasBunDir
        ? createLocalPersistence(LOCAL_STORAGE_KEY)
        : createDeferredLocalPersistence(LOCAL_STORAGE_KEY)
  }
  return sharedPersistence
}

export function readNativeUiStateSnapshotSync(): Record<string, unknown> {
  return {}
}

export function deleteNativeUiStateRowsSync(): void {}

/**
 * One-shot import of legacy browser/Linux `localStorage` keys
 * (`tm.draft-library` and `agentbus:sessionViewCursor`) into the shared local
 * store, removing each key only after its rows commit safely.
 */
export async function migrateLegacyLocalStorage(
  runTx: <T>(work: (tx: LocalTransaction<TeamMachineLocalSchema>) => Promise<T> | T) => Promise<T>,
): Promise<boolean> {
  if (typeof localStorage === 'undefined') return true
  const now = Date.now()
  let allClean = true

  try {
    const rawLibrary = localStorage.getItem(LEGACY_LINUX_DRAFT_LIBRARY_KEY)
    if (rawLibrary !== null) {
      const parsed = JSON.parse(rawLibrary) as {
        drafts?: Array<{
          id?: unknown
          composerSessionId?: unknown
          seq?: unknown
          slug?: unknown
          body?: unknown
          updatedAt?: unknown
        }>
        seqCounter?: unknown
        recentMessages?: Array<{ id?: unknown; body?: unknown; sentAt?: unknown }>
      }
      await runTx(async (tx) => {
        const existingDraftIds = new Set(
          (await tx.run(teamMachineLocalQuery.library_draft)).map((d) => d.id),
        )
        let maxSeq =
          (await tx.run(teamMachineLocalQuery.library_meta.where('id', LIBRARY_META_ID).one()))
            ?.seq_counter ?? 0
        if (typeof parsed.seqCounter === 'number' && Number.isFinite(parsed.seqCounter)) {
          maxSeq = Math.max(maxSeq, Math.trunc(parsed.seqCounter))
        }
        for (const draft of parsed.drafts ?? []) {
          if (
            typeof draft?.id !== 'string' ||
            typeof draft.seq !== 'number' ||
            typeof draft.body !== 'string'
          ) {
            continue
          }
          maxSeq = Math.max(maxSeq, Math.trunc(draft.seq))
          if (existingDraftIds.has(draft.id)) continue
          await tx.mutate.library_draft.upsert({
            id: draft.id,
            composer_session_id:
              typeof draft.composerSessionId === 'string' ? draft.composerSessionId : null,
            seq: Math.trunc(draft.seq),
            slug: typeof draft.slug === 'string' ? draft.slug : '',
            body: draft.body,
            updated_at:
              typeof draft.updatedAt === 'number' && Number.isFinite(draft.updatedAt)
                ? draft.updatedAt
                : now,
          })
        }
        await tx.mutate.library_meta.upsert({
          id: LIBRARY_META_ID,
          seq_counter: maxSeq,
        })
        const existingRecent = new Set(
          (await tx.run(teamMachineLocalQuery.recent_message)).map((m) => m.id),
        )
        for (const msg of parsed.recentMessages ?? []) {
          if (
            typeof msg?.id !== 'string' ||
            typeof msg.body !== 'string' ||
            typeof msg.sentAt !== 'number'
          ) {
            continue
          }
          if (existingRecent.has(msg.id)) continue
          await tx.mutate.recent_message.upsert({
            id: msg.id,
            body: msg.body,
            sent_at: msg.sentAt,
          })
        }
      })
      localStorage.removeItem(LEGACY_LINUX_DRAFT_LIBRARY_KEY)
    }
  } catch {
    allClean = false
  }

  try {
    const rawCursors = localStorage.getItem(LEGACY_WEB_VIEW_CURSOR_KEY)
    if (rawCursors !== null) {
      const parsed = JSON.parse(rawCursors) as unknown
      if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
        const legacyEntries = Object.entries(parsed as Record<string, unknown>).filter(
          (entry): entry is [string, number] =>
            typeof entry[1] === 'number' && Number.isFinite(entry[1]),
        )
        if (legacyEntries.length > 0) {
          await runTx(async (tx) => {
            const merged = new Map<string, number>()
            for (const row of await tx.run(teamMachineLocalQuery.session_view_cursor)) {
              merged.set(row.session_id, row.viewed_ts_ms)
            }
            for (const [sessionId, ts] of legacyEntries) {
              const prev = merged.get(sessionId)
              if (prev === undefined || ts > prev) merged.set(sessionId, ts)
            }
            const kept = [...merged.entries()]
              .sort((a, b) => b[1] - a[1])
              .slice(0, MAX_VIEW_CURSORS)
            for (const [sessionId, ts] of kept) {
              await tx.mutate.session_view_cursor.upsert({
                session_id: sessionId,
                viewed_ts_ms: ts,
              })
            }
          })
        }
      }
      localStorage.removeItem(LEGACY_WEB_VIEW_CURSOR_KEY)
    }
  } catch {
    allClean = false
  }

  return allClean
}
