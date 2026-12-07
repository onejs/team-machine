import {
  localQuery,
  openTeamMachineLocalStore,
  runLocalTransaction,
  teamMachineLocalStore,
} from '~/features/tm/localData'
import type { ReadonlyJSONValue } from 'limesync/zero'
import type { Attachment } from './composerModel'
import type { ComposerDraft, PersistedComposerDrafts } from './composerDrafts'

// Durable per-session draft persistence backed by the shared `composer_draft`
// local table in Team Machine's LocalDataStore (one shared SQLite database on
// native, isolated IndexedDB on web). All IO is best-effort so a storage error
// never breaks composing.

// resolves to the drafts map on success ({} when there are genuinely none), or null
// when the read FAILED (e.g. a transient init error at startup). The null vs {}
// distinction lets hydration retry a failure instead of permanently skipping restore.
export async function loadPersistedComposerDrafts(): Promise<PersistedComposerDrafts | null> {
  try {
    await openTeamMachineLocalStore()
    const rows = await teamMachineLocalStore.run(localQuery.composer_draft)
    const out: PersistedComposerDrafts = {}
    for (const row of rows) {
      const attachments = Array.isArray(row.attachments)
        ? (row.attachments as unknown as Attachment[])
        : []
      out[row.session_id] = {
        draft: row.draft,
        attachments,
        dictatedViaVoice: row.dictated_via_voice,
        ...(row.library_draft_id ? { libraryDraftId: row.library_draft_id } : {}),
      }
    }
    return out
  } catch {
    return null
  }
}

export async function persistComposerDraft(
  sessionId: string,
  draft: ComposerDraft,
): Promise<void> {
  try {
    await runLocalTransaction(async (tx) => {
      await tx.mutate.composer_draft.upsert({
        session_id: sessionId,
        draft: draft.draft,
        attachments: draft.attachments as unknown as readonly ReadonlyJSONValue[],
        dictated_via_voice: Boolean(draft.dictatedViaVoice),
        library_draft_id: draft.libraryDraftId ?? null,
        updated_at: Date.now(),
      })
    })
  } catch {
    // best-effort write-through; worst case the draft isn't restored after a kill.
  }
}

export async function removePersistedComposerDraft(sessionId: string): Promise<void> {
  try {
    await runLocalTransaction(async (tx) => {
      await tx.mutate.composer_draft.delete({ session_id: sessionId })
    })
  } catch {
    // best-effort; a lingering row is overwritten or cleared on the next stash.
  }
}

// "Clear local cache" also wipes drafts: a draft restored into a composer that
// never finishes loading is otherwise un-deletable.
export async function clearAllPersistedComposerDrafts(): Promise<void> {
  try {
    await runLocalTransaction(async (tx) => {
      const rows = await tx.run(localQuery.composer_draft)
      for (const row of rows) {
        await tx.mutate.composer_draft.delete({ session_id: row.session_id })
      }
    })
  } catch {
    // best-effort, like every other call in this file.
  }
}
