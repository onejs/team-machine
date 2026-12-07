import { useEffect, useMemo, useState } from 'react'

import { TeamMachineClient, type ApiChangeSet } from '../tm/api'
import {
  cloudConnectionMode,
  fetchActiveCloudWorktreeJSON,
} from '../tm/cloud/cloudConnectionRuntime'
import type { TeamMachineConnection, ChangedFile } from '../tm/types'
import type { MachineRow, WorktreeRow } from '../tm/zeroSchema'
import { EMPTY_DIRTY, loadChangedFilesByTree } from './changeModel'

const EMPTY_FILES_BY_TREE: Record<string, ChangedFile[]> = {}
const EMPTY_LOADED_BY_TREE: Record<string, boolean | undefined> = {}
const EMPTY_CHANGED_FILES: ChangedFile[] = []

type UseProjectChangedFilesOptions = {
  projectId?: string
  enabled?: boolean
  worktrees: readonly WorktreeRow[]
  machines: readonly MachineRow[]
  connection: TeamMachineConnection
  changedFilesByTree: Record<string, ChangedFile[]>
  changedFilesLoadedByTree: Record<string, boolean>
  refreshKey?: number
  metadataOnly?: boolean
}

export function useProjectChangedFiles({
  projectId,
  enabled,
  worktrees,
  machines,
  connection,
  changedFilesByTree,
  changedFilesLoadedByTree,
  refreshKey = 0,
  metadataOnly = false,
}: UseProjectChangedFilesOptions) {
  const [fetchedFilesByTree, setFetchedFilesByTree] =
    useState<Record<string, ChangedFile[]>>(EMPTY_FILES_BY_TREE)
  const [fetchedLoadedByTree, setFetchedLoadedByTree] =
    useState(EMPTY_LOADED_BY_TREE)

  useEffect(() => {
    const shouldFetch = enabled ?? !!projectId
    if (!shouldFetch || connection.status !== 'live' || worktrees.length === 0) {
      setFetchedFilesByTree(EMPTY_FILES_BY_TREE)
      setFetchedLoadedByTree(EMPTY_LOADED_BY_TREE)
      return
    }

    const worktreesToLoad = worktrees.filter((worktree) => {
      if (metadataOnly) return true
      if (refreshKey > 0) return true
      const id = worktree.worktree_id
      return !changedFilesLoadedByTree[id] && !changedFilesByTree[id]?.length
    })
    if (worktreesToLoad.length === 0) {
      setFetchedFilesByTree(EMPTY_FILES_BY_TREE)
      setFetchedLoadedByTree(EMPTY_LOADED_BY_TREE)
      return
    }

    const controller = new AbortController()
    const client = new TeamMachineClient({
      baseUrl: connection.url,
      token: connection.token,
      pin: connection.pin,
    })
    const worktreeRecords = worktreesToLoad.map((worktree) => ({
      ...worktree,
      dirty: EMPTY_DIRTY,
    }))

    loadChangedFilesByTree(
      cloudConnectionMode() === 'edge'
        ? {
            worktreeDiff: (worktreeID: string) =>
              fetchActiveCloudWorktreeJSON<ApiChangeSet>({
                worktreeID,
                path: `/api/worktrees/${encodeURIComponent(worktreeID)}/diff`,
                query: `?scope=working_tree${metadataOnly ? '&patches=false' : ''}`,
                signal: controller.signal,
              }),
          }
        : metadataOnly
          ? {
              worktreeDiff: (id: string, scope: 'working_tree' | 'target' = 'working_tree', request: RequestInit = {}) =>
                client.worktreeDiff(id, scope, request, { patches: false }),
            }
          : client,
      worktreeRecords,
      machines,
      { signal: controller.signal },
    ).then(
      (result) => {
        if (controller.signal.aborted) return
        const next: Record<string, ChangedFile[]> = {}
        const nextLoaded: Record<string, boolean> = {}
        for (const worktree of worktreesToLoad) {
          const entry = result[worktree.worktree_id]
          next[worktree.worktree_id] = entry?.files ?? []
          nextLoaded[worktree.worktree_id] = !!entry?.loaded
        }
        setFetchedFilesByTree(next)
        setFetchedLoadedByTree(nextLoaded)
      }
    )

    return () => controller.abort()
  }, [
    projectId,
    enabled,
    worktrees,
    machines,
    connection.status,
    connection.url,
    connection.token,
    connection.pin,
    changedFilesByTree,
    changedFilesLoadedByTree,
    refreshKey,
    metadataOnly,
  ])

  const filesByTree = useMemo(() => {
    if (!worktrees.length) return EMPTY_FILES_BY_TREE
    const next: Record<string, ChangedFile[]> = {}
    for (const worktree of worktrees) {
      const id = worktree.worktree_id
      const cached = changedFilesByTree[id]
      next[id] = fetchedLoadedByTree[id] || metadataOnly
        ? fetchedFilesByTree[id] ?? EMPTY_CHANGED_FILES
        : changedFilesLoadedByTree[id] || cached?.length
        ? cached ?? EMPTY_CHANGED_FILES
        : fetchedFilesByTree[id] ?? EMPTY_CHANGED_FILES
    }
    return next
  }, [worktrees, changedFilesByTree, changedFilesLoadedByTree, fetchedFilesByTree, fetchedLoadedByTree, metadataOnly])

  const loadedByTree = useMemo(() => {
    if (!worktrees.length) return EMPTY_LOADED_BY_TREE
    const next: Record<string, boolean | undefined> = {}
    for (const worktree of worktrees) {
      const id = worktree.worktree_id
      next[id] = changedFilesLoadedByTree[id] || changedFilesByTree[id]?.length ? true : fetchedLoadedByTree[id]
    }
    return next
  }, [worktrees, changedFilesByTree, changedFilesLoadedByTree, fetchedLoadedByTree])

  const changedFiles = useMemo(() => {
    if (!worktrees.length) return EMPTY_CHANGED_FILES
    const seen = new Set<string>()
    const files: ChangedFile[] = []
    for (const worktree of worktrees) {
      const wtFiles = filesByTree[worktree.worktree_id] ?? EMPTY_CHANGED_FILES
      for (const file of wtFiles) {
        const key = `${file.path}:${file.status}`
        if (seen.has(key)) continue
        seen.add(key)
        files.push(file)
      }
    }
    return files
  }, [worktrees, filesByTree])

  return useMemo(
    () => ({
      changedFiles,
      filesByTree,
      loadedByTree,
    }),
    [changedFiles, filesByTree, loadedByTree]
  )
}
