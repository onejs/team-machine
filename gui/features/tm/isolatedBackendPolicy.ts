// loopback for a simulator; a private LAN address for a cabled test device,
// which reaches the fixture on its host Mac over Wi-Fi.
function isLabHost(hostname: string) {
  const octets = hostname.split('.').map(Number)
  if (octets.length !== 4 || octets.some((octet) => !Number.isInteger(octet) || octet < 0 || octet > 255)) return false
  const [a, b] = octets as [number, number, number, number]
  return hostname === '127.0.0.1' || a === 10 || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168)
}

export function parseIsolatedBackendUrl(value: string | null | undefined): string | undefined {
  if (value == null) return undefined
  let url: URL
  try {
    url = new URL(value)
  } catch {
    throw new Error('invalid isolated backend URL')
  }
  const port = Number(url.port)
  if (url.protocol !== 'http:' || !isLabHost(url.hostname) || !Number.isInteger(port) ||
      port < 1024 || port > 65535 || port === 7777 || url.username || url.password ||
      url.pathname !== '/' || url.search || url.hash) throw new Error('invalid isolated backend URL')
  return url.origin
}

export function isolatedNetworkAllowed(input: string, backend: string): boolean {
  let url: URL
  try { url = new URL(input) } catch { return false }
  if (url.protocol === 'data:' || url.protocol === 'file:' || url.protocol === 'blob:') return true
  const protocol = url.protocol === 'ws:' ? 'http:' : url.protocol === 'wss:' ? 'https:' : url.protocol
  return `${protocol}//${url.host}` === backend
}

// devServer is the loopback server a source-mode build loads its JS and reloads from
export function installIsolatedNetworkGuard(backend: string, devServer?: string) {
  const allowed = (input: string) =>
    isolatedNetworkAllowed(input, backend) || (devServer !== undefined && isolatedNetworkAllowed(input, devServer))
  const originalFetch = globalThis.fetch
  globalThis.fetch = ((input: RequestInfo | URL, init?: RequestInit) => {
    const url = typeof input === 'string' ? input : 'url' in input ? input.url : input.toString()
    if (!allowed(url)) return Promise.reject(new Error('isolated backend blocked network request'))
    return originalFetch(input, init)
  }) as typeof fetch
  const OriginalWebSocket = globalThis.WebSocket
  globalThis.WebSocket = new Proxy(OriginalWebSocket, {
    construct(target, args, newTarget) {
      if (!allowed(String(args[0]))) throw new Error('isolated backend blocked WebSocket')
      return Reflect.construct(target, args, newTarget)
    },
  })
}
