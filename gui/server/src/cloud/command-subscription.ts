import type { CloudCommandRow } from '../../../features/tm/zeroSchema'
import { flushStableCloudTransport } from './writer-core'

const RETRY_DELAYS_MS = [1_000, 5_000, 30_000, 60_000] as const

type AddressedCloudCommandReference = Pick<CloudCommandRow, 'requesting_device_id' | 'envelope'>

export type CloudCommandView = {
  readonly data: readonly CloudCommandRow[]
  addListener(listener: (rows: readonly CloudCommandRow[]) => void): () => void
  destroy(): void
}

export type CloudCommandResultView = {
  readonly data: CloudCommandRow | undefined
  addListener(
    listener: (
      row: CloudCommandRow | undefined,
      resultType: 'unknown' | 'complete' | 'error',
      error?: { readonly message?: string },
    ) => void,
  ): () => void
  destroy(): void
}

export function readCloudCommandView(options: {
  readonly view: CloudCommandResultView
  readonly transport: { flush(): Promise<void> }
  readonly deadlineMs: number
  readonly waitForTerminal: boolean
}): Promise<CloudCommandRow | undefined> {
  return new Promise((resolve, reject) => {
    let settled = false
    let refreshError: Error | undefined
    let unsubscribe: (() => void) | undefined
    const finish = (row: CloudCommandRow | undefined, error?: Error) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      unsubscribe?.()
      options.view.destroy()
      if (error) reject(error)
      else resolve(row)
    }
    const inspect = (
      row: CloudCommandRow | undefined,
      resultType: 'unknown' | 'complete' | 'error',
      error?: { readonly message?: string },
    ) => {
      if (resultType === 'error') {
        finish(row, new Error(error?.message ?? 'cloud command subscription failed'))
      } else if (resultType === 'complete') {
        refreshError = undefined
        if (!options.waitForTerminal || (row !== undefined && row.state !== 'pending')) {
          finish(row)
        }
      }
    }
    const timer = setTimeout(
      () => finish(options.view.data, refreshError ?? (
        options.waitForTerminal
          ? undefined
          : new DOMException('cloud command receipt lookup did not complete', 'TimeoutError')
      )),
      Math.max(0, options.deadlineMs - Date.now()),
    )
    unsubscribe = options.view.addListener(inspect)
    if (settled) {
      unsubscribe()
      return
    }
    // A result query can be installed after this writer already pushed both
    // the command and its acknowledgement. Flush ships the desired-query
    // change and pulls the durable row instead of waiting for the safety poll.
    void flushStableCloudTransport(options.transport, options.deadlineMs).catch(
      (error) => {
        // a failed refresh says nothing about command application. Zero
        // reconnects its transport and retains this query; keep listening for
        // the durable receipt until the caller's existing deadline. A query
        // error still fails immediately, and an unrecovered refresh still
        // reports its error at the deadline rather than implying absence.
        refreshError = error instanceof Error ? error : new Error('cloud command pull failed')
      },
    )
  })
}

export function startCloudCommandSubscription(options: {
  readonly view: CloudCommandView
  readonly processor: { apply(item: AddressedCloudCommandReference): Promise<void> }
  readonly onError: (error: unknown) => void
  readonly setTimer?: typeof setTimeout
  readonly clearTimer?: typeof clearTimeout
}) {
  const setTimer = options.setTimer ?? setTimeout
  const clearTimer = options.clearTimer ?? clearTimeout
  let rows = options.view.data
  let stopped = false
  // creation can wait on git, hydration or a harness. independent launches
  // and authority callbacks must still reach the same authenticated processor.
  // session controls retain their order in the ordinary drain. a grant mint
  // touches no session, so it must not wait behind a stalled daemon call or
  // that drain's backoff: a late grant makes every route probe fail at once.
  const independent = (row: CloudCommandRow) =>
    row.envelope?.kind === 'capability-request' ||
    row.envelope?.kind === 'machine-capability-request' ||
    row.envelope?.kind === 'spawn' ||
    row.envelope?.kind === 'worktree-create' ||
    row.envelope?.kind === 'worktree-review' ||
    row.envelope?.kind === 'worktree-spawn'
  const createDrain = (accept: (row: CloudCommandRow) => boolean) => {
    let disposed = false
    let running = false
    let reschedule = false
    let retryIndex = 0
    let retryTimer: ReturnType<typeof setTimeout> | undefined

    const schedule = () => {
      if (stopped || disposed) return
      if (running) {
        reschedule = true
        return
      }
      running = true
      void (async () => {
        try {
          for (const row of rows.filter(accept).sort(compareCommands)) {
            if (stopped || disposed) break
            if (row.state !== 'pending') continue
            await options.processor.apply(addressedCommand(row))
          }
          retryIndex = 0
        } catch (error) {
          if (stopped || disposed) return
          options.onError(error)
          const delay = RETRY_DELAYS_MS[Math.min(retryIndex, RETRY_DELAYS_MS.length - 1)]
          retryIndex += 1
          retryTimer = setTimer(() => {
            retryTimer = undefined
            schedule()
          }, delay)
        } finally {
          running = false
          if (reschedule) {
            reschedule = false
            if (retryTimer) {
              clearTimer(retryTimer)
              retryTimer = undefined
            }
            schedule()
          }
        }
      })()
    }

    return {
      schedule,
      get running() {
        return running
      },
      stop() {
        if (retryTimer) clearTimer(retryTimer)
        retryTimer = undefined
      },
      dispose() {
        disposed = true
        if (retryTimer) clearTimer(retryTimer)
        retryTimer = undefined
      },
    }
  }
  const drains = [
    createDrain((row) => !independent(row) && row.envelope?.kind !== 'worktree-authority'),
    createDrain((row) => row.envelope?.kind === 'worktree-authority'),
  ]
  const launches = new Map<string, ReturnType<typeof createDrain>>()
  const schedule = () => {
    const pending = new Set(
      rows.filter((row) => row.state === 'pending' && independent(row)).map((row) => row.command_id),
    )
    for (const [id, drain] of launches) {
      // a view can briefly omit an in-flight row. keep its owner until it
      // finishes so a reappearing row cannot start a second native operation.
      if (!pending.has(id) && !drain.running) {
        drain.dispose()
        launches.delete(id)
      }
    }
    for (const id of pending) {
      if (!launches.has(id)) {
        launches.set(id, createDrain((row) => row.command_id === id && independent(row)))
      }
    }
    for (const drain of [...drains, ...launches.values()]) {
      drain.stop()
      drain.schedule()
    }
  }
  const unsubscribe = options.view.addListener((next) => {
    rows = next
    schedule()
  })
  schedule()

  return {
    stop() {
      if (stopped) return
      stopped = true
      for (const drain of [...drains, ...launches.values()]) drain.dispose()
      launches.clear()
      unsubscribe()
      options.view.destroy()
    },
  }
}

function addressedCommand(row: CloudCommandRow): AddressedCloudCommandReference {
  if (!row.requesting_device_id) {
    throw new Error('cloud command row is missing its requesting device')
  }
  return {
    requesting_device_id: row.requesting_device_id,
    envelope: row.envelope,
  }
}

function compareCommands(left: CloudCommandRow, right: CloudCommandRow) {
  return (
    left.created_at_ms - right.created_at_ms ||
    left.command_id.localeCompare(right.command_id)
  )
}
