// One definition of url identity for shares and the sites that back them.
//
// The same dev server is written down two ways: `tm share http://localhost:4297`
// stores `http://localhost:4297/` on the share record, while `sites::expose`
// stores `http://localhost:4297` on the site. Comparing the raw strings listed
// that one port twice in the Ports section and made a share miss the very site
// that backs it, so every match, dedupe, and key goes through here.

const LOOPBACK_HOSTS = new Set(['localhost', '127.0.0.1', '[::1]', '::1', '0.0.0.0'])

function parse(raw: string | undefined): URL | undefined {
  if (!raw) return undefined
  try {
    return new URL(raw)
  } catch {
    return undefined
  }
}

function effectivePort(url: URL): number {
  return Number(url.port || (url.protocol === 'https:' ? 443 : 80))
}

// RFC 6761 reserves the whole `.localhost` tree for loopback, so a vhost dev
// host like `example-app.localhost` is this machine too. Treating it as a public
// address is what made those shares open the viewer's own loopback and render
// nothing, with no "unreachable" explanation either.
function isLoopbackHost(host: string | undefined): boolean {
  if (!host) return false
  const lower = host.toLowerCase()
  if (lower.endsWith('.localhost')) return true
  // 127.0.0.0/8 is all loopback, not just 127.0.0.1.
  if (/^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(lower)) return true
  return LOOPBACK_HOSTS.has(lower)
}

// Whether two urls name the same server, which is what matching a share to its
// backing site asks and what deciding to carry a share's path through that
// site's proxy asks.
//
// A site's identity on the daemon is the session and the port — literally its
// `site-<session>-<port>` id, which records a host but does not key on it. One
// loopback server therefore answers on more than one name: `localhost:3248` and
// `example-app.localhost:3248` are the same dev server, byte for byte. Comparing
// full origins made a share written the second way miss the site recorded the
// first way, so the share said the server was no longer exposed and never
// loaded even though the daemon was proxying that exact port fine.
//
// Off the loopback nothing aliases like that: two hosts on one port really are
// two servers, so a public url still has to match on the whole origin.
export function sameShareUrlServer(a: string | undefined, b: string | undefined): boolean {
  const left = parse(a)
  const right = parse(b)
  if (!left || !right) return false
  const leftLoopback = isLoopbackHost(left.hostname)
  if (leftLoopback !== isLoopbackHost(right.hostname)) return false
  if (leftLoopback) return effectivePort(left) === effectivePort(right)
  return left.origin === right.origin
}

// Identity for dedup and keying: origin + path + query, with the root's trailing
// slash dropped. Input we cannot parse keys on its own trimmed text, so two
// identical strings still collapse into one row.
export function shareUrlKey(raw: string | undefined): string {
  const url = parse(raw)
  if (!url) return raw?.trim() ?? ''
  return `${url.origin}${url.pathname === '/' ? '' : url.pathname}${url.search}`
}

// A loopback url names a port on whichever machine resolves it, which on a phone
// is the phone. It is therefore only reachable through a route the daemon
// provides — the site reverse proxy, or the cloud site bridge.
export function isLoopbackUrl(raw: string | undefined): boolean {
  return isLoopbackHost(parse(raw)?.hostname)
}

// Site display fields derived from a url, for the Zero site rows and for the
// stand-in Site a url share gets when its backing site is gone.
export function parseSiteUrl(raw: string | undefined) {
  const url = parse(raw)
  if (!url) return { title: raw?.trim() || 'Site', scheme: 'http', host: raw?.trim() || 'localhost', port: 0 }
  return {
    title: url.host || raw || 'Site',
    scheme: url.protocol.replace(/:$/, '') || 'http',
    host: url.hostname || 'localhost',
    port: effectivePort(url),
  }
}
