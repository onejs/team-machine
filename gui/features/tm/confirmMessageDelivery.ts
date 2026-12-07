import type { MutationError } from 'limesync/data'
import { zero } from './zeroClient'

export class MessageRejectedError extends Error {}

export function classifyMessageDelivery(row: { status?: string | null } | null | undefined) {
  if (!row) return 'pending' as const
  if (row.status === 'failed') return 'failed' as const
  // the timeline fold replaces the seeded `sending` row at PTY delivery with the durable row (`status: null`).
  if (row.status == null || row.status === 'queued' || row.status === 'sent') return 'confirmed' as const
  return 'pending' as const
}

export function confirmMessageDelivery(
  id: string,
  submit: (onError: (error: MutationError) => void) => Promise<unknown>,
  onAccepted?: () => void,
) {
  return new Promise<void>((resolve, reject) => {
    let stopWatching: (() => void) | undefined
    let settled = false
    const finish = (error?: Error) => {
      if (settled) return
      settled = true
      stopWatching?.()
      if (error) reject(error)
      else resolve()
    }
    async function watch() {
      // a retry reuses its id. wait for the optimistic write to replace its previous outcome.
      const [, { queries }] = await Promise.all([
        submit((error) => finish(error.scope === 'server' && error.kind === 'app'
          ? new MessageRejectedError(error.message)
          : new Error(error.message))),
        import('limesync:app/server'),
      ])
      if (settled) return
      const view = zero.materialize(queries.message.messageById({ id }))
      const unsubscribe = view.addListener((row, resultType, error) => {
        if (resultType === 'error') {
          finish(new Error(error?.message ?? 'Message could not be checked'))
          return
        }
        const outcome = classifyMessageDelivery(row)
        if (outcome === 'failed') {
          finish(new MessageRejectedError('Message delivery failed'))
          return
        }
        if (row && onAccepted) {
          onAccepted()
          onAccepted = undefined
        }
        if (outcome === 'confirmed') finish()
      })
      stopWatching = () => {
        unsubscribe()
        view.destroy()
      }
      if (settled) stopWatching()
    }
    void watch().catch((error) => finish(error instanceof Error ? error : new Error(String(error))))
  })
}
