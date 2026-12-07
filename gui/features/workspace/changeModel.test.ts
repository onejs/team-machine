import type { TeamMachineClient, ApiChangeSet } from '../tm/api'
import type { MachineRow, WorktreeRow } from '../tm/zeroSchema'
import { fakeMachine } from '../tm/testRows'
import { EMPTY_DIRTY, loadChangedFilesByTree, patchToLines } from './changeModel'

let cases = 0
function assert(condition: unknown, message: string) {
  cases++
  if (!condition) {
    console.error(`CHANGE_MODEL_FAIL ${message}`)
    process.exit(1)
  }
}

const selfMachine: MachineRow = fakeMachine('self', { label: 'Self' })
const remoteMachine: MachineRow = fakeMachine('remote', { label: 'Remote', role: 'peer' })

function worktree(id: string, machine_id = 'self'): WorktreeRow {
  return {
    worktree_id: id,
    project_id: 'project',
    machine_id,
    kind: 'worktree',
    state: 'active',
    path: `/tmp/${id}`,
    git_root: '/tmp/repo',
    branch: 'main',
    target_branch: null,
    head: null,
    hidden: false,
    worktree_deleted: false,
    created_at_ms: 0,
    last_active_ms: 0,
    managed: false,
    locked_by: null,
    last_owner_session_id: null,
    remove_after_ms: null,
  }
}

function diff(id: string): ApiChangeSet {
  return {
    session_id: id,
    scope: 'working_tree',
    files: [
      {
        path: 'src/app.ts',
        status: 'modified',
        additions: 2,
        deletions: 1,
        patch: '@@ -1 +1 @@\n-old\n+new',
        source_activity_ids: [],
        confidence: 'exact',
      },
    ],
  }
}

const calls: string[] = []
const client = {
  worktreeDiff(id: string) {
    calls.push(id)
    return Promise.resolve(diff(id))
  },
} as unknown as TeamMachineClient

const unknownLocal = { ...worktree('unknown-local'), dirty: EMPTY_DIRTY }
const cleanLocal = {
  ...worktree('clean-local'),
  dirty: { ...EMPTY_DIRTY, scanned: true },
}
const dirtyLocal = {
  ...worktree('dirty-local'),
  dirty: { ...EMPTY_DIRTY, scanned: true, total: 1, modified: 1 },
}
const remote = { ...worktree('remote-tree', 'remote'), dirty: EMPTY_DIRTY }

const result = await loadChangedFilesByTree(
  client,
  [unknownLocal, cleanLocal, dirtyLocal, remote],
  [selfMachine, remoteMachine],
)

assert(calls.join(',') === 'unknown-local,dirty-local', `unexpected diff calls: ${calls.join(',')}`)
assert(result['unknown-local']?.loaded === true, 'unknown local loaded')
assert(result['unknown-local']?.files.length === 1, 'unknown local fetched files')
assert(result['clean-local']?.loaded === true, 'known clean local loaded')
assert(result['clean-local']?.files.length === 0, 'known clean local skipped')
assert(result['dirty-local']?.files[0]?.diff[0]?.kind === 'hunk', 'dirty local parsed patch')
assert(result['remote-tree']?.loaded === true, 'remote loaded')
assert(result['remote-tree']?.files.length === 0, 'remote skipped')

assert(patchToLines('').length === 0, 'empty patch has no diff rows')

const tripleMarker = patchToLines('--- a/style.css\n+++ b/style.css\n@@ -1,2 +1,2 @@\n---token: 1px;\n+++count')
assert(tripleMarker[0]?.kind === 'ctx', 'file header --- stays ctx before hunk')
assert(tripleMarker[1]?.kind === 'ctx', 'file header +++ stays ctx before hunk')
assert(tripleMarker[3]?.kind === 'del' && tripleMarker[3]?.text === '--token: 1px;', 'hunk del starting with -- stays del')
assert(tripleMarker[4]?.kind === 'add' && tripleMarker[4]?.text === '++count', 'hunk add starting with ++ stays add')

console.log(`CHANGE_MODEL_PASS cases=${cases}`)
