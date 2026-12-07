// Integration test for Team Machine's unified local data tables over real SQLite.
// Run: bun features/tm/localData.test.ts

import { Database } from 'bun:sqlite'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

// Provide an isolated directory for LimeSync's built-in bun:sqlite local
// persistence before importing localData/uiState modules.
const testLocalDir = mkdtempSync(join(tmpdir(), 'tm-local-data-test-'))
process.env.LIMESYNC_LOCAL_DIR = testLocalDir
process.on('exit', () => {
  try {
    rmSync(testLocalDir, { recursive: true, force: true })
  } catch {}
})

const { createSQLiteLocalPersistence } = await import('limesync/data')
const { createLocalPersistence } = await import('limesync/data/local-persistence')
type LocalSQLiteExecutor = import('limesync/data').LocalSQLiteExecutor
type Row = import('limesync/zero').Row
const {
  createTeamMachineLocalStore,
  localQuery,
  runLocalTransaction,
  teamMachineLocalStore,
} = await import('./localData')
const { migrateLegacyLocalStorage } = await import('./localPersistence')
const { rewriteDirectDaemonPullBody } = await import('./zero/daemonQueryTransform')
const { advanceSessionViewCursor, pruneSessionViewCursors } = await import(
  '~/interface/tm/mobile/sessionViewCursorModel'
)
const { flushUiState, uiState } = await import('~/interface/tm/uiState')
const {
  clearAllPersistedComposerDrafts,
  loadPersistedComposerDrafts,
  persistComposerDraft,
} = await import('~/interface/tm/composerDraftStore')
const { loadPersistedDraftLibrary, persistDraftLibrary, persistDraftLibraryDelta } =
  await import('~/interface/tm/draftLibraryStore')

function assert(cond: unknown, message: string): asserts cond {
  if (!cond) {
    console.error(`FAIL: ${message}`)
    process.exit(1)
  }
}

function wrapBunSqlite(db: Database): LocalSQLiteExecutor {
  return {
    exec(sql: string) {
      db.exec(sql)
    },
    all(sql: string, params: readonly unknown[] = []): Row[] {
      return db.query(sql).all(...(params as any[])) as Row[]
    },
    run(sql: string, params: readonly unknown[] = []) {
      return db.query(sql).run(...(params as any[]))
    },
  }
}

// 1. Real single-SQLite round-trip across restart for all 6 local tables + local-to-local join
const rawDb = new Database(':memory:')
const executor = wrapBunSqlite(rawDb)

const store1 = createTeamMachineLocalStore(createSQLiteLocalPersistence(executor))
await store1.open()

await store1.transaction(async (tx) => {
  await tx.mutate.ui_state.upsert({
    key: 'webShellTab',
    value: 'code',
    updated_at: 100,
  })
  await tx.mutate.library_draft.upsert({
    id: 'draft-1',
    composer_session_id: 's1',
    seq: 1,
    slug: 'ship local tables',
    body: 'ship local tables today',
    updated_at: 200,
  })
  await tx.mutate.library_meta.upsert({
    id: 'main',
    seq_counter: 1,
  })
  await tx.mutate.composer_draft.upsert({
    session_id: 's1',
    draft: 'ship local tables today',
    attachments: [{ kind: 'file', path: '/tmp/a.txt' }],
    dictated_via_voice: true,
    library_draft_id: 'draft-1',
    updated_at: 250,
  })
  await tx.mutate.recent_message.upsert({
    id: 'r1',
    body: 'previous sent prompt',
    sent_at: 300,
  })
  await tx.mutate.session_view_cursor.upsert({
    session_id: 's1',
    viewed_ts_ms: 400,
  })
})

// rollback-safe atomic draft + counter write: failure mid-transaction leaves both untouched
let rolledBack = false
try {
  await store1.transaction(async (tx) => {
    await tx.mutate.library_draft.upsert({
      id: 'draft-2',
      composer_session_id: null,
      seq: 2,
      slug: 'should roll back',
      body: 'should roll back',
      updated_at: 500,
    })
    await tx.mutate.library_meta.upsert({ id: 'main', seq_counter: 2 })
    throw new Error('simulated failure')
  })
} catch (error) {
  rolledBack = String(error).includes('simulated failure')
}
assert(rolledBack, 'atomic draft+counter transaction rejects on error')

await store1.close()

// reopen fresh store on the same single SQLite DB (simulating cold app restart)
const store2 = createTeamMachineLocalStore(createSQLiteLocalPersistence(executor))
await store2.open()

const restoredTab = await store2.run(localQuery.ui_state.where('key', 'webShellTab').one())
assert(restoredTab?.value === 'code', 'ui_state survives restart in shared SQLite')

const joinedDraft = (await store2.run(
  localQuery.composer_draft.where('session_id', 's1').related('libraryDraft').one()
)) as any
assert(joinedDraft?.draft === 'ship local tables today', 'composer_draft survives restart')
assert(joinedDraft?.dictated_via_voice === true, 'dictated_via_voice flag preserved')
assert(joinedDraft?.libraryDraft?.seq === 1, 'local-to-local composer_draft -> libraryDraft join resolves')

const restoredMeta = await store2.run(localQuery.library_meta.where('id', 'main').one())
assert(restoredMeta?.seq_counter === 1, 'failed transaction rolled back library_meta.seq_counter')
const restoredDraft2 = await store2.run(localQuery.library_draft.where('id', 'draft-2').one())
assert(restoredDraft2 === undefined, 'failed transaction rolled back library_draft row')

const restoredRecent = await store2.run(localQuery.recent_message.where('id', 'r1').one())
assert(restoredRecent?.body === 'previous sent prompt', 'recent_message survives restart')

const restoredCursor = await store2.run(
  localQuery.session_view_cursor.where('session_id', 's1').one()
)
assert(restoredCursor?.viewed_ts_ms === 400, 'session_view_cursor survives restart')

// 2. Monotonic cursor upsert + pruning at 600 rows inside one transaction
let cursorMap: Record<string, number> = {}
for (let i = 1; i <= 620; i++) {
  cursorMap = advanceSessionViewCursor(cursorMap, `sess-${i}`, i * 10)
}
const pruned = pruneSessionViewCursors(cursorMap, 600, ['sess-1'])
assert(Object.keys(pruned).length === 600, 'pruned cursor set caps at 600')
assert(pruned['sess-1'] === 10, 'preserved session stays in pruned window')

await store2.transaction(async (tx) => {
  await tx.mutate.session_view_cursor.delete({ session_id: 's1' })
  for (const [sessionId, ts] of Object.entries(pruned)) {
    await tx.mutate.session_view_cursor.upsert({
      session_id: sessionId,
      viewed_ts_ms: ts,
    })
  }
})
const allCursors = await store2.run(localQuery.session_view_cursor)
assert(allCursors.length === 600, 'SQLite stores exact 600 pruned cursor rows')

await store2.close()
rawDb.close()

// 3. Shared store module round-trips for uiState, composerDraftStore, and draftLibraryStore
const testPref = uiState<string>(
  'localDataTestPref',
  'initial',
  (v): v is string => typeof v === 'string'
)
testPref.set('updated')
await flushUiState()
assert(testPref.get() === 'updated', 'uiState updates and flushes cleanly')

await persistComposerDraft('s-mod', {
  draft: 'hello from module',
  attachments: [],
  dictatedViaVoice: false,
})
const loadedDrafts = await loadPersistedComposerDrafts()
assert(loadedDrafts?.['s-mod']?.draft === 'hello from module', 'composerDraftStore round-trips through local table')
await clearAllPersistedComposerDrafts()
const afterClear = await loadPersistedComposerDrafts()
assert(Object.keys(afterClear ?? {}).length === 0, 'clearAllPersistedComposerDrafts wipes composer_draft table')

await persistDraftLibrary({
  drafts: [{ id: 'd-mod', seq: 3, slug: 'saved note', body: 'saved note body', updatedAt: 999 }],
  seqCounter: 3,
  recentMessages: [{ id: 'rm-1', body: 'recent text', sentAt: 888 }],
})
const loadedLib = await loadPersistedDraftLibrary()
assert(loadedLib?.seqCounter === 3 && loadedLib.drafts[0]?.id === 'd-mod', 'draftLibraryStore round-trips atomically')
assert(loadedLib?.recentMessages?.[0]?.body === 'recent text', 'recentMessages round-trip in draftLibraryStore')

// 4. Multi-writer / cross-tab revision conflict recovery (simulating Tab A + Tab B on shared storage)
const sharedDb = new Database(':memory:')
const sharedExec = wrapBunSqlite(sharedDb)
const tabA = createTeamMachineLocalStore({
  ...createSQLiteLocalPersistence(sharedExec),
  maxConflictRetries: 6,
})
const tabB = createTeamMachineLocalStore({
  ...createSQLiteLocalPersistence(sharedExec),
  maxConflictRetries: 6,
})
await tabA.open()
await tabB.open()

// Tab A writes library_draft (advances persisted revision 0 -> 1)
await runLocalTransaction(async (tx) => {
  await tx.mutate.library_draft.upsert({
    id: 'tab-a-draft',
    composer_session_id: null,
    seq: 1,
    slug: 'from tab A',
    body: 'from tab A',
    updated_at: 1000,
  })
}, tabA)

// Tab B (stale at revision 0) writes composer_draft and then ui_state -> both rebase cleanly
await runLocalTransaction(async (tx) => {
  await tx.mutate.composer_draft.upsert({
    session_id: 'tab-b-sess',
    draft: 'from tab B',
    attachments: [],
    dictated_via_voice: false,
    library_draft_id: null,
    updated_at: 1100,
  })
}, tabB)
await runLocalTransaction(async (tx) => {
  await tx.mutate.ui_state.upsert({
    key: 'tabBPref',
    value: 'saved',
    updated_at: 1200,
  })
}, tabB)

const tabBVerifyLib = await tabB.run(localQuery.library_draft.where('id', 'tab-a-draft').one())
const tabBVerifyComp = await tabB.run(localQuery.composer_draft.where('session_id', 'tab-b-sess').one())
const tabBVerifyUi = await tabB.run(localQuery.ui_state.where('key', 'tabBPref').one())
assert(tabBVerifyLib?.body === 'from tab A', 'cross-tab rebase preserves Tab A library draft')
assert(tabBVerifyComp?.draft === 'from tab B', 'cross-tab rebase persists Tab B composer draft')
assert(tabBVerifyUi?.value === 'saved', 'subsequent Tab B ui_state write succeeds without wedging')
await tabA.close()
await tabB.close()
sharedDb.close()

// 5. Delta draft library commits preserve peer edits, peer deletions, and unique seqs
await runLocalTransaction(async (tx) => {
  for (const row of await tx.run(localQuery.library_draft)) {
    await tx.mutate.library_draft.delete({ id: row.id })
  }
  await tx.mutate.library_draft.upsert({
    id: 'd-shared-1',
    composer_session_id: null,
    seq: 1,
    slug: 'peer edited',
    body: 'edited by tab A',
    updated_at: 1500,
  })
  // d-shared-2 was deleted by Tab A; Tab A also created d-peer-new at seq 3
  await tx.mutate.library_draft.upsert({
    id: 'd-peer-new',
    composer_session_id: null,
    seq: 3,
    slug: 'tab A new',
    body: 'created by tab A',
    updated_at: 1550,
  })
  await tx.mutate.library_meta.upsert({ id: 'main', seq_counter: 3 })
})
const deltaResult = await persistDraftLibraryDelta({
  upserts: [
    {
      id: 'd-tab-b-new',
      seq: 3,
      slug: 'tab B new',
      body: 'created by tab B with colliding seq',
      updatedAt: 1600,
    },
  ],
  newDraftIds: ['d-tab-b-new'],
  deletedDraftIds: [],
  seqCounter: 3,
  recentUpserts: [{ id: 'rm-2', body: 'second recent', sentAt: 1600 }],
  deletedRecentIds: [],
})
assert(deltaResult !== null, 'delta draft library commit succeeds')
assert(
  deltaResult.reassignedSeqs['d-tab-b-new'] === 4 && deltaResult.seqCounter === 4,
  'colliding new draft seq is reassigned atomically to 4',
)
const mergedAfterPeer = await loadPersistedDraftLibrary()
assert(
  mergedAfterPeer?.drafts.find((d) => d.id === 'd-shared-1')?.body === 'edited by tab A',
  'unrelated delta commit never reverts peer edits',
)
assert(
  !mergedAfterPeer?.drafts.some((d) => d.id === 'd-shared-2'),
  'unrelated delta commit never resurrects peer deletions',
)
assert(
  mergedAfterPeer?.drafts.find((d) => d.id === 'd-peer-new')?.seq === 3 &&
    mergedAfterPeer?.drafts.find((d) => d.id === 'd-tab-b-new')?.seq === 4,
  'both peer and local new drafts keep distinct sequence numbers',
)

// 6. Legacy web/Linux localStorage migration + durable localStorage persistence across restart
const fakeStorage = new Map<string, string>([
  [
    'tm.draft-library',
    JSON.stringify({
      drafts: [{ id: 'legacy-d1', seq: 4, slug: 'old note', body: 'old note body', updatedAt: 500 }],
      seqCounter: 4,
      recentMessages: [{ id: 'legacy-rm1', body: 'old recent', sentAt: 400 }],
    }),
  ],
  ['agentbus:sessionViewCursor', JSON.stringify({ 'legacy-sess': 777 })],
])
const prevLocalStorage = (globalThis as { localStorage?: unknown }).localStorage
;(globalThis as { localStorage?: unknown }).localStorage = {
  getItem: (k: string) => fakeStorage.get(k) ?? null,
  setItem: (k: string, v: string) => {
    fakeStorage.set(k, v)
  },
  removeItem: (k: string) => {
    fakeStorage.delete(k)
  },
}
try {
  // Simulate Linux Bun desktop host (bun:sqlite via LIMESYNC_LOCAL_DIR) across cold restart
  const linuxStore1 = createTeamMachineLocalStore(
    createLocalPersistence('linux-test', { directory: testLocalDir }),
  )
  await linuxStore1.open()
  const ok = await migrateLegacyLocalStorage((work) =>
    runLocalTransaction(work, linuxStore1),
  )
  assert(ok === true, 'legacy localStorage migration completes cleanly')
  assert(!fakeStorage.has('tm.draft-library'), 'legacy tm.draft-library key removed after commit')
  assert(
    !fakeStorage.has('agentbus:sessionViewCursor'),
    'legacy agentbus:sessionViewCursor (colon) key removed after commit',
  )
  await linuxStore1.close()

  // Cold restart into a fresh store reading only the persisted bun:sqlite database
  const linuxStore2 = createTeamMachineLocalStore(
    createLocalPersistence('linux-test', { directory: testLocalDir }),
  )
  await linuxStore2.open()
  const migDraft = await linuxStore2.run(localQuery.library_draft.where('id', 'legacy-d1').one())
  const migCursor = await linuxStore2.run(
    localQuery.session_view_cursor.where('session_id', 'legacy-sess').one(),
  )
  assert(migDraft?.body === 'old note body', 'migrated Linux draft survives cold restart in durable localStorage')
  assert(migCursor?.viewed_ts_ms === 777, 'migrated web colon view cursor survives cold restart')
  await linuxStore2.close()
} finally {
  ;(globalThis as { localStorage?: unknown }).localStorage = prevLocalStorage
}

// 7. Direct-daemon native Zero pull body rewrites named query puts to ASTs
const directPayload = JSON.stringify({
  clientID: 'c1',
  clientGroupID: 'g1',
  cookie: null,
  queries: {
    baseVersion: 0,
    version: 1,
    patch: [
      { op: 'clear' },
      { op: 'put', hash: 'h1', name: 'session.sample', args: [{ limit: 5 }] },
      { op: 'del', hash: 'h0' },
    ],
  },
})
const rewritten = JSON.parse(
  rewriteDirectDaemonPullBody(directPayload, (name, args) => ({
    table: name,
    limit: (args[0] as { limit?: number })?.limit,
  })),
)
assert(rewritten.queries.patch[0].op === 'clear', 'clear op preserved in direct daemon pull')
assert(
  rewritten.queries.patch[1].op === 'put' &&
    rewritten.queries.patch[1].hash === 'h1' &&
    rewritten.queries.patch[1].name === undefined &&
    rewritten.queries.patch[1].ast?.table === 'session.sample' &&
    rewritten.queries.patch[1].ast?.limit === 5,
  'named query put rewritten to AST for direct daemon pull',
)
assert(rewritten.queries.patch[2].op === 'del', 'del op preserved in direct daemon pull')

// Ensure default singleton stays healthy after tests
await teamMachineLocalStore.open()

console.log('localData.test passed')
