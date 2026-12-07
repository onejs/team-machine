import { useEffect, useMemo, useState } from 'react'
import { useTeamMachineConnectionValue, useTeamMachineProjectWorktreeRows, useTeamMachineRosterSession, useTeamMachineSessionGitChanges } from '~/features/tm/store'
import { toolChip } from '~/features/tm/activityGroup'
import type { ChangedFile, ShareItem, TeamMachineConnection } from '~/features/tm/types'
import { changeSetFilesToFiles } from '~/features/workspace/changeModel'
import { fetchWorkspaceSource } from '~/features/workspace/workspaceFiles'
import { useWorkspaceRead } from '../codeState'
import { hasFileDiff } from '../diffPatch'
import { markdownToPlainText } from '../markdownText'
import { isImagePath, isMarkdownPath } from '../shareMedia'
import { fileDiffPreviewPlaceholder, type FileBurstEntry } from './sessionFeedModel'
import { batchesChangeSet, createWorktreeDiffLoader, type WorktreeDiffLoader } from './next/worktreeDiffLoader'

const PREVIEW_FETCH_CONCURRENCY = 2
const FAILED_PATH_TTL_MS = 30_000
const SHARED_LOADER_TTL_MS = 10_000
const GIT_ACTIVITY_REFRESH_THROTTLE_MS = 4_000
const PREVIEW_FETCH_DEBOUNCE_MS = 150
const PREVIEW_LINES = 8

const failedDiffPaths = new Map<string, number>()
const sharedLoaders = new Map<string, { loader: WorktreeDiffLoader; createdAt: number }>()
const lastGitActivityRefresh = new Map<string, number>()

function acquireSharedWorktreeDiffLoader(
  connection: TeamMachineConnection,
  worktreeId: string,
  batched: boolean,
): WorktreeDiffLoader {
  const key = `${worktreeId}:${connection.url}:${connection.token ?? ''}:${connection.pin ?? ''}:${batched ? 'b' : 's'}`
  const now = Date.now()
  const existing = sharedLoaders.get(key)
  if (existing && now - existing.createdAt < SHARED_LOADER_TTL_MS) {
    return existing.loader
  }
  const loader = createWorktreeDiffLoader({
    connection,
    worktreeId,
    scope: 'working_tree',
    batched,
    concurrency: PREVIEW_FETCH_CONCURRENCY,
  })
  sharedLoaders.set(key, { loader, createdAt: now })
  if (sharedLoaders.size > 32) {
    const oldestKey = sharedLoaders.keys().next().value
    if (oldestKey) sharedLoaders.delete(oldestKey)
  }
  return loader
}

export function shouldThrottleGitActivityRefresh(sessionId: string): boolean {
  const now = Date.now()
  const last = lastGitActivityRefresh.get(sessionId) ?? 0
  if (now - last < GIT_ACTIVITY_REFRESH_THROTTLE_MS) return true
  lastGitActivityRefresh.set(sessionId, now)
  return false
}

function workspaceRelativePath(filePath: string, root: string | undefined): string | undefined {
  const prefix = root?.replace(/\/+$/, '')
  const path = filePath.startsWith('/')
    ? prefix && filePath.startsWith(`${prefix}/`) ? filePath.slice(prefix.length + 1) : undefined
    : filePath
  if (!path || path.split('/').includes('..')) return undefined
  return path.split('/').filter((part) => part && part !== '.').join('/') || undefined
}

function firstRelativePath(filePath: string, roots: readonly (string | null | undefined)[]): string | undefined {
  for (const root of roots) {
    if (!root) continue
    const rel = workspaceRelativePath(filePath, root)
    if (rel) return rel
  }
  return undefined
}

function resolveSessionFileTarget(
  filePath: string | undefined,
  session: ReturnType<typeof useTeamMachineRosterSession>,
  worktreeRows: ReturnType<typeof useTeamMachineProjectWorktreeRows>['worktreeRows'],
  projectRows: ReturnType<typeof useTeamMachineProjectWorktreeRows>['projectRows'],
) {
  const sessionWorktree = worktreeRows.find((row) => row.worktree_id === session?.worktree_id)
  const sessionWorktreeId = sessionWorktree?.worktree_deleted ? undefined : session?.worktree_id ?? undefined
  const sessionProjectId = sessionWorktree?.project_id ?? session?.project_id ?? undefined
  const sessionProject = projectRows.find((row) => row.project_id === sessionProjectId)
  if (!filePath) {
    return { projectId: sessionProjectId, worktreeId: sessionWorktreeId, worktree: sessionWorktree, relativePath: undefined }
  }

  // 1. try the session's own worktree, cwd, and project roots first.
  const ownRel = firstRelativePath(filePath, [
    sessionWorktree?.git_root,
    sessionWorktree?.path,
    session?.cwd,
    sessionProject?.git_root,
    sessionProject?.cwd,
  ])
  if (ownRel) {
    return { projectId: sessionProjectId, worktreeId: sessionWorktreeId, worktree: sessionWorktree, relativePath: ownRel }
  }

  // 2. absolute paths outside the session's own repo (cross-repo reads or retired
  // worktree paths): match the longest known worktree or project root.
  if (filePath.startsWith('/')) {
    let bestLen = -1
    let best: { projectId: string; worktreeId?: string; worktree?: typeof sessionWorktree; relativePath: string } | undefined
    for (const wt of worktreeRows) {
      for (const root of [wt.git_root, wt.path]) {
        if (!root) continue
        const prefix = root.replace(/\/+$/, '')
        if (prefix.length <= bestLen) continue
        const rel = workspaceRelativePath(filePath, prefix)
        if (rel) {
          bestLen = prefix.length
          best = {
            projectId: wt.project_id,
            worktreeId: wt.worktree_deleted ? undefined : wt.worktree_id,
            worktree: wt,
            relativePath: rel,
          }
        }
      }
    }
    for (const proj of projectRows) {
      for (const root of [proj.git_root, proj.cwd]) {
        if (!root) continue
        const prefix = root.replace(/\/+$/, '')
        if (prefix.length <= bestLen) continue
        const rel = workspaceRelativePath(filePath, prefix)
        if (rel) {
          bestLen = prefix.length
          best = { projectId: proj.project_id, worktreeId: undefined, worktree: undefined, relativePath: rel }
        }
      }
    }
    if (best) return best

    // 3. foreign-machine deleted worktree path (e.g. /home/ubuntu/.worktrees/repo-slug/foo/bar.ts):
    // recover the repo-relative path under the session's project.
    if (sessionProjectId) {
      const worktreeMatch = filePath.match(/\/\.worktrees\/[^/]+\/(.+)$/)
      if (worktreeMatch?.[1]) {
        const rel = workspaceRelativePath(worktreeMatch[1], undefined)
        if (rel) return { projectId: sessionProjectId, worktreeId: undefined, worktree: undefined, relativePath: rel }
      }
      const repoName = sessionProject?.name?.trim()
      if (repoName) {
        const marker = `/${repoName}/`
        const idx = filePath.indexOf(marker)
        if (idx >= 0) {
          const rel = workspaceRelativePath(filePath.slice(idx + marker.length), undefined)
          if (rel) return { projectId: sessionProjectId, worktreeId: undefined, worktree: undefined, relativePath: rel }
        }
      }
    }
  }

  return { projectId: sessionProjectId, worktreeId: sessionWorktreeId, worktree: sessionWorktree, relativePath: undefined }
}

// every changed file the session's diff surfaces know about: the open chat's
// context load first, then each contributor in the git activity.
function useSessionChangedFiles(sessionId?: string): ChangedFile[] {
  const changes = useTeamMachineSessionGitChanges()
  return useMemo(() => {
    if (!sessionId) return []
    const files = [...(changes.changedFilesBySession[sessionId] ?? [])]
    const seen = new Set(files.map((file) => file.path))
    const contributions = changes.sessionGitActivityBySession[sessionId]?.activity?.sessions ?? []
    for (const entry of contributions) {
      for (const file of changeSetFilesToFiles(entry.files)) {
        if (seen.has(file.path)) continue
        seen.add(file.path)
        files.push(file)
      }
    }
    return files
  }, [changes, sessionId])
}

// the session's git activity counts a file's lines without its patch, and
// may not list a file it has not attributed yet. the working-tree patch is
// fetched on demand by the file's path from its repo root, once per file,
// and shared through the loader's cache by every row and sheet that shows it.
export function useSessionFile(
  sessionId?: string,
  filePath?: string,
  options?: {
    skipDiff?: boolean
    skipSource?: boolean
    readOnly?: boolean
    preview?: boolean
  },
) {
  const session = useTeamMachineRosterSession(filePath ? sessionId : undefined)
  const { projectRows, worktreeRows } = useTeamMachineProjectWorktreeRows()
  const { projectId, worktreeId, worktree, relativePath } = resolveSessionFileTarget(filePath, session, worktreeRows, projectRows)
  const files = useSessionChangedFiles(sessionId)
  const activityFile = relativePath ? files.find((file) => file.path === relativePath) : undefined
  const connection = useTeamMachineConnectionValue()
  const { status: connStatus, url: connUrl, token: connToken, pin: connPin } = connection
  const [loaded, setLoaded] = useState<{ key: string; file: ChangedFile | null }>()
  const preview = options?.preview === true
  const image = !!filePath && isImagePath(filePath)
  const trackedFile = options?.readOnly ? undefined : activityFile
  const knownPlaceholder = filePath && (preview || image)
    ? fileDiffPreviewPlaceholder(filePath, trackedFile?.additions, trackedFile?.deletions)
    : undefined
  const canBatch = files.length > 0 && batchesChangeSet(files)
  const diffKey = !options?.readOnly && !options?.skipDiff && !knownPlaceholder && !hasFileDiff(trackedFile) && relativePath && worktreeId && connStatus === 'live'
    ? JSON.stringify([connUrl, worktreeId, relativePath, worktree?.head, trackedFile?.additions, trackedFile?.deletions])
    : undefined
  useEffect(() => {
    if (!diffKey || !relativePath || !worktreeId) return
    const failKey = diffKey
    const failedAt = failedDiffPaths.get(failKey)
    if (failedAt !== undefined && Date.now() - failedAt < FAILED_PATH_TTL_MS) {
      setLoaded({ key: diffKey, file: null })
      return
    }

    const wanted: ChangedFile = { path: relativePath, status: 'modified', additions: 0, deletions: 0, diff: [] }
    const conn: TeamMachineConnection = { status: connStatus, url: connUrl, token: connToken, pin: connPin }
    const loader = acquireSharedWorktreeDiffLoader(conn, worktreeId, canBatch)
    const controller = new AbortController()
    const finish = (result: ChangedFile | null) => {
      if (controller.signal.aborted) return
      if (result) failedDiffPaths.delete(failKey)
      else failedDiffPaths.set(failKey, Date.now())
      setLoaded({ key: diffKey, file: result })
    }
    const runFetch = () => {
      void loader.load(wanted, controller.signal).then(finish, () => finish(null))
    }
    const timer = preview ? setTimeout(runFetch, PREVIEW_FETCH_DEBOUNCE_MS) : undefined
    if (!preview) runFetch()
    return () => {
      clearTimeout(timer)
      controller.abort()
    }
  }, [canBatch, connPin, connStatus, connToken, connUrl, diffKey, preview, relativePath, worktreeId])

  const file = (loaded?.key === diffKey ? loaded?.file : undefined) ?? trackedFile
  const placeholder = knownPlaceholder ?? (preview && filePath && file
    ? fileDiffPreviewPlaceholder(filePath, file.additions, file.deletions)
    : undefined)
  const loadingDiff = !!diffKey && loaded?.key !== diffKey
  const sourceKey = !options?.skipSource && !placeholder && !loadingDiff && projectId && relativePath && connStatus === 'live'
    && !hasFileDiff(file)
    ? JSON.stringify(['session-file', projectId, worktreeId, worktree?.head, relativePath, preview])
    : undefined
  const source = useWorkspaceRead(sourceKey, (client) => fetchWorkspaceSource(client, projectId!, relativePath!, { worktreeId, preview }))
  return { file, source: sourceKey ? source : undefined, loadingDiff, connecting: connStatus === 'connecting', placeholder, projectId, worktreeId, relativePath,
    image: image ? workspaceFileItem({ projectId, worktreeId, relativePath }, worktree?.head ?? '') : undefined,
  }
}

// a checkout file as a share item, so its raw bytes open through the same
// view route and device cache as a share. `version` keys the cached copy.
export function workspaceFileItem(
  target: { projectId?: string; worktreeId?: string; relativePath?: string },
  version: string,
): ShareItem | undefined {
  const { projectId, worktreeId, relativePath } = target
  if (!projectId || !relativePath) return undefined
  return {
    id: `workspace-file:${projectId}:${worktreeId ?? ''}:${relativePath}:${version}`,
    kind: 'file',
    title: relativePath.split('/').at(-1) ?? relativePath,
    path: relativePath,
    projectId,
    worktreeId,
    createdAtMs: 0,
  }
}

export function useFileBurstPreview(entry: FileBurstEntry, sessionId: string | undefined, allowDiffFetch: boolean) {
  const read = toolChip(entry.item).facet === 'read'
  const inline = entry.diff.filter((line) => line.kind === 'add' || line.kind === 'del')
  const { file, source, loadingDiff, connecting, placeholder, projectId, worktreeId, relativePath, image } = useSessionFile(sessionId, entry.path, {
    readOnly: read,
    skipDiff: inline.length > 0 || !allowDiffFetch,
    skipSource: inline.length > 0,
    preview: true,
  })
  const changes = read ? undefined : file?.diff.filter((line) => line.kind === 'add' || line.kind === 'del')
  const diff = (changes?.length ? changes : inline).slice(0, PREVIEW_LINES)
  const content = source?.status === 'ready' ? source.value : undefined
  const snippet = content && isMarkdownPath(entry.path) ? markdownToPlainText(content) || content : content
  const sourceLines = snippet?.trimEnd().split(/\r?\n/)
  const start = sourceLines?.findIndex((line) => line.trim()) ?? -1
  const lines = start < 0 ? undefined : sourceLines?.slice(start, start + PREVIEW_LINES)
  return {
    file,
    shown: file?.path ?? relativePath ?? entry.path,
    image: image && workspaceFileItem({ projectId, worktreeId, relativePath }, entry.item.id),
    read,
    diff,
    lines,
    placeholder: placeholder ?? (!diff.length && !lines ? (
      source?.status === 'ready' ? 'Empty file' : connecting || loadingDiff || source?.status === 'loading' ? undefined : 'Preview unavailable'
    ) : undefined),
  }
}
