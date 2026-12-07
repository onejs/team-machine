// serves a production web build the way the daemon does and proxies daemon routes to :7777,
// so builds can be A/B'd against live data. build with:
//   NODE_ENV=production bun scripts/one-v3-web.ts build --outdir <dir>   (ONE_V3_ROOT=<contrast tree> to test One changes)
//   bun gui/scripts/web-serve.ts <dir>/assets <port>
// pages get this mac's daemon token, as the packaged apps read it, and this origin, so they open connected.
import { createServer, request as httpRequest } from 'node:http'
import { connect } from 'node:net'
import { existsSync, readFileSync, statSync } from 'node:fs'
import { extname, join } from 'node:path'
import { readServeInfo } from './lib/daemon'

const [root, portArg] = process.argv.slice(2)
const daemon = { host: '127.0.0.1', port: 7777 }
const proxied = ['/api', '/zero', '/ws', '/server-tunnel']
const types: Record<string, string> = {
  '.html': 'text/html; charset=utf-8', '.js': 'text/javascript; charset=utf-8', '.mjs': 'text/javascript; charset=utf-8', '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8', '.svg': 'image/svg+xml', '.png': 'image/png', '.woff2': 'font/woff2',
  '.wasm': 'application/wasm', '.ttf': 'font/ttf', '.webp': 'image/webp', '.jpg': 'image/jpeg',
}
const isProxied = (path: string) => proxied.some((p) => path === p || path.startsWith(p + '/'))
const file = (rel: string) => {
  const full = join(root!, rel)
  return existsSync(full) && statSync(full).isFile() ? full : undefined
}

const server = createServer((req, res) => {
  const path = decodeURIComponent((req.url ?? '/').split('?', 1)[0]!)
  if (isProxied(path)) {
    const up = httpRequest({ ...daemon, path: req.url, method: req.method, headers: req.headers })
    up.on('response', (r) => { res.writeHead(r.statusCode ?? 502, r.rawHeaders); r.pipe(res) })
    up.on('error', () => { if (!res.headersSent) res.writeHead(502); res.end() })
    req.pipe(up)
    return
  }
  // only loopback names, so a rebound hostname never receives the token
  if (!/^(127\.0\.0\.1|localhost):\d+$/.test(req.headers.host ?? '')) { res.writeHead(421).end(); return }
  const rel = path.replace(/^\/+/, '')
  const html = (req.headers.accept ?? '').includes('text/html')
  const found = file(rel) ?? (html ? (file(rel + '/index.html') ?? file(rel + '.html') ?? file('index.html')) : undefined)
  if (!found) { res.writeHead(404).end(); return }
  if (found.endsWith('.html')) {
    const { token } = readServeInfo()
    // this server proxies the daemon, so the page talks to its own origin
    const seed = `<script>localStorage.setItem('agentbus:url',location.origin);localStorage.setItem('agentbus:token',${JSON.stringify(token)})</script>`
    res.writeHead(200, { 'content-type': 'text/html; charset=utf-8', 'cache-control': 'no-store' })
    res.end(readFileSync(found, 'utf8').replace('<head>', '<head>' + seed))
    return
  }
  // same encoding and caching as the daemon's embedded assets (src/web_assets.rs)
  const br = (req.headers['accept-encoding'] ?? '').includes('br') && existsSync(found + '.br')
  res.writeHead(200, {
    'content-type': types[extname(found)] ?? 'application/octet-stream',
    'cache-control': /^(c|assets)\/|^one-style-/.test(rel) && !found.endsWith('index.html') ? 'public, max-age=31536000, immutable' : 'no-cache',
    ...(br ? { 'content-encoding': 'br', vary: 'Accept-Encoding' } : {}),
  })
  res.end(readFileSync(br ? found + '.br' : found))
})
server.on('upgrade', (req, socket, head) => {
  const upstream = connect(daemon.port, daemon.host, () => {
    const lines = [`${req.method} ${req.url} HTTP/1.1`]
    for (let i = 0; i < req.rawHeaders.length; i += 2) lines.push(`${req.rawHeaders[i]}: ${req.rawHeaders[i + 1]}`)
    upstream.write(lines.join('\r\n') + '\r\n\r\n')
    if (head.length) upstream.write(head)
    upstream.pipe(socket); socket.pipe(upstream)
  })
  upstream.on('error', () => socket.destroy()); socket.on('error', () => upstream.destroy())
})
server.listen(Number(portArg), '127.0.0.1', () => console.log(`serving ${root} on http://127.0.0.1:${portArg}`))
