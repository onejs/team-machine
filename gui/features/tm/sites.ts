import type { TeamMachineConnection, Site } from './types'
import { sameShareUrlServer } from './shareUrl'
import { cloudConnectionMode } from './cloud/cloudConnectionRuntime'

// A site's canonical url is `http://localhost:<port>` — the dev server on the
// daemon machine. The simulator and desktop share that loopback, but on a real
// device `localhost` is the phone, so the raw url is a dead white box. The
// daemon (reachable from the phone, holding the bearer) reverse-proxies the site
// at `/api/sites/<id>/proxy/`, so point the native WebView there instead.
//
// Returns undefined when there is no live daemon origin to proxy through
// (fixture/demo, or no configured url) — callers fall back to `site.url`.
export function siteProxyUrl(connection: TeamMachineConnection, site: Site, targetUrl?: string): string | undefined {
  if (cloudConnectionMode() === 'edge' || cloudConnectionMode() === 'browser') return undefined
  if (connection.status === 'fixture') return undefined
  const base = connection.url?.replace(/\/+$/, '')
  if (!base) return undefined
  const params = new URLSearchParams()
  let path = ''
  try {
    // "is this the same server" is the same question the site match asked, so
    // it is answered in one place (~/features/tm/shareUrl.ts). Answering it
    // differently here would proxy a matched site with the share's path dropped.
    if (targetUrl && sameShareUrlServer(targetUrl, site.url)) {
      const target = new URL(targetUrl)
      path = target.pathname.replace(/^\/+/, '')
      target.searchParams.forEach((value, key) => params.set(key, value))
    }
  } catch {
    path = ''
  }
  if (connection.token) params.set('token', connection.token)
  if (connection.pin) params.set('agentbus_pin', connection.pin)
  const query = params.toString()
  return `${base}/api/sites/${encodeURIComponent(site.id)}/proxy/${path}${query ? `?${query}` : ''}`
}
