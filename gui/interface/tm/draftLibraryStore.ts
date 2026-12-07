import {
  localQuery,
  openTeamMachineLocalStore,
  runLocalTransaction,
  teamMachineLocalStore,
} from '~/features/tm/localData'
import type { LibraryDraft, PersistedDraftLibrary, RecentMessage } from './draftLibrary'

// Durable local persistence for the message-draft library and recent-message
// recovery cache, backed by the `library_draft`, `library_meta`, and
// `recent_message` local tables in Team Machine's shared LocalDataStore.
// Writes commit delta operations atomically inside one cross-tab-safe
// transaction so peer tabs never revert each other's edits, resurrect deletions,
// or allocate duplicate draft sequence numbers.

const LIBRARY_META_ID = 'main'
export const MAX_RECENT_MESSAGES = 30

export type DraftLibraryDelta = {
  readonly upserts: readonly LibraryDraft[]
  readonly newDraftIds: readonly string[]
  readonly deletedDraftIds: readonly string[]
  readonly seqCounter: number
  readonly recentUpserts: readonly RecentMessage[]
  readonly deletedRecentIds: readonly string[]
}

export type DraftLibraryCommitResult = {
  readonly seqCounter: number
  readonly reassignedSeqs: Readonly<Record<string, number>>
}

let persistQueue: Promise<unknown> = Promise.resolve()

// resolves to the library on success ({ drafts: [], seqCounter: 0, recentMessages: [] }
// when empty), or null when the read FAILED so hydration retries on transient errors.
export async function loadPersistedDraftLibrary(): Promise<PersistedDraftLibrary | null> {
  try {
    await openTeamMachineLocalStore()
    const [draftRows, metaRow, recentRows] = await Promise.all([
      teamMachineLocalStore.run(localQuery.library_draft),
      teamMachineLocalStore.run(localQuery.library_meta.where('id', LIBRARY_META_ID).one()),
      teamMachineLocalStore.run(localQuery.recent_message),
    ])
    const drafts: LibraryDraft[] = draftRows.map((row) => ({
      id: row.id,
      ...(row.composer_session_id ? { composerSessionId: row.composer_session_id } : {}),
      seq: row.seq,
      slug: row.slug,
      body: row.body,
      updatedAt: row.updated_at,
    }))
    const recentMessages: RecentMessage[] = recentRows.map((row) => ({
      id: row.id,
      body: row.body,
      sentAt: row.sent_at,
      ...(row.session_slug ? { sessionSlug: row.session_slug } : {}),
    }))
    return {
      drafts,
      seqCounter: metaRow?.seq_counter ?? 0,
      recentMessages,
    }
  } catch {
    return null
  }
}

export function persistDraftLibraryDelta(
  delta: DraftLibraryDelta,
): Promise<DraftLibraryCommitResult | null> {
  const next = persistQueue.then(async (): Promise<DraftLibraryCommitResult | null> => {
    try {
      const newDraftSet = new Set(delta.newDraftIds)
      const deletedDraftSet = new Set(delta.deletedDraftIds)
      const deletedRecentSet = new Set(delta.deletedRecentIds)

      return await runLocalTransaction(async (tx) => {
        const [existingDrafts, existingMeta, existingRecent] = await Promise.all([
          tx.run(localQuery.library_draft),
          tx.run(localQuery.library_meta.where('id', LIBRARY_META_ID).one()),
          tx.run(localQuery.recent_message),
        ])

        const existingById = new Map(existingDrafts.map((d) => [d.id, d]))
        let diskMaxSeq = existingMeta?.seq_counter ?? 0
        const usedSeqs = new Set<number>()
        for (const existing of existingDrafts) {
          diskMaxSeq = Math.max(diskMaxSeq, existing.seq)
          if (!deletedDraftSet.has(existing.id)) {
            usedSeqs.add(existing.seq)
          }
        }

        for (const id of deletedDraftSet) {
          if (existingById.has(id)) {
            await tx.mutate.library_draft.delete({ id })
          }
        }

        const reassignedSeqs: Record<string, number> = {}
        for (const draft of delta.upserts) {
          let effectiveSeq = draft.seq
          const alreadyOnDisk = existingById.get(draft.id)
          if (alreadyOnDisk) {
            // Existing row keeps its persisted sequence number even if another tab
            // renumbered or bumped the counter in between.
            effectiveSeq = alreadyOnDisk.seq
          } else if (
            newDraftSet.has(draft.id) &&
            (usedSeqs.has(draft.seq) || draft.seq <= diskMaxSeq)
          ) {
            diskMaxSeq += 1
            effectiveSeq = diskMaxSeq
            reassignedSeqs[draft.id] = effectiveSeq
          } else {
            diskMaxSeq = Math.max(diskMaxSeq, effectiveSeq)
          }
          usedSeqs.add(effectiveSeq)
          await tx.mutate.library_draft.upsert({
            id: draft.id,
            composer_session_id: draft.composerSessionId ?? null,
            seq: effectiveSeq,
            slug: draft.slug,
            body: draft.body,
            updated_at: draft.updatedAt,
          })
        }

        const nextSeqCounter = Math.max(diskMaxSeq, delta.seqCounter)
        await tx.mutate.library_meta.upsert({
          id: LIBRARY_META_ID,
          seq_counter: nextSeqCounter,
        })

        // Merge recent messages across tabs by id, applying explicit removals and
        // retaining only the newest cap.
        const mergedRecent = new Map<string, RecentMessage>()
        for (const row of existingRecent) {
          if (deletedRecentSet.has(row.id)) continue
          mergedRecent.set(row.id, { id: row.id, body: row.body, sentAt: row.sent_at, ...(row.session_slug ? { sessionSlug: row.session_slug } : {}) })
        }
        for (const message of delta.recentUpserts) {
          mergedRecent.set(message.id, message)
        }
        const keptRecent = [...mergedRecent.values()]
          .sort((a, b) => b.sentAt - a.sentAt)
          .slice(0, MAX_RECENT_MESSAGES)
        const keptRecentIds = new Set(keptRecent.map((m) => m.id))
        for (const existing of existingRecent) {
          if (!keptRecentIds.has(existing.id)) {
            await tx.mutate.recent_message.delete({ id: existing.id })
          }
        }
        for (const message of keptRecent) {
          await tx.mutate.recent_message.upsert({
            id: message.id,
            body: message.body,
            sent_at: message.sentAt,
            session_slug: message.sessionSlug ?? null,
          })
        }

        return { seqCounter: nextSeqCounter, reassignedSeqs }
      })
    } catch {
      // best-effort write-through; caller re-queues pending deltas for retry.
      return null
    }
  })
  persistQueue = next.catch(() => {})
  return next
}

export async function persistDraftLibrary(library: PersistedDraftLibrary): Promise<void> {
  await persistDraftLibraryDelta({
    upserts: library.drafts,
    newDraftIds: library.drafts.map((d) => d.id),
    deletedDraftIds: [],
    seqCounter: library.seqCounter,
    recentUpserts: library.recentMessages ?? [],
    deletedRecentIds: [],
  })
}
