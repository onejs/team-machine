// classify a paired daemon endpoint URL by reachability shape — used by
// SettingsScreen to badge each saved endpoint as Tailnet / LAN / Tunnel /
// Loopback so the user can tell at a glance which one will work where.

export type EndpointKind = 'tailnet' | 'lan' | 'tunnel' | 'loopback' | 'other'

export function normalizeUrl(u: string): string {
  return u.trim().replace(/\/+$/, '')
}

// happy-eyeballs URL classification. order matters: tunnel before tailnet
// because a tunnel URL host can never be a CGNAT IP.
export function classifyEndpoint(rawUrl: string, tunnelUrl?: string): EndpointKind {
  const url = normalizeUrl(rawUrl)
  if (!url) return 'other'

  const tunnel = tunnelUrl ? normalizeUrl(tunnelUrl) : undefined
  if (tunnel && url === tunnel) return 'tunnel'

  const host = parseHost(url)
  if (!host) return 'other'

  if (isCloudflareTunnelHost(host)) return 'tunnel'
  if (isLoopbackHost(host)) return 'loopback'
  if (isTailnetHost(host)) return 'tailnet'
  if (isLanHost(host)) return 'lan'
  return 'other'
}

// hermes' URL constructor is partial; parse the authority by hand to avoid that.
export function endpointAuthority(url: string): string | null {
  const m = /^[a-z][a-z0-9+.-]*:\/\/([^/?#]+)/i.exec(url)
  if (!m) return null
  const authority = m[1]
  const at = authority.lastIndexOf('@')
  return (at >= 0 ? authority.slice(at + 1) : authority).toLowerCase()
}

// returns host without port, lowercased.
function parseHost(url: string): string | null {
  const hostport = endpointAuthority(url)
  if (!hostport) return null
  if (hostport.startsWith('[')) {
    const close = hostport.indexOf(']')
    return close > 0 ? hostport.slice(1, close).toLowerCase() : null
  }
  const colon = hostport.indexOf(':')
  return (colon >= 0 ? hostport.slice(0, colon) : hostport).toLowerCase()
}

function isCloudflareTunnelHost(host: string): boolean {
  return host.endsWith('.trycloudflare.com') || host.endsWith('.cfargotunnel.com')
}

function isLoopbackHost(host: string): boolean {
  return host === 'localhost' || host === '127.0.0.1' || host === '::1'
}

// Tailscale CGNAT 100.64.0.0/10 — first octet 100, second 64..127.
function isTailnetHost(host: string): boolean {
  const m = /^(\d{1,3})\.(\d{1,3})\.\d{1,3}\.\d{1,3}$/.exec(host)
  if (!m) return false
  const a = Number.parseInt(m[1]!, 10)
  const b = Number.parseInt(m[2]!, 10)
  return a === 100 && b >= 64 && b <= 127
}

// RFC1918 private ranges. assumes non-tailnet, non-loopback already filtered.
function isLanHost(host: string): boolean {
  const m = /^(\d{1,3})\.(\d{1,3})\.\d{1,3}\.\d{1,3}$/.exec(host)
  if (!m) return false
  const a = Number.parseInt(m[1]!, 10)
  const b = Number.parseInt(m[2]!, 10)
  if (a === 10) return true
  if (a === 192 && b === 168) return true
  if (a === 172 && b >= 16 && b <= 31) return true
  return false
}

export function endpointKindLabel(kind: EndpointKind): string {
  switch (kind) {
    case 'tailnet':
      return 'Tailnet'
    case 'lan':
      return 'LAN'
    case 'tunnel':
      return 'Tunnel'
    case 'loopback':
      return 'Local'
    default:
      return 'Other'
  }
}

// each candidate carries its raw url + the inferred kind + (for tunnels) the PIN
// needed to authenticate. SettingsScreen passes these into configureConnection
// when the user taps to switch active endpoint.
export type EndpointCandidate = {
  url: string
  kind: EndpointKind
  pin?: string
}

// Settings tap-to-switch lands the right credential for the destination
// endpoint, not the SOURCE — when the active connection is on the tunnel its
// stored token is undefined (only the pin is set), so reading `connection.token`
// while switching to tailnet would persist `token: undefined` and the local
// daemon would 401. profile credentials persist across switches; fall back to
// the active connection only when the profile is unset (single-URL config).
export type CredentialSource = {
  profile?: { token?: string; pin?: string }
  active?: { token?: string; pin?: string }
}

export function credentialsForEndpoint(
  endpoint: EndpointCandidate,
  source: CredentialSource
): { token?: string; pin?: string } {
  const token = source.profile?.token ?? source.active?.token
  if (endpoint.kind === 'tunnel') {
    return {
      token,
      pin: endpoint.pin ?? source.profile?.pin ?? source.active?.pin,
    }
  }
  return {
    token,
    pin: source.profile?.pin ?? source.active?.pin,
  }
}

export function endpointCandidatesFromProfile(profile: {
  urls: string[]
  tunnelUrl?: string
  pin?: string
}): EndpointCandidate[] {
  const out: EndpointCandidate[] = []
  const seen = new Set<string>()
  for (const raw of profile.urls) {
    const url = normalizeUrl(raw)
    if (!url || seen.has(url)) continue
    seen.add(url)
    out.push({ url, kind: classifyEndpoint(url, profile.tunnelUrl) })
  }
  if (profile.tunnelUrl) {
    const url = normalizeUrl(profile.tunnelUrl)
    if (url && !seen.has(url)) {
      seen.add(url)
      out.push({ url, kind: 'tunnel', pin: profile.pin })
    }
  }
  return out
}
