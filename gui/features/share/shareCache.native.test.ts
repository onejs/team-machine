import { expect, mock, test } from 'bun:test'

const files = new Map<string, Uint8Array>()

class MockDirectory {
  uri: string
  constructor(parent: string, name: string) {
    this.uri = `${parent}/${name}`
  }
  create() {}
}

class MockFile {
  uri: string
  constructor(parent: MockDirectory | string, name: string) {
    this.uri = `${typeof parent === 'string' ? parent : parent.uri}/${name}`
  }
  get exists() { return files.has(this.uri) }
  get size() { return files.get(this.uri)?.byteLength ?? 0 }
  async text() { return new TextDecoder().decode(files.get(this.uri)) }
  create() { files.set(this.uri, new Uint8Array()) }
  writeSync(value: string) { files.set(this.uri, new TextEncoder().encode(value)) }
  delete() { files.delete(this.uri) }
  move(destination: MockFile) {
    files.set(destination.uri, files.get(this.uri)!)
    files.delete(this.uri)
  }
  open() {
    let closed = false
    return {
      writeBytes: async (chunk: Uint8Array) => {
        await Promise.resolve()
        if (closed) throw new Error('Transfer closed the handle before the write completed')
        const previous = files.get(this.uri) ?? new Uint8Array()
        const next = new Uint8Array(previous.byteLength + chunk.byteLength)
        next.set(previous)
        next.set(chunk, previous.byteLength)
        files.set(this.uri, next)
      },
      close() {
        closed = true
      },
    }
  }
}

mock.module('one', () => ({ One: { FileSystem: {
  Directory: MockDirectory,
  File: MockFile,
  Paths: { cache: 'mock-cache' },
  getInfo: async (uri: string) => ({
    exists: files.has(uri),
    size: files.get(uri)?.byteLength ?? 0,
  }),
  readDirectory: async (uri: string) =>
    [...files.keys()]
      .filter((key) => key.startsWith(`${uri}/`))
      .map((key) => ({ name: key.slice(uri.length + 1), uri: key })),
  makeDirectory: async () => {},
  writeFile: async (uri: string, value: string) => {
    files.set(uri, new TextEncoder().encode(value))
  },
  delete: async (uri: string) => {
    files.delete(uri)
  },
} } }))
const { cacheShareFile, cacheShareFileFromStream } = await import('./shareCache.native')

test('refresh after a transient download failure starts a new transfer', async () => {
  const item = { id: 'share-cache-retry', kind: 'file' as const, title: 'clip.mp4', createdAtMs: Date.now() }
  let attempts = 0
  const stream = async ({ write }: { write: (chunk: Uint8Array) => Promise<void> }) => {
    attempts += 1
    if (attempts === 1) throw new Error('shared file read failed: 503')
    await write(new TextEncoder().encode(`attempt-${attempts}`))
  }

  const first = await cacheShareFileFromStream(item, stream)
  expect(new TextDecoder().decode(files.get(first.uri))).toBe('attempt-2')
  const refreshed = await cacheShareFileFromStream(item, stream, { forceRefresh: true })
  expect(attempts).toBe(3)
  expect(new TextDecoder().decode(files.get(refreshed.uri))).toBe('attempt-3')
})

test('streams a URL to the cache and rejects oversized or unsuccessful responses', async () => {
  const originalFetch = globalThis.fetch
  const encoder = new TextEncoder()
  const progress: number[] = []
  try {
    globalThis.fetch = Object.assign(
      async () => new Response(new ReadableStream({
        start(controller) {
          controller.enqueue(encoder.encode('one'))
          controller.enqueue(encoder.encode('two'))
          controller.close()
        },
      }), { headers: { 'content-length': '6' } }),
      { preconnect: originalFetch.preconnect },
    )
    const item = { id: 'stream-url', kind: 'file' as const, title: 'clip.mp4', createdAtMs: 0 }
    const cached = await cacheShareFile(item, 'https://example.invalid/clip', {
      onProgress: (value) => progress.push(value.bytesWritten),
    })
    expect(new TextDecoder().decode(files.get(cached.uri))).toBe('onetwo')
    expect(progress).toEqual([0, 3, 6])

    globalThis.fetch = Object.assign(
      async () => new Response(null, { headers: { 'content-length': '268435457' } }),
      { preconnect: originalFetch.preconnect },
    )
    await expect(cacheShareFile({ ...item, id: 'too-large' }, 'https://example.invalid/large')).rejects.toThrow('256 MB')
    globalThis.fetch = Object.assign(
      async () => new Response('error', { status: 400 }),
      { preconnect: originalFetch.preconnect },
    )
    await expect(cacheShareFile({ ...item, id: 'bad-status' }, 'https://example.invalid/error')).rejects.toThrow('400')
  } finally {
    globalThis.fetch = originalFetch
  }
})
