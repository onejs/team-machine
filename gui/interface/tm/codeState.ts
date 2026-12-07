import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { TeamMachineClient, type ApiWorktreeGitOverview } from '~/features/tm/api'
import { cloudConnectionMode, fetchActiveCloudWorktreeJSON } from '~/features/tm/cloud/cloudConnectionRuntime'
import { projectGitOverviews } from '~/features/tm/data/project/queries'
import { useFixtureRows } from '~/features/tm/conformanceScenarioContext'
import { useTeamMachineConnectionValue } from '~/features/tm/store'
import type { TeamMachineConnection } from '~/features/tm/types'
import { useQuery } from '~/features/tm/zeroClient'
import type { ProjectGitOverviewRow, ProjectRow, WorktreeRow } from '~/features/tm/zeroSchema'
import { fetchCommitDiff } from '~/features/workspace/commitDiff'
import { useHeldValue } from './mobile/useStableMenuActions'
import { uiState } from './uiState'

// the code tab's state and reads, shared by the iOS code screens and the web
// and macOS code tab: the picked repository, copy and mode hold across
// launches, and the last read of each folder, file and commit shows at once
// while the next read replaces it.

export type Read<T> = { status: 'loading' } | { status: 'ready'; value: T } | { status: 'error'; message: string }
export type CodeRepository = { id: string; name: string; copies: WorktreeRow[] }

export type CodeSelection =
  | { kind: 'file'; path: string }
  | { kind: 'commit'; sha: string }
  | { kind: 'change'; path: string }
  | null

const isText = (stored: unknown): stored is string => typeof stored === 'string'
const isCodeSelection = (stored: unknown): stored is CodeSelection => {
  if (stored === null) return true
  if (!stored || typeof stored !== 'object') return false
  const candidate = stored as { kind?: unknown; path?: unknown; sha?: unknown }
  if (candidate.kind === 'commit') return typeof candidate.sha === 'string'
  if (candidate.kind === 'file' || candidate.kind === 'change') return typeof candidate.path === 'string'
  return false
}
export const codeRepository = uiState<string>('codeRepository', '', isText)
export const codeSource = uiState<string>('codeSource', '', isText)
export const codeMode = uiState<string>('codeMode', 'commits', (stored): stored is string =>
  stored === 'commits' || stored === 'files',
)
export const codeFolder = uiState<string>('codeFolder', '', isText)
export const codeSelection = uiState<CodeSelection>('codeSelection', null, isCodeSelection)
// named hooks: a bare `state.use()` gets memoized into a plain value and skips later renders.
export const useCodeRepository = () => codeRepository.use()
export const useCodeSource = () => codeSource.use()
export const useCodeMode = () => codeMode.use()
export const useCodeFolder = () => codeFolder.use()
export const useCodeSelection = () => codeSelection.use()


function useClient({ url, token, pin }: TeamMachineConnection) {
  return useMemo(
    () => new TeamMachineClient({ baseUrl: url, token, pin }),
    [url, token, pin],
  )
}

const READ_CACHE_LIMIT = 64
const DIFF_CACHE_LIMIT = 32
const readCache = new Map<string, unknown>()
type CommitDiff = Awaited<ReturnType<typeof fetchCommitDiff>>
const diffCache = new Map<string, CommitDiff>()

function rememberBounded<T>(cache: Map<string, T>, key: string, value: T, limit: number) {
  cache.delete(key)
  cache.set(key, value)
  if (cache.size > limit) {
    const oldest = cache.keys().next().value
    if (oldest !== undefined) cache.delete(oldest)
  }
}

export function useWorkspaceRead<T>(key: string | undefined, load: (client: TeamMachineClient) => Promise<T>): Read<T> {
  const client = useClient(useTeamMachineConnectionValue())
  const [state, setState] = useState<{ key: string } & Read<T> | null>(null)
  useEffect(() => {
    if (!key) return
    let current = true
    load(client).then(
      (value) => {
        rememberBounded(readCache, key, value, READ_CACHE_LIMIT)
        if (current) setState({ key, status: 'ready', value })
      },
      (error: unknown) => {
        if (!current || readCache.has(key)) return
        const message = error instanceof Error ? error.message : 'Read failed'
        setState({ key, status: 'error', message })
      },
    )
    return () => {
      current = false
    }
    // the key names the project and the path, which is everything load reads.
  }, [client, key])
  if (!key) return { status: 'loading' }
  if (state?.key === key) return state
  if (readCache.has(key)) return { status: 'ready', value: readCache.get(key) as T }
  return { status: 'loading' }
}

export type DiffState =
  | { status: 'idle' }
  | { status: 'loading' }
  | { status: 'ready'; diff: CommitDiff }
  | { status: 'error'; message: string }

export function useCommitDiff(sha: string | undefined, projectId: string | undefined, patchOnly = false): DiffState {
  const client = useClient(useTeamMachineConnectionValue())
  const key = sha ? `${projectId ?? ''}:${sha}:${patchOnly}` : undefined
  const [state, setState] = useState<{ key: string; value: DiffState } | null>(null)
  useEffect(() => {
    if (!sha || !key) return
    let current = true
    fetchCommitDiff(client, sha, projectId, patchOnly).then(
      (diff) => {
        rememberBounded(diffCache, key, diff, DIFF_CACHE_LIMIT)
        if (current) setState({ key, value: { status: 'ready', diff } })
      },
      (error: unknown) => {
        if (!current || diffCache.has(key)) return
        const message = error instanceof Error ? error.message : 'Could not load this commit'
        setState({ key, value: { status: 'error', message } })
      },
    )
    return () => {
      current = false
    }
  }, [client, key, patchOnly, projectId, sha])
  if (!key) return { status: 'idle' }
  if (state?.key === key) return state.value
  const cached = diffCache.get(key)
  if (cached) return { status: 'ready', diff: cached }
  return { status: 'loading' }
}

// root commit joins copies of one repository across machines. project id would
// split those copies, and the name would merge unrelated repositories.
export function groupCodeRepositories(
  projects: readonly ProjectRow[],
  worktrees: readonly WorktreeRow[],
  machines: readonly { machine_id: string; online: boolean; role: string }[],
): CodeRepository[] {
  const projectById = new Map(projects.map((row) => [row.project_id, row]))
  const online = new Set(machines.filter((row) => row.online).map((row) => row.machine_id))
  const self = machines.find((row) => row.role === 'self')?.machine_id
  const grouped = new Map<string, CodeRepository>()
  for (const row of worktrees) {
    if (row.kind !== 'primary' || row.worktree_deleted || row.hidden) continue
    const project = projectById.get(row.project_id)
    const id = project?.root_commit || row.project_id
    const existing = grouped.get(id)
    if (existing) existing.copies.push(row)
    else grouped.set(id, { id, name: project?.name ?? row.project_id, copies: [row] })
  }
  for (const repo of grouped.values()) {
    repo.copies.sort(
      (a, b) =>
        Number(b.machine_id === self) - Number(a.machine_id === self) ||
        Number(online.has(b.machine_id ?? '')) - Number(online.has(a.machine_id ?? '')) ||
        b.last_active_ms - a.last_active_ms,
    )
  }
  return [...grouped.values()].sort(
    (a, b) => b.copies[0].last_active_ms - a.copies[0].last_active_ms || a.name.localeCompare(b.name),
  )
}

export function fixtureOverview(now: number): ApiWorktreeGitOverview {
  return {
    branch: 'main',
    head: '0123456789abcdef',
    dirty: { scanned: true, total: 0, modified: 0, deleted: 0, renamed: 0, untracked: 0, conflicted: 0 },
    additions: 0,
    deletions: 0,
    commits: [
      {
        sha: '0123456789abcdef',
        short_sha: '0123456',
        subject: 'Improve the session list',
        author: 'Alex',
        authored_at_ms: now - 172_800_000,
        committed_at_ms: now - 172_800_000,
        landed_at_ms: now - 3_600_000,
      },
      {
        sha: 'fedcba9876543210',
        short_sha: 'fedcba9',
        subject: 'Add the project picker',
        author: 'Sam',
        authored_at_ms: now - 86_400_000,
        committed_at_ms: now - 86_400_000,
        landed_at_ms: now - 86_400_000,
      },
    ],
  }
}

export function sourceLabel(row: WorktreeRow, names: Map<string, string>) {
  return names.get(row.machine_id ?? '') ?? 'This machine'
}

const ZERO_DIRTY_UNAVAILABLE = {
  scanned: false,
  total: 0,
  modified: 0,
  deleted: 0,
  renamed: 0,
  untracked: 0,
  conflicted: 0,
}

function rowToOverview(row: ProjectGitOverviewRow): ApiWorktreeGitOverview {
  return {
    remote: { name: 'origin', checked_at_ms: row.checked_at_ms },
    branch: row.branch,
    head: row.head,
    dirty: ZERO_DIRTY_UNAVAILABLE,
    additions: 0,
    deletions: 0,
    commits: row.commits,
    pace: row.pace,
  }
}

export function useRepoGitOverview({
  repository,
  primary,
  active,
  warm = false,
  fixtureNowMs,
  connection,
  limit,
}: {
  repository: CodeRepository | undefined
  primary: WorktreeRow | undefined
  active: boolean
  warm?: boolean
  fixtureNowMs?: number
  connection: TeamMachineConnection
  limit: number
}) {
  const client = useClient(connection)
  const fixtureRows = useFixtureRows()
  const observe = active || warm
  const [queryRows, result] = useQuery(projectGitOverviews, undefined, { enabled: observe && !fixtureRows })
  const held = useHeldValue(
    (previous: { client: TeamMachineClient; rows: typeof queryRows } | undefined) =>
      previous?.client === client && result.type !== 'complete' && !queryRows.length
        ? previous
        : { client, rows: queryRows },
    [client, queryRows, result.type],
  )
  const rows = fixtureRows?.projectGitOverviews ?? held.rows
  const zeroOverview = useMemo(() => {
    if (!repository && !primary) return undefined
    let best: ProjectGitOverviewRow | undefined
    for (const row of rows ?? []) {
      const matchesRepo = !!repository && row.repo_id === repository.id
      const matchesProject = !!primary && row.project_id === primary.project_id
      if (!matchesRepo && !matchesProject) continue
      if (
        !best ||
        row.checked_at_ms > best.checked_at_ms ||
        (row.checked_at_ms === best.checked_at_ms && matchesProject)
      ) {
        best = row
      }
    }
    return best ? rowToOverview(best) : undefined
  }, [primary, repository, rows])

  const worktreeId = primary?.worktree_id
  const live = connection.status === 'live'
  const pending = useRef<AbortController | undefined>(undefined)
  const [manual, setManual] = useState<{ client: TeamMachineClient; worktreeId: string; loading: boolean; error?: string }>()
  useEffect(() => {
    setManual(undefined)
    return () => {
      pending.current?.abort()
      pending.current = undefined
    }
  }, [active, client, live, worktreeId])

  const refresh = useCallback(() => {
    if (!active || !live || !worktreeId || fixtureRows || pending.current) return
    const controller = new AbortController()
    const { signal } = controller
    pending.current = controller
    setManual({ client, worktreeId, loading: true })
    // the explicit refresh computes history on the owner and publishes the Zero row.
    const request = cloudConnectionMode() === 'edge'
      ? fetchActiveCloudWorktreeJSON<ApiWorktreeGitOverview>({
          worktreeID: worktreeId,
          path: `/api/worktrees/${encodeURIComponent(worktreeId)}/git`,
          query: `?limit=${limit}&remote=true`,
          signal,
        })
      : client.worktreeGit(worktreeId, limit, { signal }, true)
    void request.then(
      (value) => value.remote ? undefined : 'Update the connected machine to read remote repository history.',
      (error: unknown) => error instanceof Error ? error.message : 'Git status is unavailable',
    ).then((error) => {
      if (signal.aborted) return
      pending.current = undefined
      setManual({ client, worktreeId, loading: false, error })
    })
  }, [active, client, fixtureRows, limit, live, worktreeId])

  return useMemo(() => {
    if (fixtureNowMs !== undefined) {
      return {
        rows,
        overview: fixtureOverview(fixtureNowMs),
        ready: true,
        loading: false,
        error: null as string | null,
        refresh,
      }
    }
    const current = manual?.client === client && manual.worktreeId === worktreeId ? manual : undefined
    return {
      rows,
      overview: zeroOverview,
      ready: !!fixtureRows || !!zeroOverview || result.type !== 'unknown',
      loading: !!current?.loading || (active && live && !!worktreeId && !zeroOverview && result.type === 'unknown'),
      error: current?.error ?? (result.type === 'error' ? result.error.message : null),
      refresh,
    }
  }, [active, client, fixtureNowMs, fixtureRows, live, manual, refresh, result, rows, worktreeId, zeroOverview])
}
