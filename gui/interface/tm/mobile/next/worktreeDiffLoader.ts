import { TeamMachineClient, type ApiChangeSet } from '~/features/tm/api'
import { changeSetToFiles } from '~/features/workspace/changeModel'
import type { ChangedFile, TeamMachineConnection } from '~/features/tm/types'

// one patched request covers a small change set; past these bounds each row
// asks for its own file, a few at a time, so a huge diff never lands at once.
const BATCH_FILE_LIMIT = 40
const BATCH_LINE_LIMIT = 6000
const FILE_CONCURRENCY = 3
const CACHE_LIMIT = 400

type Scope = 'working_tree' | 'target'

const cache = new Map<string, ChangedFile>()

export const fileSignature = (file: ChangedFile) =>
  `${file.path}:${file.status}:${file.additions}:${file.deletions}:${file.patch !== undefined}`

export function batchesChangeSet(files: readonly ChangedFile[]) {
  const lines = files.reduce((total, file) => total + file.additions + file.deletions, 0)
  return files.length <= BATCH_FILE_LIMIT && lines <= BATCH_LINE_LIMIT
}

function remember(key: string, file: ChangedFile) {
  cache.delete(key)
  cache.set(key, file)
  if (cache.size > CACHE_LIMIT) cache.delete(cache.keys().next().value!)
}

function requestChangeSet(
  connection: TeamMachineConnection,
  worktreeId: string,
  scope: Scope,
  path: string | undefined,
  signal: AbortSignal,
): Promise<ApiChangeSet> {
  return new TeamMachineClient({ baseUrl: connection.url, token: connection.token, pin: connection.pin })
    .worktreeDiff(worktreeId, scope, { signal }, path === undefined ? {} : { path })
}

export type WorktreeDiffLoader = {
  cached(file: ChangedFile): ChangedFile | undefined
  load(file: ChangedFile, signal: AbortSignal): Promise<ChangedFile | null>
  dispose(): void
}

// the last patch of each path outlives the sheet so a revisit paints at once;
// each loader still asks once per file, so what it paints is replaced by fresh content.
export function createWorktreeDiffLoader(options: {
  connection: TeamMachineConnection
  worktreeId: string
  scope: Scope
  batched: boolean
  concurrency?: number
}): WorktreeDiffLoader {
  const { connection, worktreeId, scope, batched, concurrency = FILE_CONCURRENCY } = options
  const maxConcurrency = Math.max(1, concurrency)
  const keyFor = (file: ChangedFile) => `${worktreeId}:${scope}:${file.path}`
  const lifetime = new AbortController()
  let batch: Promise<Map<string, ChangedFile>> | null = null
  let running = 0
  const queue: Array<() => void> = []

  const loadBatch = () => {
    batch ??= requestChangeSet(connection, worktreeId, scope, undefined, lifetime.signal).then((result) => {
      const byPath = new Map<string, ChangedFile>()
      for (const entry of changeSetToFiles(result)) {
        byPath.set(entry.path, entry)
        remember(keyFor(entry), entry)
      }
      return byPath
    })
    return batch
  }

  const loadOne = (file: ChangedFile, signal: AbortSignal) =>
    new Promise<ChangedFile | null>((resolve, reject) => {
      const start = () => {
        if (signal.aborted) {
          next()
          return reject(signal.reason)
        }
        running++
        requestChangeSet(connection, worktreeId, scope, file.path, signal)
          // match by exact path so a daemon that ignores ?path= never shows another file.
          .then((result) => {
            const entry = changeSetToFiles(result).find((candidate) => candidate.path === file.path) ?? null
            if (entry) remember(keyFor(file), entry)
            resolve(entry)
          }, reject)
          .finally(() => {
            running--
            next()
          })
      }
      if (running < maxConcurrency) start()
      else queue.push(start)
    })

  const next = () => {
    while (running < maxConcurrency && queue.length) queue.shift()!()
  }

  return {
    cached: (file) => cache.get(keyFor(file)),
    async load(file, signal) {
      if (!batched) return loadOne(file, signal)
      const byPath = await loadBatch()
      return byPath.get(file.path) ?? null
    },
    dispose: () => lifetime.abort(),
  }
}
