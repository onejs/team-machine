import type { Href } from 'one'
import type { ShareItem } from '~/features/tm/types'
export { shareWorkspaceItemsUrl } from './shareUrls'

export type ShareFolderRouteParams = {
  projectId: string
  path?: string
  title?: string
  shareId?: string
  sessionId?: string
  machineId?: string
}

type RouteParamValue = string | string[] | undefined

function firstParam(value: RouteParamValue): string | undefined {
  return Array.isArray(value) ? value[0] : value
}

export function parseShareFolderRouteParams(params: {
  projectId?: RouteParamValue
  path?: RouteParamValue
  title?: RouteParamValue
  shareId?: RouteParamValue
  sessionId?: RouteParamValue
  machineId?: RouteParamValue
}): ShareFolderRouteParams | undefined {
  const projectId = firstParam(params.projectId)?.trim()
  if (!projectId) return undefined
  const path = firstParam(params.path)?.trim()
  const title = firstParam(params.title)?.trim()
  const shareId = firstParam(params.shareId)?.trim()
  const sessionId = firstParam(params.sessionId)?.trim()
  const machineId = firstParam(params.machineId)?.trim()
  if (shareId && !sessionId) return undefined
  return {
    projectId,
    ...(path ? { path } : null),
    ...(title ? { title } : null),
    ...(shareId ? { shareId, sessionId } : null),
    ...(machineId ? { machineId } : null),
  }
}

export function shareFolderHref(folder: ShareItem): Href | undefined {
  if (!folder.projectId) return undefined
  const params = new URLSearchParams()
  params.set('projectId', folder.projectId)
  params.set('title', folder.title)
  const path = folder.path?.trim()
  if (folder.sessionId) {
    params.set('shareId', folder.sourceShareId ?? folder.id)
    params.set('sessionId', folder.sessionId)
    if (folder.machineId) params.set('machineId', folder.machineId)
    if (folder.sourceShareId && path) params.set('path', path)
  } else if (path) params.set('path', path)
  return `/share/folder?${params.toString()}` as Href
}
