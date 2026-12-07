import type { TeamMachineConnection, ShareItem } from '~/features/tm/types'
import { frozenDemo } from '~/features/tm/frozenDemo'
import { DEMO_FIXTURE, getFixtureShareViewUrl } from '~/features/tm/storeConfig'

function apiBase(connection: TeamMachineConnection) {
  return (connection.url || '').replace(/\/+$/, '')
}

function authParams(connection: TeamMachineConnection) {
  const params = new URLSearchParams()
  if (connection.token) params.set('token', connection.token)
  if (connection.pin) params.set('agentbus_pin', connection.pin)
  return params
}

function withAuth(path: string, connection: TeamMachineConnection, extra?: Record<string, string | undefined>) {
  const params = authParams(connection)
  for (const [key, value] of Object.entries(extra || {})) {
    if (value) params.set(key, value)
  }
  const qs = params.toString()
  return `${apiBase(connection)}${path}${qs ? `?${qs}` : ''}`
}

// explicit-share byte routes, keyed by the durable share id. every Zero
// `share_item` row (what useSessionShares / useShares return) is an explicit
// share with a server-side source_path, so these serve its bytes regardless of
// whether it's inside a workspace — unlike the workspace-relative routes below,
// which 403 for a `tm share <file>` outside the project. use
// these for anything read off a Zero share row (attachments menu, inline chat).
export function shareItemViewUrl(connection: TeamMachineConnection, item: ShareItem): string {
  const fixtureUrl = getFixtureShareViewUrl(item.id)
  if (fixtureUrl) return fixtureUrl
  if (frozenDemo) throw new Error('share content was not captured for this demo')
  return withAuth(`/api/share/item/${encodeURIComponent(item.id)}/view`, connection)
}

export function shareItemBrowseUrl(connection: TeamMachineConnection, item: ShareItem): string {
  return withAuth(`/api/share/item/${encodeURIComponent(item.id)}/browse`, connection)
}

export function shareFileViewUrl(connection: TeamMachineConnection, item: ShareItem): string | undefined {
  const fixtureUrl = getFixtureShareViewUrl(item.id)
  if (fixtureUrl || DEMO_FIXTURE || frozenDemo) return fixtureUrl
  // Every session-bound row came from `tm share`; its bytes live behind
  // the durable item route even when the owning session is federated. Rows
  // without a session are workspace scan results.
  if (item.sessionId) {
    const shareId = item.sourceShareId ?? item.id
    const childPath = item.sourceShareId && item.path
      ? `/${item.path.split('/').map(encodeURIComponent).join('/')}`
      : ''
    return withAuth(`/api/share/item/${encodeURIComponent(shareId)}/view${childPath}`, connection)
  }
  if (!item.path) return undefined
  const encodedPath = item.path.split('/').map(encodeURIComponent).join('/')
  return withAuth(`/api/share/view/${encodedPath}`, connection, { project_id: item.projectId, worktree_id: item.worktreeId })
}

export function shareFolderBrowseUrl(connection: TeamMachineConnection, item: ShareItem): string | undefined {
  if (item.sessionId) {
    return withAuth(
      `/api/share/item/${encodeURIComponent(item.sourceShareId ?? item.id)}/browse`,
      connection,
      item.sourceShareId ? { path: item.path } : undefined,
    )
  }
  if (!item.projectId) return undefined
  return shareWorkspaceItemsUrl(apiBase(connection), item.projectId, item.path)
}

export function shareWorkspaceItemsUrl(baseUrl: string, projectId: string, folderPath?: string): string {
  const base = baseUrl.replace(/\/+$/, '')
  const path = folderPath?.trim()
  const qs = path ? `?path=${encodeURIComponent(path)}` : ''
  return `${base}/api/share/workspace/${encodeURIComponent(projectId)}${qs}`
}
