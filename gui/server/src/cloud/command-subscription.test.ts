import { expect, test } from 'bun:test'

import type { CloudCommandRow } from '../../../features/tm/zeroSchema'
import { startCloudCommandSubscription, type CloudCommandView } from './command-subscription'

function row(commandID: string, createdAt: number): CloudCommandRow {
  return {
    command_id: commandID,
    machine_id: 'machine-a',
    session_id: 'session-a',
    kind: 'send',
    requesting_device_id: 'device-a',
    state: 'pending',
    created_at_ms: createdAt,
    envelope: {
      version: 1,
      suite: 'XChaCha20-Poly1305-HKDF-SHA256',
      network_id: 'fleet-a',
      epoch: 1,
      command_id: commandID,
      machine_id: 'machine-a',
      session_id: 'session-a',
      kind: 'send',
      nonce: 'AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA',
      body: 'a'.repeat(64),
      requesting_device_id: 'device-a',
      issued_at_ms: 1,
      expires_at_ms: 2,
    },
  }
}

test('the command subscription drains ordered changes and retries locally without edge polling', async () => {
  let currentRows = [row('later', 2), row('first', 1)]
  let listener: ((rows: readonly CloudCommandRow[]) => void) | undefined
  let retry: (() => void) | undefined
  let destroyed = false
  const applied: string[] = []
  let failFirst = true
  const view: CloudCommandView = {
    get data() {
      return currentRows
    },
    addListener(next) {
      listener = next
      return () => {
        listener = undefined
      }
    },
    destroy() {
      destroyed = true
    },
  }

  const subscription = startCloudCommandSubscription({
    view,
    processor: {
      async apply(command) {
        if (failFirst) {
          failFirst = false
          throw new Error('daemon restarting')
        }
        applied.push(command.envelope.command_id)
      },
    },
    onError: () => undefined,
    setTimer(callback) {
      retry = callback
      return 1 as unknown as ReturnType<typeof setTimeout>
    },
    clearTimer() {
      retry = undefined
    },
  })

  await Promise.resolve()
  expect(applied).toEqual([])
  expect(retry).toBeDefined()
  retry?.()
  await Promise.resolve()
  await Promise.resolve()
  expect(applied).toEqual(['first', 'later'])

  currentRows = [row('new', 3)]
  listener?.(currentRows)
  await Promise.resolve()
  await Promise.resolve()
  expect(applied).toEqual(['first', 'later', 'new'])

  subscription.stop()
  expect(destroyed).toBe(true)
})

test('a command arriving during application is drained without another change notification', async () => {
  let currentRows = [row('first', 1)]
  let listener: ((rows: readonly CloudCommandRow[]) => void) | undefined
  let releaseFirst: (() => void) | undefined
  let blockedFirst = false
  const applied: string[] = []
  let resolveSecond: (() => void) | undefined
  const appliedSecond = new Promise<void>((resolve) => {
    resolveSecond = resolve
  })
  const view: CloudCommandView = {
    get data() {
      return currentRows
    },
    addListener(next) {
      listener = next
      return () => {
        listener = undefined
      }
    },
    destroy() {},
  }
  const subscription = startCloudCommandSubscription({
    view,
    processor: {
      async apply(command) {
        applied.push(command.envelope.command_id)
        if (command.envelope.command_id === 'first' && !blockedFirst) {
          blockedFirst = true
          await new Promise<void>((resolve) => {
            releaseFirst = resolve
          })
        }
        if (command.envelope.command_id === 'second') resolveSecond?.()
      },
    },
    onError(error) {
      throw error
    },
  })

  await Promise.resolve()
  currentRows = [row('first', 1), row('second', 2)]
  listener?.(currentRows)
  releaseFirst?.()
  await appliedSecond

  expect(applied).toEqual(['first', 'first', 'second'])
  subscription.stop()
})

test('authority callbacks progress independently while ordinary commands keep their order', async () => {
  const first = row('first', 1)
  const later = row('later', 2)
  // the sealed reference kind, rather than the projected row kind, selects
  // the drain. the processor must still authenticate and decrypt the body.
  later.kind = 'worktree-authority'
  const authority = row('authority', 3)
  authority.envelope.kind = 'worktree-authority'
  const secondAuthority = row('authority-2', 4)
  secondAuthority.envelope.kind = 'worktree-authority'
  let rows = [first, later]
  let listener: ((rows: readonly CloudCommandRow[]) => void) | undefined
  const mutationStarted = Promise.withResolvers<void>()
  const authorityStarted = Promise.withResolvers<void>()
  const releaseMutation = Promise.withResolvers<void>()
  const releaseAuthority = Promise.withResolvers<void>()
  const laterApplied = Promise.withResolvers<void>()
  const secondAuthorityApplied = Promise.withResolvers<void>()
  const applied: string[] = []
  const subscription = startCloudCommandSubscription({
    view: {
      get data() { return rows },
      addListener(next) { listener = next; return () => { listener = undefined } },
      destroy() {},
    },
    processor: {
      async apply(command) {
        const id = command.envelope.command_id
        applied.push(id)
        if (id === 'first') {
          mutationStarted.resolve()
          await releaseMutation.promise
        } else if (id === 'authority') {
          authorityStarted.resolve()
          await releaseAuthority.promise
        } else if (id === 'later') laterApplied.resolve()
        else if (id === 'authority-2') secondAuthorityApplied.resolve()
        rows = rows.filter((item) => item.command_id !== id)
      },
    },
    onError(error) { throw error },
  })
  try {
    await mutationStarted.promise
    rows = [...rows, authority, secondAuthority]
    listener?.(rows)
    await authorityStarted.promise
    expect(applied).toEqual(['first', 'authority'])
    releaseAuthority.resolve()
    await secondAuthorityApplied.promise
    expect(applied).toEqual(['first', 'authority', 'authority-2'])
    releaseMutation.resolve()
    await laterApplied.promise
    expect(applied).toEqual(['first', 'authority', 'authority-2', 'later'])
  } finally {
    subscription.stop()
    releaseMutation.resolve()
    releaseAuthority.resolve()
  }
})

test('stopping with authority and ordinary work in flight does not start later rows or retries', async () => {
  const authority = row('authority', 2)
  authority.envelope.kind = 'worktree-authority'
  const started = Promise.withResolvers<void>()
  const release = Promise.withResolvers<void>()
  const applied: string[] = []
  const timers: unknown[] = []
  const subscription = startCloudCommandSubscription({
    view: {
      data: [row('first', 1), authority, row('later', 3)],
      addListener() { return () => {} },
      destroy() {},
    },
    processor: {
      async apply(command) {
        applied.push(command.envelope.command_id)
        if (applied.length === 2) started.resolve()
        await release.promise
        throw new Error('owned fixture stopped')
      },
    },
    onError(error) { throw error },
    setTimer(callback) { timers.push(callback); return 1 as any },
  })
  await started.promise
  subscription.stop()
  release.resolve()
  await Promise.resolve()
  await Promise.resolve()
  expect(applied).toEqual(['first', 'authority'])
  expect(timers).toEqual([])
})
