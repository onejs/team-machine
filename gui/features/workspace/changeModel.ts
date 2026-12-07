import type { ApiChangeSet } from '../tm/api'
import type { MachineRow, WorktreeRow } from '../tm/zeroSchema'
import type { ChangedFile, DiffLine, FileStatus } from '../tm/types'

export type ChangedFilesUpdate = Record<string, { files: ChangedFile[]; loaded: boolean }>

// git-status/dirty is the on-demand big-data lane (never replicated) — the Zero
// worktree row carries identity only. This placeholder keeps the tree from
// claiming a clean working copy; loadChangedFilesByTree fetches real counts.
export const EMPTY_DIRTY = {
  scanned: false,
  total: 0,
  modified: 0,
  deleted: 0,
  renamed: 0,
  untracked: 0,
  conflicted: 0,
} as const

type DirtySummary = {
  scanned: boolean
  total: number
  modified: number
  deleted: number
  renamed: number
  untracked: number
  conflicted: number
}

type WorktreeDiffSeed = Pick<WorktreeRow, 'worktree_id' | 'machine_id'> & {
  dirty: DirtySummary
}
type MachineIdentity = Pick<MachineRow, 'machine_id' | 'role'>

export async function loadChangedFilesByTree(
  client: {
    worktreeDiff(
      id: string,
      scope?: 'working_tree' | 'target',
      request?: RequestInit,
    ): Promise<ApiChangeSet>
  },
  worktrees: readonly WorktreeDiffSeed[],
  machines: readonly MachineIdentity[] = [],
  request: RequestInit = {}
) {
  return Object.fromEntries(
    await Promise.all(
      worktrees.map(async (worktree) => {
        if (isRemoteMachineId(worktree.machine_id, machines)) {
          return [worktree.worktree_id, { files: [], loaded: true }]
        }
        const shouldFetch = !worktree.dirty.scanned || worktree.dirty.total > 0
        return [
          worktree.worktree_id,
          shouldFetch
            ? await client
                .worktreeDiff(worktree.worktree_id, 'working_tree', request)
                .then((diff) => ({ files: changeSetToFiles(diff), loaded: true }))
                .catch(() => ({ files: [], loaded: false }))
            : { files: [], loaded: true },
        ]
      })
    )
  ) as ChangedFilesUpdate
}

export function isRemoteMachineId(
  machineId: string | null | undefined,
  machines: readonly MachineIdentity[]
) {
  if (!machineId) return false
  const machine = machines.find((candidate) => candidate.machine_id === machineId)
  if (machine) return machine.role !== 'self'
  const self = machines.find((candidate) => candidate.role === 'self')?.machine_id
  return !!self && machineId !== self
}

export function changeSetToFiles(diff: ApiChangeSet): ChangedFile[] {
  return changeSetFilesToFiles(diff.files)
}

export function changeSetFilesToFiles(files: readonly ApiChangeSet['files'][number][], patchOnly = false): ChangedFile[] {
  return files.map((file) => ({
    path: file.path,
    status: file.status as FileStatus,
    additions: Number(file.additions || 0),
    deletions: Number(file.deletions || 0),
    diff: patchOnly ? [] : patchToLines(file.patch || ''),
    patch: file.patch || undefined,
  }))
}

export function patchToLines(patch: string): DiffLine[] {
  if (!patch.trim()) return []
  // text must be PREFIX-FREE: kind already encodes add/del/ctx. Only skip file
  // headers (--- / +++) before a hunk starts; inside a hunk, lines like
  // `---comment` (del `--comment`) or `+++count` (add `++count`) are real edits.
  let inHunk = false
  return patch.split('\n').map((line) => {
    if (line.startsWith('@@')) {
      inHunk = true
      return { kind: 'hunk', text: line }
    }
    if (line.startsWith('+') && (inHunk || !line.startsWith('+++'))) return { kind: 'add', text: line.slice(1) }
    if (line.startsWith('-') && (inHunk || !line.startsWith('---'))) return { kind: 'del', text: line.slice(1) }
    // context lines carry a single leading space in unified diffs; drop it too.
    return { kind: 'ctx', text: line.startsWith(' ') ? line.slice(1) : line }
  })
}
