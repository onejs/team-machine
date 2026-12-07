const CLI_USER_AGENT_RE = /^(?:curl|wget|fetch|httpie|libcurl|xh|aria2)\b/i
const DMG_PATH = '/downloads/TeamMachine.dmg'
const DMG_ORIGIN = 'https://r2.sootsim.com/agentbus-ota/macos/v3/TeamMachine.dmg'

async function macDownload(request) {
  if (request.method !== 'GET' && request.method !== 'HEAD') {
    return new Response(null, { status: 405, headers: { allow: 'GET, HEAD' } })
  }
  const headers = new Headers()
  for (const name of ['range', 'if-range', 'if-none-match', 'if-modified-since']) {
    const value = request.headers.get(name)
    if (value !== null) headers.set(name, value)
  }
  const image = await fetch(DMG_ORIGIN, { method: request.method, headers })
  if (!image.ok) return image
  const download = new Response(image.body, image)
  download.headers.set('content-type', 'application/x-apple-diskimage')
  download.headers.set('content-disposition', 'attachment; filename="TeamMachine.dmg"')
  return download
}

export default {
  async fetch(request, env) {
    const url = new URL(request.url)
    if (url.pathname === DMG_PATH) return macDownload(request)
    if (url.pathname === '/' && (request.method === 'GET' || request.method === 'HEAD')) {
      const userAgent = request.headers.get('user-agent') || ''
      const accept = request.headers.get('accept') || ''
      if (CLI_USER_AGENT_RE.test(userAgent) && !accept.includes('text/html')) {
        const installUrl = new URL('/install.sh', url)
        const asset = await env.ASSETS.fetch(new Request(installUrl, request))
        const headers = new Headers(asset.headers)
        headers.set('content-type', 'text/plain; charset=utf-8')
        headers.set('vary', 'User-Agent, Accept')
        headers.set('cache-control', 'public, max-age=300')
        return new Response(asset.body, { status: asset.status, headers })
      }
      const response = await env.ASSETS.fetch(request)
      const headers = new Headers(response.headers)
      headers.append('vary', 'User-Agent, Accept')
      return new Response(response.body, { status: response.status, headers })
    }
    return env.ASSETS.fetch(request)
  },
}
