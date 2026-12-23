const release = /^(?:v\d+\.\d+\.\d+|nightly-[a-zA-Z0-9._-]+)\/(?:tm-(?:macos-arm64|linux-(?:x86_64|arm64))(?:\.sha256)?|(?:licenses|web-assets)\.tar\.gz|relay-writer\.js)$/

export default {
  async fetch(request: Request, env: { RELEASES: R2Bucket }): Promise<Response> {
    if (request.method !== 'GET' && request.method !== 'HEAD') {
      return new Response(null, { status: 405, headers: { Allow: 'GET, HEAD' } })
    }
    const path = new URL(request.url).pathname
    if (!path.startsWith('/releases/')) return new Response(null, { status: 404 })
    const key = path.slice('/releases/'.length)
    const channel = key === 'stable' || key === 'nightly'
    if (!channel && !release.test(key)) return new Response(null, { status: 404 })

    const object = await (request.method === 'HEAD' ? env.RELEASES.head(key) : env.RELEASES.get(key))
    if (!object) return new Response(null, { status: 404 })
    const headers = new Headers({
      'cache-control': channel ? 'no-store' : 'public, max-age=31536000, immutable',
      'content-length': String(object.size),
      etag: object.httpEtag,
    })
    object.writeHttpMetadata(headers)
    return new Response('body' in object ? object.body : null, { headers })
  },
}
