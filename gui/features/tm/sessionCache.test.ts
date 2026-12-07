import assert from 'node:assert/strict'
import { SESSION_CACHE_VERSION, type SessionCacheSnapshot } from './sessionCacheModel'

async function check() {
  const key = 'agentbus:session-cache'
  const storage = new Map<string, string>()
  ;(globalThis as { window?: unknown }).window = { localStorage: {
    getItem: (k: string) => storage.get(k) ?? null,
    setItem: (k: string, v: string) => storage.set(k, v),
    removeItem: (k: string) => storage.delete(k),
  } }
  const snapshot: SessionCacheSnapshot = {
    version: SESSION_CACHE_VERSION, savedAtMs: 111, activityBySession: { sample: [] }, messagesBySession: {},
  }
  const { clearSessionCache, hydrateSessionCache, readSessionCache, writeSessionCache } = await import('./sessionCache')
  storage.set(key, JSON.stringify({ scope: 'A', snapshot }))
  assert.deepEqual(await hydrateSessionCache('A'), snapshot)
  writeSessionCache('A', { ...snapshot, savedAtMs: 222 })
  assert.equal(readSessionCache('A')?.savedAtMs, 222)
  assert.equal(await hydrateSessionCache('B'), null)
  writeSessionCache('A', snapshot)
  assert.equal(readSessionCache('B'), null)
  writeSessionCache('B', snapshot)
  await clearSessionCache()
  assert.equal(storage.has(key), false)
  storage.set(key, JSON.stringify(snapshot))
  assert.equal(await hydrateSessionCache('B'), null)
}

await check()
