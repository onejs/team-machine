import { strict as assert } from 'node:assert'
import { isPermanentPreviewMissError, isPermanentPreviewMissStatus, loadSharePreviewOnce, shareSupportsPreview, type SharePreview } from './sharePreview'

async function main() {
  assert.equal(isPermanentPreviewMissStatus(400), true)
  assert.equal(isPermanentPreviewMissStatus(404), true)
  assert.equal(isPermanentPreviewMissStatus(410), true)
  assert.equal(isPermanentPreviewMissStatus(415), true)
  assert.equal(isPermanentPreviewMissStatus(500), false)
  assert.equal(isPermanentPreviewMissStatus(200), false)

  // Only URL, text/code/markdown and pdf files support /preview; video/image/model/folder skip it.
  assert.equal(shareSupportsPreview({ kind: 'url', title: 'Preview', mimeType: undefined, path: undefined }), true)
  assert.equal(shareSupportsPreview({ kind: 'file', title: 'update.md', mimeType: 'text/markdown', path: 'update.md' }), true)
  assert.equal(shareSupportsPreview({ kind: 'file', title: 'data.json', mimeType: 'application/json', path: 'data.json' }), true)
  assert.equal(shareSupportsPreview({ kind: 'file', title: 'spec.pdf', mimeType: 'application/pdf', path: 'spec.pdf' }), true)
  assert.equal(shareSupportsPreview({ kind: 'file', title: 'demo.mp4', mimeType: 'video/mp4', path: 'demo.mp4' }), true)
  assert.equal(shareSupportsPreview({ kind: 'file', title: 'shot.png', mimeType: 'image/png', path: 'shot.png' }), false)
  assert.equal(shareSupportsPreview({ kind: 'file', title: 'mesh.glb', mimeType: 'model/gltf-binary', path: 'mesh.glb' }), false)
  assert.equal(shareSupportsPreview({ kind: 'folder', title: 'shots', mimeType: undefined, path: 'shots' }), false)

  // Permanent miss (null) is cached so repeated renders never spam 404 requests.
  const cache = new Map<string, SharePreview | null>()
  const inflight = new Map<string, Promise<SharePreview | null>>()
  let calls = 0
  const first = await loadSharePreviewOnce('share:missing', async () => {
    calls++
    return null
  }, cache, inflight)
  const second = await loadSharePreviewOnce('share:missing', async () => {
    calls++
    return { title: 'unexpected', text: '', image: null }
  }, cache, inflight)
  assert.equal(first, null)
  assert.equal(second, null)
  assert.equal(calls, 1)

  // Concurrent requests for the same key share one inflight fetch.
  let concurrentCalls = 0
  const [a, b] = await Promise.all([
    loadSharePreviewOnce('share:ok', async () => {
      concurrentCalls++
      return { title: 'Report', text: 'Summary', image: null }
    }, cache, inflight),
    loadSharePreviewOnce('share:ok', async () => {
      concurrentCalls++
      return { title: 'Report 2', text: 'Summary', image: null }
    }, cache, inflight),
  ])
  assert.equal(concurrentCalls, 1)
  assert.equal(a?.title, 'Report')
  assert.equal(b?.title, 'Report')

  // Transient errors clear inflight without poisoning the cache, allowing retry.
  let transientCalls = 0
  await assert.rejects(() =>
    loadSharePreviewOnce('share:flaky', async () => {
      transientCalls++
      throw new Error('HTTP 503')
    }, cache, inflight),
  )
  const recovered = await loadSharePreviewOnce('share:flaky', async () => {
    transientCalls++
    return { title: 'Recovered', text: '', image: null }
  }, cache, inflight)
  assert.equal(transientCalls, 2)
  assert.equal(recovered?.title, 'Recovered')

  assert.equal(isPermanentPreviewMissError(new Error('HTTP 404')), true)
  assert.equal(isPermanentPreviewMissError(new Error('HTTP 503')), false)

  console.log('sharePreview.test.ts: ok')
}

await main()
