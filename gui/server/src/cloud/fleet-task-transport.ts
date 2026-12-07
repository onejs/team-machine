import { FLEET_TASK_CONFLICT, type FleetTaskPutV1 } from '../../../features/tm/cloud/fleetTaskProtocol'
import {
  decryptFleetTaskRecord,
  encryptFleetTaskRecord,
} from '../../../features/tm/encryption/fleetTaskEnvelope'
import type { FleetTaskRow } from '../../../features/tm/zeroSchema'
import type { FleetTaskPageQuery, FleetTaskSnapshot, FleetTaskTransport } from './fleet-interface'
import { flushStableCloudTransport, type CloudMutationResult } from './writer-core'

type ResultType = 'unknown' | 'complete' | 'error'

export type FleetTaskView<T> = {
  readonly data: T
  addListener(
    listener: (data: T, resultType: ResultType, error?: { readonly message?: string }) => void,
  ): () => void
  destroy(): void
}

export function createFleetTaskTransport(options: {
  readonly networkID: string
  readonly keyring: { get(epoch: number): Promise<Uint8Array | undefined> }
  readonly currentKey: { readonly epoch: number; readonly key: Uint8Array }
  readonly randomBytes: (length: number) => Uint8Array
  readonly transport: { flush(): Promise<void> }
  readonly byId: (id: string) => FleetTaskView<FleetTaskRow | undefined>
  readonly page: (query: FleetTaskPageQuery) => FleetTaskView<readonly FleetTaskRow[]>
  readonly put: (put: FleetTaskPutV1) => Promise<CloudMutationResult>
}): FleetTaskTransport {
  const snapshot = async (row: FleetTaskRow): Promise<FleetTaskSnapshot> => {
    const key = await options.keyring.get(row.record.epoch)
    if (!key) throw new Error(`content key epoch ${row.record.epoch} is unavailable`)
    return {
      id: row.id,
      project: row.project,
      version: row.version,
      status: row.status,
      ...(row.claimed_by ? { claimed_by: row.claimed_by } : {}),
      updated_at: row.updated_at,
      record: decryptFleetTaskRecord({ envelope: row.record, contentKey: key }),
    }
  }

  return {
    async get(id, deadlineMs, afterVersion) {
      const view = options.byId(id)
      try {
        const changed = (row: FleetTaskRow | undefined) =>
          afterVersion === undefined || (row !== undefined && row.version > afterVersion)
        const row = await completeView(view, options.transport, deadlineMs, changed)
        return row && changed(row) ? await snapshot(row) : undefined
      } finally {
        view.destroy()
      }
    },
    async list(query, deadlineMs) {
      const view = options.page(query)
      try {
        const rows = await completeView(view, options.transport, deadlineMs)
        return Promise.all(rows.map(snapshot))
      } finally {
        view.destroy()
      }
    },
    async put(write) {
      const result = await options.put({
        version: 1,
        task_id: write.id,
        project: write.project,
        base_version: write.base_version,
        status: write.status,
        ...(write.claimed_by === undefined ? {} : { claimed_by: write.claimed_by }),
        updated_at: write.updated_at,
        record: encryptFleetTaskRecord({
          networkID: options.networkID,
          epoch: options.currentKey.epoch,
          contentKey: options.currentKey.key,
          taskID: write.id,
          record: write.record,
          randomBytes: options.randomBytes,
        }),
      })
      if (result.type === 'success') return 'committed'
      if (result.error?.message?.includes(FLEET_TASK_CONFLICT)) return 'conflict'
      throw new Error(`fleet task write failed: ${result.error?.message ?? result.type}`)
    },
  }
}

// wait on the subscribed query after flushing, so the initial row includes writes this writer made.
function completeView<T>(
  view: FleetTaskView<T>,
  transport: { flush(): Promise<void> },
  deadlineMs: number,
  ready: (data: T) => boolean = () => true,
): Promise<T> {
  return new Promise((resolve, reject) => {
    let settled = false
    let flushed = false
    let complete = false
    let unsubscribe: (() => void) | undefined
    const finish = (error?: Error) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      unsubscribe?.()
      if (error) reject(error)
      else resolve(view.data)
    }
    const timer = setTimeout(
      () => finish(complete && flushed
        ? undefined
        : new DOMException('fleet task read did not complete', 'TimeoutError')),
      Math.max(0, deadlineMs - Date.now()),
    )
    unsubscribe = view.addListener((data, resultType, error) => {
      if (resultType === 'error') finish(new Error(error?.message ?? 'fleet task query failed'))
      else if (resultType === 'complete') {
        complete = true
        if (flushed && ready(data)) finish()
      }
    })
    if (settled) {
      unsubscribe()
      return
    }
    flushStableCloudTransport(transport, deadlineMs).then(
      () => {
        flushed = true
        if (complete && ready(view.data)) finish()
      },
      (error: unknown) => finish(error instanceof Error ? error : new Error(String(error))),
    )
  })
}
