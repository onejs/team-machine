import { nowMs } from '~/features/tm/now'
import type { ApiShareItem } from '~/features/tm/api'
import {
  cloudConnectionMode,
  fetchActiveCloudResourceJSON,
  fetchActiveCloudProjectJSON,
} from '~/features/tm/cloud/cloudConnectionRuntime'
import { shareItemsFromApiItems } from '~/features/share/shareItems'
import type { ShareItem, TeamMachineConnection } from '~/features/tm/types'
import { shareFolderBrowseUrl, shareWorkspaceItemsUrl } from './shareUrls'
import { compareFolderEntries } from './shareModel'
import { frozenDemo, frozenResponse } from '~/features/tm/frozenDemo'
import { DEMO_FIXTURE } from '~/features/tm/storeConfig'

function isTransientFolderError(folder: ShareItem, error: unknown): boolean {
  const msg = error instanceof Error ? error.message : String(error)
  if (msg.includes('500') || msg.includes('502') || msg.includes('503') || msg.includes('504')) {
    return true
  }
  if (
    msg.includes('Network') ||
    msg.includes('network') ||
    msg.includes('Failed to fetch') ||
    msg.includes('connection') ||
    msg.includes('Socket') ||
    msg.includes('socket')
  ) {
    return true
  }
  if (msg.includes('404')) {
    const ageMs = nowMs() - folder.createdAtMs
    if (ageMs >= 0 && ageMs < 60_000) {
      return true
    }
  }
  return false
}

const MAX_CACHED_FOLDERS = 64
const resolvedFolderItems = new Map<string, ShareItem[]>()

export function shareFolderCacheKey(folder: ShareItem): string {
  return `${folder.sourceShareId ?? folder.id}:${folder.path ?? ''}:${folder.projectId ?? ''}`
}

export function peekShareFolderItems(folder: ShareItem): ShareItem[] | undefined {
  const key = shareFolderCacheKey(folder)
  const cached = resolvedFolderItems.get(key)
  if (cached !== undefined) {
    resolvedFolderItems.delete(key)
    resolvedFolderItems.set(key, cached)
  }
  return cached
}

function cacheShareFolderItems(folder: ShareItem, items: ShareItem[]) {
  const key = shareFolderCacheKey(folder)
  resolvedFolderItems.delete(key)
  resolvedFolderItems.set(key, items)
  if (resolvedFolderItems.size > MAX_CACHED_FOLDERS) {
    const oldest = resolvedFolderItems.keys().next().value
    if (oldest !== undefined) resolvedFolderItems.delete(oldest)
  }
}

// the one way to read a shared folder's children. every surface that drills into
// a folder — the mobile route, the web screen, the desktop share window — goes
// through this, so which route serves the listing (cloud capability vs the
// daemon origin) is decided in one place.
export async function fetchShareFolderItems(params: {
  connection: TeamMachineConnection
  folder: ShareItem
}): Promise<ShareItem[]> {
  let lastError: unknown
  for (let attempt = 0; attempt < 3; attempt += 1) {
    try {
      const sorted = (await fetchShareFolderItemsOnce(params)).sort(compareFolderEntries)
      cacheShareFolderItems(params.folder, sorted)
      return sorted
    } catch (error) {
      lastError = error
      if (attempt < 2 && isTransientFolderError(params.folder, error)) {
        await new Promise((resolve) => setTimeout(resolve, attempt === 0 ? 500 : 1200))
        continue
      }
      throw error
    }
  }
  throw lastError
}

async function fetchShareFolderItemsOnce({
  connection,
  folder,
}: {
  connection: TeamMachineConnection
  folder: ShareItem
}): Promise<ShareItem[]> {
  const projectId = folder.projectId
  const path = folder.path
  if (folder.sessionId) {
    const edge = !frozenDemo && cloudConnectionMode() === 'edge'
    if (edge && !folder.machineId) {
      throw new Error(`shared folder ${folder.id} has no owning machine`)
    }
    const sourceShareId = folder.sourceShareId ?? folder.id
    const query = new URLSearchParams({ format: 'json' })
    if (folder.sourceShareId && path) query.set('path', path)
    const result = DEMO_FIXTURE
      ? DEMO_FIXTURE.folders[sourceShareId] ?? []
      : edge
      ? await fetchActiveCloudResourceJSON<ApiShareItem[]>({
          machineID: folder.machineId!,
          resourceKind: 'share',
          resourceID: sourceShareId,
          path: `/api/share/item/${encodeURIComponent(sourceShareId)}/browse`,
          query: `?${query.toString()}`,
        })
      : await fetchDaemonExplicitFolder(connection, folder, query)
    return shareItemsFromApiItems(result, projectId).map((item) => ({
      ...item,
      id: `${sourceShareId}:${item.path ?? item.id}`,
      sessionId: folder.sessionId,
      machineId: folder.machineId,
      sourceShareId,
    }))
  }
  if (!projectId) throw new Error('shared workspace folder has no project')
  if (!frozenDemo && cloudConnectionMode() === 'edge') {
    const query = path ? `?path=${encodeURIComponent(path)}` : ''
    const result = await fetchActiveCloudProjectJSON<ApiShareItem[]>({
      projectID: projectId,
      path: `/api/share/workspace/${encodeURIComponent(projectId)}`,
      query,
    })
    return shareItemsFromApiItems(result, projectId)
  }
  const headers: Record<string, string> = { accept: 'application/json' }
  if (connection.token) headers.authorization = `Bearer ${connection.token}`
  const response = frozenDemo
    ? frozenResponse(shareWorkspaceItemsUrl('', projectId, path), 'GET')
    : await fetch(shareWorkspaceItemsUrl(connection.url || '', projectId, path), { headers })
  if (!response.ok) throw new Error(`HTTP ${response.status}`)
  const result: ApiShareItem[] = await response.json()
  return shareItemsFromApiItems(result, projectId)
}

async function fetchDaemonExplicitFolder(
  connection: TeamMachineConnection,
  folder: ShareItem,
  query: URLSearchParams,
): Promise<ApiShareItem[]> {
  if (frozenDemo) {
    const shareId = folder.sourceShareId ?? folder.id
    return frozenResponse(`/api/share/item/${encodeURIComponent(shareId)}/browse?${query.toString()}`, 'GET').json()
  }
  const browseUrl = shareFolderBrowseUrl(connection, folder)
  if (!browseUrl) throw new Error('shared folder has no browse route')
  const url = new URL(browseUrl)
  query.forEach((value, key) => url.searchParams.set(key, value))
  const headers: Record<string, string> = { accept: 'application/json' }
  if (connection.token) headers.authorization = `Bearer ${connection.token}`
  const response = await fetch(url.toString(), { headers })
  if (!response.ok) throw new Error(`HTTP ${response.status}`)
  return response.json()
}
