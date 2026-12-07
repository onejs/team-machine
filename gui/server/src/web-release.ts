export const WEB_RELEASE_MANIFEST_VERSION = 1
export const CURRENT_WEB_RELEASE_KEY = 'releases/current.json'
export const WEB_RELEASE_PREFIX = 'releases/'

const INDEX_PATH = '/index.html'
const RELEASE_MANIFEST_PATH = '/__tm/release.json'
const WEB_SECURITY_HEADERS = {
  'Content-Security-Policy':
    "default-src 'self'; base-uri 'none'; object-src 'none'; frame-ancestors 'none'; form-action 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; font-src 'self' data:; connect-src 'self' https: wss:",
  'Strict-Transport-Security': 'max-age=31536000; includeSubDomains',
  'X-Content-Type-Options': 'nosniff',
  'Referrer-Policy': 'strict-origin-when-cross-origin',
  'Permissions-Policy': 'camera=(), microphone=(), geolocation=()',
} as const

const PROTECTED_PREFIXES = [
  '/api',
  '/auth',
  '/zero',
  '/ws',
  '/server-tunnel',
  '/enrollment',
  '/enroll',
  '/capability',
  '/command',
  '/bootstrap',
  '/session',
] as const

const PROTECTED_ROUTE_SEGMENTS = new Set([
  'bootstrap',
  'capability',
  'command',
  'enroll',
  'enrollment',
  'enrollments',
  'session',
])
const CLOUD_EDGE_ROUTE_SEGMENTS = new Set([
  'admin',
  'changes',
  'cloud-manifest',
  'command-bodies',
  'connect',
  'encryption',
  'mutate',
  'mutations',
  'notify',
  'pull',
  'push',
  'query',
  'queries',
  'spend',
  'task-writes',
  'wake',
  'wake-token',
])

export type WebReleaseAsset = {
  path: string
  key: string
  sha256: string
  bytes: number
  contentType: string
  compressed?: {
    br?: string
    gzip?: string
  }
}

export type WebReleaseManifest = {
  version: typeof WEB_RELEASE_MANIFEST_VERSION
  kind: 'team-machine-web-release'
  releaseID: string
  buildID: string
  sourceSHA: string
  createdAt: string
  entrypoint: typeof INDEX_PATH
  schema: {
    fingerprint: string
    compatibility: string
  }
  assets: WebReleaseAsset[]
}

export type CurrentWebRelease = {
  version: 1
  releaseID: string
  buildID: string
  sourceSHA: string
  manifestKey: string
  promotedAt: string
}

export type WebReleaseEnvironment = {
  WEB_RELEASES?: R2Bucket
}

/**
 * A current pointer is the only mutable object in the release namespace.
 * Callers must upload every content-addressed object and the manifest before
 * calling this function. R2 replaces one object atomically, so readers see
 * either the previous complete release or this complete pointer.
 */
export async function promoteCurrentWebRelease(
  bucket: R2Bucket,
  release: Omit<CurrentWebRelease, 'version'>,
): Promise<CurrentWebRelease> {
  const pointer = createCurrentWebRelease(release)
  await bucket.put(CURRENT_WEB_RELEASE_KEY, JSON.stringify(pointer), {
    httpMetadata: { contentType: 'application/json; charset=utf-8', cacheControl: 'no-store' },
  })
  return pointer
}

export function createCurrentWebRelease(
  release: Omit<CurrentWebRelease, 'version'>,
): CurrentWebRelease {
  return { version: 1, ...release }
}

export function isProtectedWebPath(pathname: string): boolean {
  if (PROTECTED_PREFIXES.some(
    (prefix) => pathname === prefix || pathname.startsWith(`${prefix}/`),
  )) return true
  return pathname.split('/').filter(Boolean).some((segment) => PROTECTED_ROUTE_SEGMENTS.has(segment))
}

/**
 * Network-scoped Orez routes have to reach the existing authenticated Worker
 * path. They must never be mistaken for an SPA deep link just because their
 * response is not an asset.
 */
export function isCloudNamespacePath(pathname: string): boolean {
  const [, namespace, route] = pathname.split('/')
  if (namespace && PROTECTED_PREFIXES.some((prefix) => prefix.slice(1) === namespace)) return false
  return Boolean(namespace && route && CLOUD_EDGE_ROUTE_SEGMENTS.has(route))
}

export function isBrowserAuthPath(pathname: string): boolean {
  return pathname === '/auth/browser' || pathname.startsWith('/auth/browser/')
}

export function isWebReleasePath(pathname: string): boolean {
  if (isProtectedWebPath(pathname)) return false
  if (pathname === '/' || pathname === RELEASE_MANIFEST_PATH) return true
  return pathname.startsWith('/') && !pathname.startsWith('//')
}

export function isSecretOrForbiddenReleasePath(pathname: string): boolean {
  const normalized = pathname.replaceAll('\\', '/').replace(/^\/+/, '')
  if (!normalized || normalized.split('/').some((part) => part === '.' || part === '..')) return true
  if (normalized.split('/').some((part) => part.startsWith('.'))) return true
  if (normalized.split('/').some((part) => part === 'node_modules')) return true
  if (/(?:^|[-_.])(env|pem|key|p12|pfx|secret|secrets|credential|credentials|token|tokens)(?:$|[-_.])/i.test(normalized)) {
    return true
  }
  return /(?:^|\/)service[-_]?worker(?:\.[^/]+)?$/i.test(normalized)
}

export function contentTypeForPath(pathname: string): string {
  const extension = pathname.slice(pathname.lastIndexOf('.') + 1).toLowerCase()
  switch (extension) {
    case 'html':
      return 'text/html; charset=utf-8'
    case 'js':
    case 'mjs':
      return 'application/javascript; charset=utf-8'
    case 'css':
      return 'text/css; charset=utf-8'
    case 'json':
      return 'application/json; charset=utf-8'
    case 'svg':
      return 'image/svg+xml'
    case 'png':
      return 'image/png'
    case 'jpg':
    case 'jpeg':
      return 'image/jpeg'
    case 'gif':
      return 'image/gif'
    case 'webp':
      return 'image/webp'
    case 'ico':
      return 'image/x-icon'
    case 'woff':
      return 'font/woff'
    case 'woff2':
      return 'font/woff2'
    case 'wasm':
      return 'application/wasm'
    case 'txt':
      return 'text/plain; charset=utf-8'
    default:
      return 'application/octet-stream'
  }
}

export function contentAddressedWebObjectKey(
  buildID: string,
  pathname: string,
  sha256: string,
  encoding?: 'br' | 'gzip',
): string {
  const basename = pathname.slice(pathname.lastIndexOf('/') + 1) || 'index.html'
  return `${WEB_RELEASE_PREFIX}${buildID}/objects/${sha256}/${basename}${encoding ? `.${encoding}` : ''}`
}

export async function serveWebRelease(
  request: Request,
  env: WebReleaseEnvironment,
): Promise<Response | null> {
  const url = new URL(request.url)
  if (isCloudNamespacePath(url.pathname) || isBrowserAuthPath(url.pathname)) return null
  // the terminal document is the public shell; its data has separate authentication.
  const pathname = /^\/session\/[^/]+\/terminal\/?$/.test(url.pathname) ? INDEX_PATH : url.pathname
  if (isProtectedWebPath(pathname)) {
    return webResponse(JSON.stringify({ error: 'authentication required' }), 401, 'application/json; charset=utf-8')
  }
  if (!isWebReleasePath(pathname)) return null
  if (request.method !== 'GET' && request.method !== 'HEAD') {
    return webResponse(JSON.stringify({ error: 'method not allowed' }), 405, 'application/json; charset=utf-8', {
      Allow: 'GET, HEAD',
    })
  }
  if (!env.WEB_RELEASES) {
    return webResponse(JSON.stringify({ error: 'web release storage is unavailable' }), 503, 'application/json; charset=utf-8')
  }

  const current = await readJSON<CurrentWebRelease>(env.WEB_RELEASES, CURRENT_WEB_RELEASE_KEY)
  if (!isCurrentWebRelease(current)) {
    return webResponse(JSON.stringify({ error: 'no web release is promoted' }), 503, 'application/json; charset=utf-8')
  }
  const manifest = await readJSON<WebReleaseManifest>(env.WEB_RELEASES, current.manifestKey)
  if (
    !isWebReleaseManifest(manifest) ||
    manifest.releaseID !== current.releaseID ||
    manifest.buildID !== current.buildID ||
    manifest.sourceSHA !== current.sourceSHA
  ) {
    return webResponse(JSON.stringify({ error: 'promoted web release is invalid' }), 503, 'application/json; charset=utf-8')
  }

  if (pathname === RELEASE_MANIFEST_PATH) {
    return webResponse(JSON.stringify(manifest), 200, 'application/json; charset=utf-8', {
      'Cache-Control': 'no-store',
    }, request.method)
  }

  const requestedPath = pathname === '/' ? INDEX_PATH : pathname
  const asset = manifest.assets.find((candidate) => candidate.path === requestedPath)
  const fallback = !asset && !hasFileExtension(requestedPath)
  if (!asset && !fallback) {
    return webResponse(JSON.stringify({ error: 'asset not found' }), 404, 'application/json; charset=utf-8')
  }
  const selected = asset ?? manifest.assets.find((candidate) => candidate.path === INDEX_PATH)
  if (!selected) {
    return webResponse(JSON.stringify({ error: 'release entrypoint is missing' }), 503, 'application/json; charset=utf-8')
  }
  const acceptEncoding = request.headers.get('accept-encoding') ?? ''
  const encoding = selectEncoding(acceptEncoding, selected.compressed)
  const key = encoding === 'br' ? selected.compressed?.br : encoding === 'gzip' ? selected.compressed?.gzip : selected.key
  if (!key) return webResponse(JSON.stringify({ error: 'release asset variant is missing' }), 503, 'application/json; charset=utf-8')
  const object = await env.WEB_RELEASES.get(key)
  if (!object) return webResponse(JSON.stringify({ error: 'release asset is missing' }), 503, 'application/json; charset=utf-8')
  return assetResponse(object, selected, encoding, request.method)
}

function isWebReleaseManifest(value: unknown): value is WebReleaseManifest {
  if (!value || typeof value !== 'object') return false
  const candidate = value as Partial<WebReleaseManifest>
  return (
    candidate.version === WEB_RELEASE_MANIFEST_VERSION &&
    candidate.kind === 'team-machine-web-release' &&
    typeof candidate.releaseID === 'string' &&
    typeof candidate.buildID === 'string' &&
    typeof candidate.sourceSHA === 'string' &&
    typeof candidate.entrypoint === 'string' &&
    typeof candidate.schema?.fingerprint === 'string' &&
    typeof candidate.schema?.compatibility === 'string' &&
    candidate.entrypoint === INDEX_PATH &&
    Array.isArray(candidate.assets) &&
    candidate.assets.every(isWebReleaseAsset)
  )
}

function isCurrentWebRelease(value: unknown): value is CurrentWebRelease {
  if (!value || typeof value !== 'object') return false
  const candidate = value as Partial<CurrentWebRelease>
  return (
    candidate.version === 1 &&
    typeof candidate.releaseID === 'string' &&
    typeof candidate.buildID === 'string' &&
    typeof candidate.sourceSHA === 'string' &&
    typeof candidate.manifestKey === 'string' &&
    candidate.manifestKey === `${WEB_RELEASE_PREFIX}${candidate.buildID}/manifest.json` &&
    typeof candidate.promotedAt === 'string'
  )
}

function isWebReleaseAsset(value: unknown): value is WebReleaseAsset {
  if (!value || typeof value !== 'object') return false
  const candidate = value as Partial<WebReleaseAsset>
  return (
    typeof candidate.path === 'string' &&
    candidate.path.startsWith('/') &&
    !isProtectedWebPath(candidate.path) &&
    typeof candidate.key === 'string' &&
    candidate.key.startsWith(WEB_RELEASE_PREFIX) &&
    /^[0-9a-f]{64}$/i.test(candidate.sha256 ?? '') &&
    typeof candidate.bytes === 'number' &&
    Number.isSafeInteger(candidate.bytes) &&
    candidate.bytes >= 0 &&
    typeof candidate.contentType === 'string'
  )
}

async function readJSON<T>(bucket: R2Bucket, key: string): Promise<T | null> {
  const object = await bucket.get(key)
  if (!object) return null
  try {
    return JSON.parse(await object.text()) as T
  } catch {
    return null
  }
}

function assetResponse(
  object: R2ObjectBody,
  asset: WebReleaseAsset,
  encoding: 'br' | 'gzip' | undefined,
  method: string,
): Response {
  const headers = new Headers(WEB_SECURITY_HEADERS)
  headers.set('Content-Type', asset.contentType)
  // one names /c/, /assets/ and /one-style-*.css by content hash; documents, client.js and client.css keep their names
  const contentAddressed = /^\/(?:c\/|assets\/|one-style-)/.test(asset.path)
  headers.set('Cache-Control', contentAddressed ? 'public, max-age=31536000, immutable' : 'no-cache')
  headers.set('ETag', object.httpEtag)
  headers.set('Vary', 'Accept-Encoding')
  if (encoding) headers.set('Content-Encoding', encoding)
  return new Response(method === 'HEAD' ? null : object.body, { status: 200, headers })
}

function webResponse(
  body: string,
  status: number,
  contentType: string,
  extraHeaders: Record<string, string> = {},
  method = 'GET',
): Response {
  const headers = new Headers(WEB_SECURITY_HEADERS)
  headers.set('Content-Type', contentType)
  headers.set('Cache-Control', 'no-store')
  for (const [name, value] of Object.entries(extraHeaders)) headers.set(name, value)
  return new Response(method === 'HEAD' ? null : body, { status, headers })
}

function selectEncoding(
  acceptEncoding: string,
  compressed: WebReleaseAsset['compressed'],
): 'br' | 'gzip' | undefined {
  const normalized = acceptEncoding.toLowerCase()
  if (compressed?.br && acceptsEncoding(normalized, 'br')) return 'br'
  if (compressed?.gzip && acceptsEncoding(normalized, 'gzip')) return 'gzip'
  return undefined
}

function acceptsEncoding(header: string, encoding: string): boolean {
  for (const part of header.split(',')) {
    const [name, ...parameters] = part.trim().split(';')
    if (name !== encoding && name !== '*') continue
    const quality = parameters.find((parameter) => parameter.trim().startsWith('q='))?.trim().slice(2)
    return quality === undefined || Number(quality) > 0
  }
  return false
}

function hasFileExtension(pathname: string): boolean {
  const lastPart = pathname.slice(pathname.lastIndexOf('/') + 1)
  return lastPart.includes('.')
}
