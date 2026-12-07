import type { ShareItem, Site } from '~/features/tm/types'
import type { LocalServerRow, SessionRow, WorktreeRow } from '~/features/tm/zeroSchema'

export type SessionPreviewTarget =
  | { kind: 'site'; site: Site }
  | { kind: 'share'; share: ShareItem }

type ResolveSessionPreviewTargetArgs = {
  sessionId: string
  session?: SessionRow | null
  worktrees: readonly WorktreeRow[]
  localServers: readonly LocalServerRow[]
  shares: readonly ShareItem[]
  sites: readonly Site[]
}

export function resolveSessionPreviewTarget({
  sessionId,
  session,
  worktrees,
  localServers,
  shares,
  sites,
}: ResolveSessionPreviewTargetArgs): SessionPreviewTarget | null {
  const exactSite = sites.find((site) => site.sessionId === sessionId)
  if (exactSite) return { kind: 'site', site: exactSite }

  const server = localServerForSession(session, worktrees, localServers)
  if (server) {
    const site = siteForLocalServer(sites, server)
    if (site) return { kind: 'site', site }
  }

  const share = shares.find((item) =>
    item.kind === 'url' && (
      item.sessionId === sessionId ||
      (session?.project_id && item.projectId === session.project_id)
    )
  )
  return share ? { kind: 'share', share } : null
}

export function siteForLocalServer(
  sites: readonly Site[],
  server: LocalServerRow
): Site | undefined {
  const serverOrigin = urlOrigin(server.url)
  return sites.find((site) => {
    const siteOrigin = urlOrigin(site.url)
    const sameOrigin = site.url === server.url || (!!siteOrigin && siteOrigin === serverOrigin)
    const samePort = site.scheme === server.scheme && site.port === server.port
    const sameMachine = !server.machine_id || !site.machineId || site.machineId === server.machine_id
    return sameMachine && (sameOrigin || samePort)
  })
}

function localServerForSession(
  session: SessionRow | null | undefined,
  worktrees: readonly WorktreeRow[],
  localServers: readonly LocalServerRow[]
): LocalServerRow | undefined {
  const worktree = session?.worktree_id
    ? worktrees.find((row) => row.worktree_id === session.worktree_id)
    : undefined
  return localServers.find((row) =>
    (session?.worktree_id && worktree?.path && row.cwd?.startsWith(worktree.path)) ||
    (session?.project_id && row.project_id === session.project_id)
  )
}

function urlOrigin(raw: string | undefined) {
  if (!raw) return undefined
  try {
    return new URL(raw).origin
  } catch {
    return undefined
  }
}
