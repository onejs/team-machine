import { useEffect, useState, useSyncExternalStore } from 'react'
import { One } from 'one'
import { envValue } from '../env'
import type { CloudZeroConnection } from '../cloud/cloudZeroTarget'
import { recordDiagnosticEvent } from '../diagnostics'
import { nowMs } from '../now'
import { createNativeTeamMachineZero } from './createNativeTeamMachineZero.native'

export const nativeZeroEnabled = envValue('VITE_TM_NATIVE_ZERO') !== '0'

const REPLICA_RESET_GUARD_MS = 10_000
const OPEN_RETRY_MIN_MS = 1_000
const OPEN_RETRY_MAX_MS = 15_000

type Client = Awaited<ReturnType<typeof createNativeTeamMachineZero>>
type Entry = {
  promise: Promise<Client>
  owners: number
  client?: Client
  epochKey: string
  storeEpoch: number
  lockKey: string
}
type Target = Omit<
  Parameters<typeof createNativeTeamMachineZero>[0],
  'onError' | 'onReplicaReset' | 'storeEpoch'
> & { generation: number }
const cacheKey = Symbol.for('team-machine.native-zero.clients')
const clients: Map<string, Entry> = Reflect.get(globalThis, cacheKey) ?? new Map()
Reflect.set(globalThis, cacheKey, clients)

const closeLockKey = Symbol.for('team-machine.native-zero.pending-closes')
const pendingCloseByStore: Map<string, Promise<void>> =
  Reflect.get(globalThis, closeLockKey) ?? new Map()
Reflect.set(globalThis, closeLockKey, pendingCloseByStore)

const storeEpochs = new Map<string, number>()
const lastReplicaResetByEpochKey = new Map<string, number>()
const storeEpochListeners = new Set<() => void>()
const retryKickListeners = new Set<() => void>()

function readStoreEpoch(key: string): number {
  let epoch = storeEpochs.get(key)
  if (epoch === undefined) {
    epoch = Number(One.Storage.getItem(key)) || 0
    storeEpochs.set(key, epoch)
  }
  return epoch
}

function storeEpochKey({ storageKey, cloud }: Pick<Target, 'storageKey' | 'cloud'>) {
  return cloud
    ? `team-machine:zero-store-epoch:${storageKey}:${cloud.origin}:${cloud.deviceID}`
    : `team-machine:zero-store-epoch:${storageKey}`
}

function storeLockKey({ storageKey, cloud }: Pick<Target, 'storageKey' | 'cloud'>, storeEpoch: number) {
  return JSON.stringify([storageKey, cloud?.origin, cloud?.networkID, cloud?.deviceID, storeEpoch])
}

function subscribeStoreEpoch(listener: () => void) {
  storeEpochListeners.add(listener)
  return () => { storeEpochListeners.delete(listener) }
}

function targetKey({ server, storageKey, cloud, generation }: Target, storeEpoch: number) {
  return JSON.stringify([server, storageKey, cloud?.deviceID, generation, storeEpoch])
}

function bumpStoreEpoch(epochKey: string, expectedEpoch?: number, force = false): boolean {
  const currentEpoch = readStoreEpoch(epochKey)
  if (expectedEpoch !== undefined && currentEpoch !== expectedEpoch) return false
  const now = nowMs()
  const last = lastReplicaResetByEpochKey.get(epochKey) ?? 0
  if (!force && now - last < REPLICA_RESET_GUARD_MS) {
    recordDiagnosticEvent('zero.native.replica_reset_suppressed', { storeEpoch: currentEpoch })
    return false
  }
  lastReplicaResetByEpochKey.set(epochKey, now)
  const nextEpoch = currentEpoch + 1
  One.Storage.setItem(epochKey, String(nextEpoch))
  storeEpochs.set(epochKey, nextEpoch)
  recordDiagnosticEvent('zero.native.daemon_replica_reset', { storeEpoch: currentEpoch, nextEpoch })
  for (const listener of [...storeEpochListeners]) listener()
  return true
}

export function rotateActiveNativeZeroEpochs(force = false): boolean {
  const seen = new Set<string>()
  let rotated = false
  for (const entry of [...clients.values()]) {
    if (entry.owners <= 0 || seen.has(entry.epochKey)) continue
    seen.add(entry.epochKey)
    if (bumpStoreEpoch(entry.epochKey, entry.storeEpoch, force)) {
      entry.client?.setOnline(false)
      rotated = true
    }
  }
  return rotated
}

export function kickNativeZeroRetry(): void {
  for (const listener of [...retryKickListeners]) listener()
}

export function acquireNativeZero(target: Target) {
  const epochKey = storeEpochKey(target)
  const storeEpoch = readStoreEpoch(epochKey)
  const key = targetKey(target, storeEpoch)
  const lockKey = storeLockKey(target, storeEpoch)
  let entry = clients.get(key)
  if (entry?.client?.closed) {
    clients.delete(key)
    entry = undefined
  }
  if (!entry) {
    const resetReplica = () => {
      if (!created.owners || clients.get(key) !== created) return
      // keep the old journal without replaying writes whose delivery is unknown.
      if (bumpStoreEpoch(epochKey, storeEpoch)) {
        created.client?.setOnline(false)
      }
    }
    const open = async () => {
      // serialize close -> open on the same sqlite store across route failovers.
      // a re-key releases the old entry in the same commit, and release() registers
      // its close from a microtask queued before this one, so yield once first.
      await new Promise<void>((resolve) => queueMicrotask(resolve))
      const pendingClose = pendingCloseByStore.get(lockKey)
      if (pendingClose) await pendingClose.catch(() => {})
      return createNativeTeamMachineZero({
        ...target,
        storeEpoch,
        onError(error) {
          const message = error instanceof Error ? error.message : String(error)
          recordDiagnosticEvent('zero.native.error', { message })
          if (
            message.startsWith('CLIENT_STATE_NOT_FOUND:') ||
            message.startsWith('mutation acknowledgement is outside the client journal')
          ) resetReplica()
        },
        onReplicaReset: resetReplica,
      })
    }
    const created: Entry = {
      owners: 0,
      epochKey,
      storeEpoch,
      lockKey,
      promise: open(),
    }
    entry = created
    void created.promise.then(
      (client) => { created.client = client },
      (error) => {
        if (clients.get(key) === created) clients.delete(key)
        recordDiagnosticEvent('zero.native.open_failed', {
          message: error instanceof Error ? error.message : String(error),
        })
      },
    )
    clients.set(key, entry)
  }
  const owned = entry
  owned.owners++
  return {
    entry: owned,
    release() {
      owned.owners--
      queueMicrotask(() => {
        if (owned.owners !== 0 || clients.get(key) !== owned) return
        clients.delete(key)
        const closeTask = owned.promise.then(
          (client) => { if (!client.closed) return client.close() },
          () => {},
        ).catch(console.error)
        pendingCloseByStore.set(owned.lockKey, closeTask)
        void closeTask.finally(() => {
          if (pendingCloseByStore.get(owned.lockKey) === closeTask) {
            pendingCloseByStore.delete(owned.lockKey)
          }
        })
      })
    },
  }
}

export function useNativeZero(options: {
  enabled: boolean
  server: string
  storageKey: string
  auth?: string
  cloud?: CloudZeroConnection | null
  generation: number
}) {
  const { enabled, server, storageKey, auth, cloud, generation } = options
  const target = { server, storageKey, auth, cloud: cloud ?? undefined, generation }
  const epochKey = enabled ? storeEpochKey(target) : undefined
  const storeEpoch = useSyncExternalStore(
    subscribeStoreEpoch,
    () => epochKey ? readStoreEpoch(epochKey) : 0,
  )
  const key = enabled ? targetKey(target, storeEpoch) : undefined
  const [ready, setReady] = useState<{ key: string; client: Client } | undefined>(() => {
    if (!key) return
    const client = clients.get(key)?.client
    if (client) return { key, client }
  })
  const [retryState, setRetryState] = useState<{ key: string | undefined; nonce: number }>({
    key: undefined,
    nonce: 0,
  })
  const retryNonce = retryState.key === key ? retryState.nonce : 0
  useEffect(() => {
    if (!key) return
    let live = true
    let retryTimer: ReturnType<typeof setTimeout> | undefined
    let waitingRetry = false
    const triggerRetryNow = () => {
      if (!live || !waitingRetry) return
      waitingRetry = false
      if (retryTimer !== undefined) {
        clearTimeout(retryTimer)
        retryTimer = undefined
      }
      setRetryState((prev) => ({
        key,
        nonce: prev.key === key ? prev.nonce + 1 : 1,
      }))
    }
    retryKickListeners.add(triggerRetryNow)
    const { entry: owned, release } = acquireNativeZero(target)
    void owned.promise.then(
      (client) => {
        if (!live) return
        setReady({ key, client })
      },
      () => {
        if (!live) return
        waitingRetry = true
        const delayMs = Math.min(OPEN_RETRY_MAX_MS, OPEN_RETRY_MIN_MS * 2 ** Math.min(retryNonce, 4))
        retryTimer = setTimeout(triggerRetryNow, delayMs)
      },
    )
    return () => {
      live = false
      waitingRetry = false
      retryKickListeners.delete(triggerRetryNow)
      if (retryTimer !== undefined) clearTimeout(retryTimer)
      release()
    }
  }, [key, retryNonce])
  const client = ready?.key === key ? ready?.client : undefined
  return client && !client.closed ? client : undefined
}
