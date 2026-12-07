import { expect, test } from 'bun:test'
import { mkdtemp, rm, stat } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import {
  CAPABILITY_REPLAY_RETENTION_MS,
  mintCapabilityGrant,
} from '../../../features/tm/cloud/capabilityGrant'
import { CAPABILITY_GRANT_LEDGER_RETENTION_MS } from '../../../features/tm/cloud/capabilityMiddleware'
import { encodeBase64URL } from '../../../features/tm/encryption/encoding'
import { createSQLiteCapabilityStateStore } from './capability-replay-store'

const grantA = encodeBase64URL(new Uint8Array(32).fill(1))
const grantB = encodeBase64URL(new Uint8Array(32).fill(2))
const nonceA = encodeBase64URL(new Uint8Array(16).fill(3))
const nonceB = encodeBase64URL(new Uint8Array(16).fill(4))
const issuedAtMs = 100_000

function replayEntry(grantMac: string, nonce: string, nowMs = issuedAtMs) {
  return {
    grantMac,
    nonce,
    issuedAtMs: nowMs,
    nowMs,
    replayUntilMs: nowMs + CAPABILITY_REPLAY_RETENTION_MS,
  }
}

test('SQLite capability replay state survives a sidecar restart', async () => {
  const root = await mkdtemp(join(tmpdir(), 'agentbus-capability-replay-'))
  const path = join(root, 'replay.sqlite')
  try {
    const first = createSQLiteCapabilityStateStore({ path })
    first.consume(replayEntry(grantA, nonceA))
    first.close()

    const restarted = createSQLiteCapabilityStateStore({ path })
    expect(() =>
      restarted.consume(replayEntry(grantA, nonceA)),
    ).toThrow('already used')
    restarted.close()
    expect((await stat(path)).mode & 0o077).toBe(0)
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

test('SQLite capability clock refuses a backward step after restart', async () => {
  const root = await mkdtemp(join(tmpdir(), 'agentbus-capability-clock-'))
  const path = join(root, 'state.sqlite')
  try {
    const first = createSQLiteCapabilityStateStore({ path })
    first.consume(replayEntry(grantA, nonceA))
    first.close()

    const restarted = createSQLiteCapabilityStateStore({ path })
    expect(() =>
      restarted.consume({
        ...replayEntry(grantB, nonceB),
        issuedAtMs: issuedAtMs - 1,
        nowMs: issuedAtMs - 1,
        replayUntilMs: issuedAtMs + CAPABILITY_REPLAY_RETENTION_MS - 1,
      }),
    ).toThrow('clock moved backward')
    restarted.close()
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

test('SQLite replay identity is grant MAC plus nonce and capacity never evicts', async () => {
  const root = await mkdtemp(join(tmpdir(), 'agentbus-capability-replay-'))
  const path = join(root, 'replay.sqlite')
  try {
    const store = createSQLiteCapabilityStateStore({ path, capacity: 2 })
    store.consume(replayEntry(grantA, nonceA))
    store.consume(replayEntry(grantB, nonceA))
    expect(() => store.consume(replayEntry(grantA, nonceB))).toThrow(
      'at capacity',
    )
    expect(() => store.consume(replayEntry(grantA, nonceA))).toThrow(
      'already used',
    )
    store.close()
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

test('SQLite replay state expires only after the full proof window', async () => {
  const root = await mkdtemp(join(tmpdir(), 'agentbus-capability-replay-'))
  const path = join(root, 'replay.sqlite')
  try {
    const store = createSQLiteCapabilityStateStore({ path })
    store.consume(replayEntry(grantA, nonceA))
    store.prune(issuedAtMs + CAPABILITY_REPLAY_RETENTION_MS - 1)
    expect(() => store.consume({
      ...replayEntry(grantA, nonceA),
      nowMs: issuedAtMs + CAPABILITY_REPLAY_RETENTION_MS - 1,
    })).toThrow(
      'already used',
    )
    store.prune(issuedAtMs + CAPABILITY_REPLAY_RETENTION_MS)
    expect(() =>
      store.consume(replayEntry(grantA, nonceA, issuedAtMs + CAPABILITY_REPLAY_RETENTION_MS)),
    ).not.toThrow()
    store.close()
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

test('SQLite grant ledger returns the atomic winner across independent stores', async () => {
  const root = await mkdtemp(join(tmpdir(), 'agentbus-capability-grant-'))
  const path = join(root, 'state.sqlite')
  try {
    const first = createSQLiteCapabilityStateStore({ path, now: () => issuedAtMs })
    const second = createSQLiteCapabilityStateStore({ path, now: () => issuedAtMs })
    const grant1 = capabilityGrant(1)
    const grant2 = capabilityGrant(2)
    expect(first.putIfAbsent('command-1', grant1)).toEqual(grant1)
    expect(second.putIfAbsent('command-1', grant2)).toEqual(grant1)
    first.close()
    expect(second.get('command-1')).toEqual(grant1)
    second.close()
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

test('SQLite grant ledger refuses at capacity without replacing a winner', async () => {
  const root = await mkdtemp(join(tmpdir(), 'agentbus-capability-grant-'))
  const path = join(root, 'state.sqlite')
  try {
    const store = createSQLiteCapabilityStateStore({
      path,
      capacity: 2,
      now: () => issuedAtMs,
    })
    const grant1 = capabilityGrant(1)
    const grant2 = capabilityGrant(2)
    store.putIfAbsent('command-1', grant1)
    store.putIfAbsent('command-2', grant2)
    expect(() => store.putIfAbsent('command-3', capabilityGrant(3))).toThrow('at capacity')
    expect(store.putIfAbsent('command-1', capabilityGrant(4))).toEqual(grant1)
    store.close()
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

test('SQLite grant ledger survives restart for the full maximum grant lifetime', async () => {
  const root = await mkdtemp(join(tmpdir(), 'agentbus-capability-grant-'))
  const path = join(root, 'state.sqlite')
  let nowMs = issuedAtMs
  try {
    const grant = capabilityGrant(1)
    const first = createSQLiteCapabilityStateStore({ path, now: () => nowMs })
    first.putIfAbsent('command-1', grant)
    first.consume(replayEntry(grant.mac, nonceA))
    nowMs += CAPABILITY_REPLAY_RETENTION_MS + 1
    first.prune(nowMs)
    expect(first.get('command-1')).toEqual(grant)
    first.close()

    nowMs = issuedAtMs + CAPABILITY_GRANT_LEDGER_RETENTION_MS
    const retained = createSQLiteCapabilityStateStore({ path, now: () => nowMs })
    expect(retained.get('command-1')).toEqual(grant)
    retained.close()

    nowMs += 1
    const expired = createSQLiteCapabilityStateStore({ path, now: () => nowMs })
    expect(expired.get('command-1')).toBeUndefined()
    expired.close()
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

test('SQLite grant ledger refuses a grant already past durable retention', async () => {
  const root = await mkdtemp(join(tmpdir(), 'agentbus-capability-grant-'))
  const path = join(root, 'state.sqlite')
  try {
    const store = createSQLiteCapabilityStateStore({
      path,
      now: () => issuedAtMs + CAPABILITY_GRANT_LEDGER_RETENTION_MS + 1,
    })
    expect(() => store.putIfAbsent('command-1', capabilityGrant(1))).toThrow(
      'past its ledger retention window',
    )
    expect(store.get('command-1')).toBeUndefined()
    store.close()
  } finally {
    await rm(root, { recursive: true, force: true })
  }
})

function capabilityGrant(seed: number) {
  return mintCapabilityGrant({
    networkID: 'network-1',
    epoch: 1,
    grantID: `grant-${seed}`,
    machineID: 'machine-1',
    sessionID: 'session-1',
    scope: { methods: ['GET'], path_prefix: '/sessions/session-1/' },
    deviceKeyFingerprint: encodeBase64URL(new Uint8Array(32).fill(9)),
    machineGrantSecret: new Uint8Array(32).fill(7),
    issuedAtMs,
    lifetimeMs: 1,
    randomBytes: (length) => new Uint8Array(length).fill(seed),
  })
}
