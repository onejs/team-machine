import { One } from 'one'
import type { LocalPersistenceAdapter, LocalTransaction } from 'limesync/data'
import {
  createLocalPersistence,
  deleteLocalTableRowsSync,
  readLocalTableRowsSync,
} from 'limesync/data/local-persistence/native'
import type { ReadonlyJSONValue } from 'limesync/zero'
import type { TeamMachineLocalSchema } from './localSchema'
import { teamMachineLocalQuery } from './localSchema'
import {
  openSQLiteDatabaseAsync,
  openSQLiteDatabaseSync,
  sqliteDirectory,
  sqlitePathSync,
} from './sqliteStorage.native'

const LOCAL_STORAGE_KEY = 'team-machine'
const LOCAL_DB_FILENAME = 'team-machine-local.db'
const LEGACY_UI_STATE_FILENAME = 'team-machine-ui-state.json'
const LEGACY_SHARE_DECK_FILENAME = 'team-machine-floating-share-pips.json'
const LEGACY_COMPOSER_DRAFTS_DB = 'composer-drafts.db'
const LEGACY_DRAFT_LIBRARY_DB = 'draft-library.db'
const LEGACY_VIEW_CURSOR_KEY = 'agentbus.sessionViewCursor'
const LIBRARY_META_ID = 'main'
const MAX_VIEW_CURSORS = 600

function localDatabaseFile(filename = LOCAL_DB_FILENAME) {
  return new One.FileSystem.File(sqliteDirectory(), filename)
}

function legacyUiStateFile() {
  return new One.FileSystem.File(One.FileSystem.Paths.document, LEGACY_UI_STATE_FILENAME)
}

function legacyShareDeckFile() {
  return new One.FileSystem.File(One.FileSystem.Paths.document, LEGACY_SHARE_DECK_FILENAME)
}

// the share deck used to live in its own file; carry its cards into the
// `pipDeck.cards` row the first launch after, so that update keeps the deck.
// the deck checks each card when it restores it.
function legacyShareDeck(expanded: unknown): Record<string, unknown> | undefined {
  try {
    const file = legacyShareDeckFile()
    if (!file.exists) return undefined
    const parsed = JSON.parse(file.textSync()) as { items?: unknown }
    if (!Array.isArray(parsed.items)) return undefined
    const cards = parsed.items.map((item, key) => {
      const share = item as { id?: unknown; inboxQuestionId?: unknown }
      const id = typeof share.inboxQuestionId === 'string' ? `question:${share.inboxQuestionId}` : `share:${String(share.id)}`
      return { key, id, kind: 'share', item }
    })
    return { cards, front: cards[0]?.id ?? '', expanded: expanded === true }
  } catch {
    return undefined
  }
}

function hasAnySQLiteFiles(filename: string): boolean {
  for (const suffix of ['', '-wal', '-shm', '-journal']) {
    try {
      if (localDatabaseFile(`${filename}${suffix}`).exists) return true
    } catch {
      return true
    }
  }
  return false
}

function deleteSQLiteFiles(filename: string): boolean {
  let ok = true
  for (const suffix of ['', '-wal', '-shm', '-journal']) {
    try {
      const file = localDatabaseFile(`${filename}${suffix}`)
      if (file.exists) {
        file.delete()
        if (file.exists) ok = false
      }
    } catch {
      ok = false
    }
  }
  return ok
}

let sharedNativePersistence: LocalPersistenceAdapter | null = null

export function createTeamMachineLocalPersistence(
  filename = LOCAL_DB_FILENAME,
): LocalPersistenceAdapter {
  if (filename === LOCAL_DB_FILENAME && sharedNativePersistence) {
    return sharedNativePersistence
  }
  const adapter = createLocalPersistence(LOCAL_STORAGE_KEY, { filename })
  if (filename === LOCAL_DB_FILENAME) {
    sharedNativePersistence = adapter
  }
  return adapter
}

function readLegacyUiStateJsonStrict(): Record<string, unknown> {
  const file = legacyUiStateFile()
  if (!file.exists) return {}
  const parsed = JSON.parse(file.textSync()) as unknown
  return parsed && typeof parsed === 'object' && !Array.isArray(parsed)
    ? (parsed as Record<string, unknown>)
    : {}
}

function readLegacyUiStateJsonSync(): Record<string, unknown> {
  try {
    return readLegacyUiStateJsonStrict()
  } catch {
    return {}
  }
}

/**
 * Read saved `ui_state` rows synchronously at module boot so the very first
 * native render already shows the persisted shell tab, open chat, and PiP deck
 * with zero hydration flash (matching specs/mobile-ui-state.md). Falls back once
 * to the legacy JSON file on upgrade launches before migration runs.
 */
export function readNativeUiStateSnapshotSync(): Record<string, unknown> {
  const rows = readLocalTableRowsSync(LOCAL_STORAGE_KEY, 'ui_state', {
    filename: LOCAL_DB_FILENAME,
  }) as unknown as ReadonlyArray<{ key?: unknown; value?: unknown }>
  const out: Record<string, unknown> = {}
  for (const row of rows) {
    if (typeof row.key === 'string') {
      out[row.key] = row.value
    }
  }
  const snapshot = Object.keys(out).length === 0 ? readLegacyUiStateJsonSync() : out
  if (!('pipDeck.cards' in snapshot)) {
    const deck = legacyShareDeck(snapshot.pipShareExpanded)
    if (deck) snapshot['pipDeck.cards'] = deck
  }
  return snapshot
}

export function deleteNativeUiStateRowsSync(): void {
  deleteLocalTableRowsSync(LOCAL_STORAGE_KEY, 'ui_state', undefined, {
    filename: LOCAL_DB_FILENAME,
  })
}

type OpenedLegacyDb = {
  exec(sql: string): Promise<void> | void
  prepare(sql: string):
    | Promise<{ all(...args: unknown[]): Promise<unknown[]> | unknown[]; finalize(): Promise<void> | void }>
    | { all(...args: unknown[]): unknown[]; finalize(): void }
  close(): Promise<void> | void
}

async function openLegacySQLiteDatabase(filename: string): Promise<OpenedLegacyDb> {
  const db: OpenedLegacyDb =
    One.platform === 'ios'
      ? ((await openSQLiteDatabaseAsync(filename)) as unknown as OpenedLegacyDb)
      : (await One.FileSystem.makeDirectory(sqliteDirectory().uri),
        openSQLiteDatabaseSync(sqlitePathSync(filename)))
  try {
    await db.exec('PRAGMA busy_timeout = 5000')
    return db
  } catch (error) {
    try {
      await db.close()
    } catch {}
    throw error
  }
}

async function readLegacySQLiteRows(
  filename: string,
  sql: string,
): Promise<Array<Record<string, unknown>> | null> {
  if (!localDatabaseFile(filename).exists) return null
  const db = await openLegacySQLiteDatabase(filename)
  try {
    const stmt = await db.prepare(sql)
    try {
      const rows = await (stmt.all as () => Promise<unknown[]> | unknown[])()
      return Array.isArray(rows) ? (rows as Array<Record<string, unknown>>) : []
    } finally {
      await stmt.finalize()
    }
  } catch (error) {
    // Only treat a genuinely absent legacy table as empty; transient SQLite I/O
    // or lock errors must propagate so we never delete an unread source DB.
    if (error instanceof Error && /no such table/i.test(error.message)) {
      return []
    }
    throw error
  } finally {
    try {
      await db.close()
    } catch {}
  }
}

/**
 * One-shot import of legacy native files (`team-machine-ui-state.json`,
 * `composer-drafts.db`, `draft-library.db`, and Keychain `agentbus.sessionViewCursor`)
 * into `team-machine-local.db`. Each legacy source is removed only after its
 * rows commit safely, and newer rows already in `team-machine-local.db` always win.
 */
export async function migrateLegacyLocalStorage(
  runTx: <T>(work: (tx: LocalTransaction<TeamMachineLocalSchema>) => Promise<T> | T) => Promise<T>,
): Promise<boolean> {
  const now = Date.now()
  let allClean = true

  const uiFile = legacyUiStateFile()
  if (uiFile.exists) {
    try {
      const legacyUi = readLegacyUiStateJsonStrict()
      const entries = Object.entries(legacyUi)
      if (entries.length > 0) {
        await runTx(async (tx) => {
          const existing = new Set(
            (await tx.run(teamMachineLocalQuery.ui_state)).map((row) => row.key),
          )
          for (const [key, value] of entries) {
            if (existing.has(key)) continue
            await tx.mutate.ui_state.upsert({
              key,
              value: (value ?? null) as ReadonlyJSONValue | null,
              updated_at: now,
            })
          }
        })
      }
      uiFile.delete()
      if (uiFile.exists) allClean = false
    } catch {
      allClean = false
    }
  }

  // the boot snapshot carried the old deck file in; drop it once the deck has
  // saved its own row, so a launch killed before that write still has it.
  try {
    const deckFile = legacyShareDeckFile()
    if (deckFile.exists) {
      const saved = await runTx((tx) =>
        tx.run(teamMachineLocalQuery.ui_state.where('key', 'pipDeck.cards').one()),
      )
      if (saved) deckFile.delete()
    }
  } catch {
    allClean = false
  }

  if (localDatabaseFile(LEGACY_COMPOSER_DRAFTS_DB).exists) {
    try {
      const rows = await readLegacySQLiteRows(
        LEGACY_COMPOSER_DRAFTS_DB,
        'SELECT session_id, payload FROM drafts',
      )
      if (rows) {
        await runTx(async (tx) => {
          const existing = new Set(
            (await tx.run(teamMachineLocalQuery.composer_draft)).map((row) => row.session_id),
          )
          for (const row of rows) {
            if (typeof row.session_id !== 'string' || typeof row.payload !== 'string') continue
            if (existing.has(row.session_id)) continue
            try {
              const parsed = JSON.parse(row.payload) as {
                draft?: unknown
                attachments?: unknown
                dictatedViaVoice?: unknown
                libraryDraftId?: unknown
              }
              await tx.mutate.composer_draft.upsert({
                session_id: row.session_id,
                draft: typeof parsed.draft === 'string' ? parsed.draft : '',
                attachments: (Array.isArray(parsed.attachments)
                  ? parsed.attachments
                  : []) as ReadonlyJSONValue[],
                dictated_via_voice: Boolean(parsed.dictatedViaVoice),
                library_draft_id:
                  typeof parsed.libraryDraftId === 'string' ? parsed.libraryDraftId : null,
                updated_at: now,
              })
            } catch {}
          }
        })
        if (!deleteSQLiteFiles(LEGACY_COMPOSER_DRAFTS_DB)) allClean = false
      }
    } catch {
      allClean = false
    }
  } else if (hasAnySQLiteFiles(LEGACY_COMPOSER_DRAFTS_DB)) {
    if (!deleteSQLiteFiles(LEGACY_COMPOSER_DRAFTS_DB)) allClean = false
  }

  if (localDatabaseFile(LEGACY_DRAFT_LIBRARY_DB).exists) {
    try {
      const rows = await readLegacySQLiteRows(
        LEGACY_DRAFT_LIBRARY_DB,
        'SELECT payload FROM library WHERE id = 1',
      )
      if (rows) {
        const payload = rows[0]?.payload
        if (typeof payload === 'string') {
          const parsed = JSON.parse(payload) as {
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
            const existingDrafts = await tx.run(teamMachineLocalQuery.library_draft)
            const existingDraftIds = new Set(existingDrafts.map((d) => d.id))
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
        }
        if (!deleteSQLiteFiles(LEGACY_DRAFT_LIBRARY_DB)) allClean = false
      }
    } catch {
      allClean = false
    }
  } else if (hasAnySQLiteFiles(LEGACY_DRAFT_LIBRARY_DB)) {
    if (!deleteSQLiteFiles(LEGACY_DRAFT_LIBRARY_DB)) allClean = false
  }

  // the mac's login keychain asks for the account password whenever the
  // app's signature differs from the item's writer, as every dev build does
  if (One.platform !== 'ios') return allClean

  try {
    const rawCursors = await One.SecureStore.getItem(LEGACY_VIEW_CURSOR_KEY)
    if (typeof rawCursors === 'string' && rawCursors.length > 0) {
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
      await One.SecureStore.deleteItem(LEGACY_VIEW_CURSOR_KEY)
    }
  } catch {
    allClean = false
  }

  return allClean
}
