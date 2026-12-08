import { once } from 'node:events'
import { readdir, readFile, writeFile } from 'node:fs/promises'
import { createServer, request as httpRequest } from 'node:http'
import { request as httpsRequest } from 'node:https'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { pathToFileURL } from 'node:url'
import { parseArgs, promisify } from 'node:util'
import { brotliCompress, constants as zlibConstants, gzip as gzipCompress } from 'node:zlib'
import { DEV_PROXY_PATHS, DEV_WEBSOCKET_PROXY_PATHS, devProxyTarget } from '../dev-proxy-policy'

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    host: { type: 'string', default: '127.0.0.1' },
    port: { type: 'string' },
    outdir: { type: 'string' },
    'base-path': { type: 'string' },
    root: { type: 'string' },
  },
})
const [command] = positionals
const root = resolve(import.meta.dirname, '..', values.root ?? '.')
const framework = resolve(process.env.ONE_V3_ROOT ?? resolve(homedir(), 'contrast'))

// One's resolver refuses any Bun but the one it pins
await (await import(pathToFileURL(resolve(framework, 'scripts/ops/one-v3-release/host-bun.ts')).href)).enterOneBun()

if (command === 'build' || command === 'export') {
  const { buildApp } = await import(
    pathToFileURL(resolve(framework, 'packages/one-bundler/src/buildApp.ts')).href
  )
  const { assets, server } = await buildApp({
    root,
    outdir: resolve(root, values.outdir ?? (command === 'export' ? 'dist/static' : 'dist')),
    target: command === 'export' ? 'static' : 'workerd',
    basePath: values['base-path'],
    cacheKey: String(Date.now()),
  })
  if (command === 'build') await precompress(assets)
  console.log(server ? `Built web assets at ${assets} and workerd server at ${server}` : assets)
} else if (command === 'dev') {
  const port = Number(values.port ?? 4280 + Number(process.env.PORT_OFFSET ?? 0))
  if (!Number.isInteger(port) || port < 1 || port > 65535) throw new Error('invalid web port')
  const daemon = new URL(devProxyTarget())
  if (daemon.protocol !== 'http:' && daemon.protocol !== 'https:') {
    throw new Error('TM_URL must be an HTTP or HTTPS URL')
  }
  const { createWebDevServer } = await import(
    pathToFileURL(resolve(framework, 'packages/one-native-engine/src/web.ts')).href
  )
  const app = await createWebDevServer({
    root,
    cacheDir: resolve(root, 'node_modules/.cache/one-v3'),
    serverUrl: `http://localhost:${port}`,
  })

  async function startMac() {
    const [
      { createNativeDevServer },
      { coreNativeCompiler },
      { macCoreCompiler },
      { loadOneOptions },
      { default: config },
    ] = await Promise.all([
      import(pathToFileURL(resolve(framework, 'packages/one-native-engine/src/server.ts')).href),
      import(pathToFileURL(resolve(framework, 'packages/one-native-engine/src/nativeCompiler.ts')).href),
      import(pathToFileURL(resolve(framework, 'packages/peach-engine/core-abi/macos/compiler.ts')).href),
      import(pathToFileURL(resolve(framework, 'packages/one-bundler/src/projectOptions.ts')).href),
      import('../macos/v3.config'),
    ])
    const cacheDir = resolve(root, 'node_modules/.cache/one-v3-mac')
    const generated = Bun.spawn([
      process.execPath, resolve(root, 'macos/devEntry.ts'), framework, cacheDir,
    ], { env: { ...process.env, ONE_PLATFORM: 'macos', ONE_V3_ROOT: framework }, stderr: 'inherit' })
    const output = await generated.stdout.text()
    if (await generated.exited) throw new Error('could not generate the macOS entry')
    const { entry, routerRoot, alias } = JSON.parse(output)
    const options = await loadOneOptions(root)
    const compiler = coreNativeCompiler({
      root,
      platform: 'macos',
      mode: 'development',
      routerRoot,
      oneOptions: { ...options, alias, native: { ...options.native, reactNative: config.reactNative } },
      dependencyRoot: framework,
    })
    return createNativeDevServer({
      root,
      entry,
      platform: 'macos',
      cacheDir,
      bun: process.execPath,
      dependencyRoot: framework,
      ...compiler,
      plugins: [macCoreCompiler(framework, framework), ...(compiler.plugins ?? []), ...config.plugins],
    })
  }
  let mac: ReturnType<typeof startMac> | undefined
  const hasMac = root === resolve(import.meta.dirname, '..')
  const macPaths = new Set(['/native.bundle', '/native.map', '/native.hot', '/native.symbolicate', '/native.open-source'])

  const targetFor = async (path: string, upgrade = false): Promise<URL> => {
    const pathname = path.split('?', 1)[0]
    const daemonRoute = DEV_PROXY_PATHS.find((prefix) => pathname === prefix || pathname.startsWith(prefix + '/'))
    if (daemonRoute && (!upgrade || DEV_WEBSOCKET_PROXY_PATHS.has(daemonRoute))) return daemon
    if (hasMac && (macPaths.has(pathname) || pathname.startsWith('/_one/dom/'))) {
      mac ??= startMac().catch(error => {
        mac = undefined
        throw error
      })
      return (await mac).url
    }
    return app.url
  }
  const forward = (target: URL, request: import('node:http').IncomingMessage) => {
    const send = target.protocol === 'https:' ? httpsRequest : httpRequest
    return send(target, { path: request.url, method: request.method, headers: request.headers })
  }
  const proxy = createServer(async (request, response) => {
    let target: URL
    try {
      target = await targetFor(request.url ?? '/')
    } catch (error) {
      console.error(error)
      response.writeHead(503).end()
      return
    }
    if (response.destroyed) return
    const upstream = forward(target, request)
    upstream.on('response', (result) => {
      response.writeHead(result.statusCode ?? 502, result.rawHeaders)
      result.pipe(response)
    })
    upstream.on('error', () => {
      if (!response.headersSent) response.writeHead(502)
      response.end()
    })
    response.on('close', () => upstream.destroy())
    request.pipe(upstream)
  })
  proxy.on('upgrade', async (request, socket, head) => {
    let target: URL
    try {
      target = await targetFor(request.url ?? '/', true)
    } catch (error) {
      console.error(error)
      socket.destroy()
      return
    }
    if (socket.destroyed) return
    const upstream = forward(target, request)
    socket.on('close', () => upstream.destroy())
    socket.on('error', () => upstream.destroy())
    upstream.on('upgrade', (response, peer, buffered) => {
      const headers = []
      for (let index = 0; index < response.rawHeaders.length; index += 2) {
        headers.push(`${response.rawHeaders[index]}: ${response.rawHeaders[index + 1]}`)
      }
      socket.write(`HTTP/1.1 101 Switching Protocols\r\n${headers.join('\r\n')}\r\n\r\n`)
      if (buffered.length) socket.write(buffered)
      if (head.length) peer.write(head)
      socket.on('close', () => peer.destroy())
      peer.on('error', () => socket.destroy())
      peer.pipe(socket).pipe(peer)
    })
    upstream.on('response', (response) => {
      socket.end(`HTTP/1.1 ${response.statusCode ?? 502} ${response.statusMessage ?? 'Bad Gateway'}\r\nConnection: close\r\n\r\n`)
      response.resume()
    })
    upstream.on('error', () => socket.end('HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n'))
    upstream.end()
  })
  proxy.listen(port, values.host)
  try {
    await once(proxy, 'listening')
  } catch (error) {
    await app.close()
    throw error
  }
  const stop = async () => {
    proxy.close()
    await Promise.allSettled([app.close(), mac?.then(server => server.close())])
    process.exit(0)
  }
  process.once('SIGINT', stop)
  process.once('SIGTERM', stop)
  console.log(`Team Machine web running at http://${values.host}:${port}`)
} else {
  throw new Error('expected dev, build or export')
}

// the daemon embeds these siblings and the cloud publisher uploads them, so both serve the same bytes
async function precompress(directory: string) {
  const brotli = promisify(brotliCompress)
  const gzip = promisify(gzipCompress)
  const files = (await readdir(directory, { recursive: true, withFileTypes: true }))
    .filter((entry) => entry.isFile() && !/\.(?:br|gz|map)$/.test(entry.name))
    .map((entry) => join(entry.parentPath, entry.name))
  await Promise.all(
    files.map(async (file) => {
      const bytes = await readFile(file)
      if (bytes.length < 1024) return
      const [br, gz] = await Promise.all([
        brotli(bytes, {
          params: {
            [zlibConstants.BROTLI_PARAM_QUALITY]: zlibConstants.BROTLI_MAX_QUALITY,
            [zlibConstants.BROTLI_PARAM_SIZE_HINT]: bytes.length,
          },
        }),
        gzip(bytes, { level: zlibConstants.Z_BEST_COMPRESSION }),
      ])
      // already-compressed images gain nothing, so they stay single-encoded
      if (br.length > bytes.length * 0.9) return
      await Promise.all([writeFile(`${file}.br`, br), writeFile(`${file}.gz`, gz)])
    }),
  )
}
