import { describe, expect, test } from 'bun:test'
import {
  CURRENT_WEB_RELEASE_KEY,
  contentTypeForPath,
  isBrowserAuthPath,
  isCloudNamespacePath,
  isProtectedWebPath,
  isSecretOrForbiddenReleasePath,
  promoteCurrentWebRelease,
  serveWebRelease,
  type WebReleaseAsset,
  type WebReleaseManifest,
} from './web-release'

type StoredObject = { body: Uint8Array; contentType?: string; httpEtag: string }

function fakeBucket() {
  const objects = new Map<string, StoredObject>()
  return {
    objects,
    bucket: {
      async put(key: string, value: string | Uint8Array) {
        const body = typeof value === 'string' ? new TextEncoder().encode(value) : value
        objects.set(key, { body, httpEtag: `"${key}"` })
      },
      async get(key: string) {
        const stored = objects.get(key)
        if (!stored) return null
        return {
          body: new ReadableStream({
            start(controller) {
              controller.enqueue(stored.body)
              controller.close()
            },
          }),
          httpEtag: stored.httpEtag,
          text: async () => new TextDecoder().decode(stored.body),
        }
      },
    } as any,
  }
}

const assets: WebReleaseAsset[] = [
  {
    path: '/index.html',
    key: 'releases/build-1/objects/html/index.html',
    sha256: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    bytes: 10,
    contentType: 'text/html; charset=utf-8',
  },
  {
    path: '/assets/app-a1.js',
    key: 'releases/build-1/objects/js/app-a1.js',
    sha256: 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
    bytes: 10,
    contentType: 'application/javascript; charset=utf-8',
    compressed: {
      br: 'releases/build-1/objects/js/app-a1.js.br',
      gzip: 'releases/build-1/objects/js/app-a1.js.gz',
    },
  },
]

function manifest(): WebReleaseManifest {
  return {
    version: 1,
    kind: 'team-machine-web-release',
    releaseID: 'release-1',
    buildID: 'build-1',
    sourceSHA: 'source-sha',
    createdAt: '2026-08-23T00:00:00.000Z',
    entrypoint: '/index.html',
    schema: { fingerprint: 'zsf1-test', compatibility: 'team-machine-zero-v1' },
    assets,
  }
}

async function seededBucket() {
  const result = fakeBucket()
  await result.bucket.put(CURRENT_WEB_RELEASE_KEY, JSON.stringify({
    version: 1,
    releaseID: 'release-1',
    buildID: 'build-1',
    sourceSHA: 'source-sha',
    manifestKey: 'releases/build-1/manifest.json',
    promotedAt: '2026-08-23T00:00:00.000Z',
  }))
  await result.bucket.put('releases/build-1/manifest.json', JSON.stringify(manifest()))
  await result.bucket.put(assets[0].key, '<html>shell</html>')
  await result.bucket.put(assets[1].key, 'console.log("plain")')
  await result.bucket.put(assets[1].compressed!.br!, 'brotli')
  await result.bucket.put(assets[1].compressed!.gzip!, 'gzip')
  return result
}

describe('web release edge route', () => {
  test('serves the unauthenticated shell and deep-link fallback with security headers', async () => {
    const { bucket } = await seededBucket()
    const response = await serveWebRelease(new Request('https://cloud.example/teams/one'), { WEB_RELEASES: bucket })

    expect(response?.status).toBe(200)
    expect(await response?.text()).toBe('<html>shell</html>')
    expect(response?.headers.get('cache-control')).toBe('no-cache')
    expect(response?.headers.get('strict-transport-security')).toContain('max-age=31536000')
    expect(response?.headers.get('content-security-policy')).toContain("default-src 'self'")
  })

  test('serves the release shell on direct terminal navigation', async () => {
    const { bucket } = await seededBucket()
    const response = await serveWebRelease(
      new Request('https://cloud.example/session/probe1/terminal', {
        headers: { accept: 'text/html', cookie: '__Host-tm_session=browser-session' },
      }),
      { WEB_RELEASES: bucket },
    )

    expect(response?.status).toBe(200)
    expect(response?.headers.get('content-type')).toBe('text/html; charset=utf-8')
    expect(response?.headers.get('cache-control')).toBe('no-cache')
    expect(await response?.text()).toBe('<html>shell</html>')
  })

  test('selects Brotli for hashed assets and marks them immutable', async () => {
    const { bucket } = await seededBucket()
    const response = await serveWebRelease(
      new Request('https://cloud.example/assets/app-a1.js', { headers: { 'accept-encoding': 'gzip, br' } }),
      { WEB_RELEASES: bucket },
    )

    expect(response?.status).toBe(200)
    expect(response?.headers.get('content-encoding')).toBe('br')
    expect(response?.headers.get('content-type')).toBe('application/javascript; charset=utf-8')
    expect(response?.headers.get('cache-control')).toContain('immutable')
    expect(await response?.text()).toBe('brotli')
  })

  test('does not select a compression variant explicitly disabled by q=0', async () => {
    const { bucket } = await seededBucket()
    const response = await serveWebRelease(
      new Request('https://cloud.example/assets/app-a1.js', { headers: { 'accept-encoding': 'br;q=0, gzip;q=0' } }),
      { WEB_RELEASES: bucket },
    )

    expect(response?.headers.get('content-encoding')).toBe(null)
    expect(await response?.text()).toBe('console.log("plain")')
  })

  test('fails closed for protected paths instead of returning the SPA shell', async () => {
    const { bucket } = await seededBucket()
    for (const path of ['/api/cloud/identity', '/zero/pull', '/enrollment/request', '/capability/open', '/command', '/session/abc', '/session/abc/terminal/input', '/bootstrap']) {
      const response = await serveWebRelease(new Request(`https://cloud.example${path}`), { WEB_RELEASES: bucket })
      expect(response?.status).toBe(401)
      expect(await response?.text()).not.toContain('shell')
    }
    expect(await serveWebRelease(new Request('https://cloud.example/auth/browser/exchange'), { WEB_RELEASES: bucket })).toBe(null)
  })

  test('leaves network-scoped cloud routes to the authenticated Worker path', async () => {
    const { bucket } = await seededBucket()
    // every route a client opens under a network namespace. wake was missing
    // here once: the WebSocket fell through to R2, answered 503 'no web release
    // is promoted', and the client's reconnect billed 1.94M R2 reads for it.
    for (const route of ['cloud-manifest', 'command-bodies', 'pull', 'push', 'wake', 'wake-token', 'notify', 'changes', 'query', 'mutate', 'spend', 'admin/sql']) {
      expect(isCloudNamespacePath(`/net-example/${route}`)).toBe(true)
      expect(
        await serveWebRelease(new Request(`https://cloud.example/net-example/${route}`), { WEB_RELEASES: bucket }),
      ).toBe(null)
    }
    expect(
      await serveWebRelease(new Request('https://cloud.example/net-example/encryption/enrollments'), { WEB_RELEASES: bucket }),
    ).toBe(null)
  })

  test('promotes only one complete current pointer object', async () => {
    const { bucket, objects } = fakeBucket()
    const pointer = await promoteCurrentWebRelease(bucket, {
      releaseID: 'release-1',
      buildID: 'build-1',
      sourceSHA: 'source-sha',
      manifestKey: 'releases/build-1/manifest.json',
      promotedAt: '2026-08-23T00:00:00.000Z',
    })
    expect(pointer.version).toBe(1)
    expect(objects.has(CURRENT_WEB_RELEASE_KEY)).toBe(true)
    expect(JSON.parse(new TextDecoder().decode(objects.get(CURRENT_WEB_RELEASE_KEY)!.body)).manifestKey).toBe(
      'releases/build-1/manifest.json',
    )
  })
})

describe('web release safety contracts', () => {
  test('excludes secrets, dotfiles, and service workers from a public release', () => {
    for (const path of ['.env', '.env.production', 'credentials.json', 'private-key.pem', 'config.secret', 'service-worker.js', '.vite/manifest.json']) {
      expect(isSecretOrForbiddenReleasePath(path)).toBe(true)
    }
    expect(isSecretOrForbiddenReleasePath('assets/app-a1.js')).toBe(false)
  })

  test('keeps route protection and MIME decisions centralized', () => {
    expect(isProtectedWebPath('/api/cloud/rows')).toBe(true)
    expect(isProtectedWebPath('/projects/one')).toBe(false)
    expect(isBrowserAuthPath('/auth/browser/exchange')).toBe(true)
    expect(contentTypeForPath('/assets/app.js')).toBe('application/javascript; charset=utf-8')
    expect(contentTypeForPath('/assets/font.woff2')).toBe('font/woff2')
  })
})
