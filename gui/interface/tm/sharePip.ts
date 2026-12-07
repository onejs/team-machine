import { siteProxyUrl } from '~/features/tm/sites'
import { isLoopbackUrl, parseSiteUrl, sameShareUrlServer } from '~/features/tm/shareUrl'
import { cloudConnectionMode } from '~/features/tm/cloud/cloudConnectionRuntime'
import type { TeamMachineConnection, ShareItem, Site } from '~/features/tm/types'
import type { FeedEntry } from '~/features/tm/feed/model'
import { shareFileViewUrl, shareFolderBrowseUrl } from './shareUrls'

export type ResolvedSharePipOptions = {
  viewUrl?: string
  browseUrl?: string
  site?: Site
  proxyUrl?: string
}

// folder previews resolve from the signed share on the local machine.
export type ShareFloatingSurface = 'file' | 'folder' | 'web'

export function sharePipIdentity(item: ShareItem): string {
  return item.inboxQuestionId ? `question:${item.inboxQuestionId}` : `share:${item.id}`
}

export function feedEntryForShare(share: ShareItem): FeedEntry {
  return {
    key: sharePipIdentity(share),
    title: share.title,
    sessionId: share.sessionId,
    createdAt: share.createdAtMs,
    timestamp: share.createdAtMs,
    share,
    unread: false,
    needsReply: false,
    saved: false,
    inboxIds: [],
    unreadInboxIds: [],
  }
}

export function shareFloatingSurface(item: ShareItem | undefined): ShareFloatingSurface | null {
  if (!item) return null
  if (item.kind === 'file') return 'file'
  if (item.kind === 'folder') return 'folder'
  if (item.kind === 'url' && item.url) return 'web'
  return null
}

export function resolveSharePipOptions({
  connection,
  sites,
  item,
}: {
  connection: TeamMachineConnection
  sites: Site[]
  item: ShareItem
}): ResolvedSharePipOptions {
  const cloud = cloudConnectionMode() === 'edge'
  if (item.kind === 'file') {
    return { viewUrl: cloud ? undefined : shareFileViewUrl(connection, item) }
  }
  if (item.kind === 'folder') {
    return { browseUrl: cloud ? undefined : shareFolderBrowseUrl(connection, item) }
  }
  if (item.kind !== 'url') return {}

  const liveSite = findLiveSiteForShareUrl(sites, item)
  return {
    site: liveSite ?? siteForShareUrl(item),
    // In cloud mode the device reaches a site through the capability-backed
    // loopback bridge instead (MiniWebView.native), never the daemon origin.
    proxyUrl: !cloud && liveSite ? siteProxyUrl(connection, liveSite, item.url) : undefined,
  }
}

// The site currently backing a url share, if its machine still exposes one.
//
// A share and its site write the same server down differently (trailing slash,
// and on loopback a different hostname for the same port), so "same server" is
// its own comparison (~/features/tm/shareUrl.ts). The owning session still has
// to match: two sessions can expose different servers on the same localhost
// port, and binding to the other session opens the wrong site.
export function findLiveSiteForShareUrl(sites: Site[], item: ShareItem) {
  if (!item.url) return undefined
  return sites.find(
    (site) => sameShareUrlServer(site.url, item.url) && site.sessionId === item.sessionId
  )
}

// The one way to build a Site for a url share the daemon holds no site for.
//
// It deliberately carries no owning session or machine: without a real
// `site-...` id neither the daemon reverse proxy nor the cloud site bridge can
// route to it, and presenting it as a cloud site would send the bridge after an
// id the daemon will not recognise. A public url needs no route and loads as it
// is; a loopback url does, so it says why it cannot rather than loading this
// device's own localhost and painting a blank page.
export function siteForShareUrl(item: ShareItem): Site {
  const url = item.url || ''
  const parsed = parseSiteUrl(url)
  return {
    id: item.id,
    sessionId: '',
    projectId: item.projectId,
    title: item.title,
    url,
    scheme: parsed.scheme,
    host: parsed.host,
    port: parsed.port,
    exposedAtMs: item.createdAtMs,
    unreachableReason: isLoopbackUrl(url)
      ? 'The server that shared this is no longer exposed by its machine.'
      : undefined,
  }
}
